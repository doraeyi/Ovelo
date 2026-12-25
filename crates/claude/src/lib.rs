//! Claude 用量模組：顯示 5 小時與每週用量、重置倒數，用量過高時提醒。
//!
//! 資料來源（兩種都會用，誰新用誰）：
//! 1. 終端機版 Claude Code 的 status line 執行 `ovelo-cli statusline`，把官方 `rate_limits` 透過本機 API 送進來。
//!    不花額度，但 Claude 桌面 App 不會執行 status line。
//! 2. 探測（`probe.rs`，設定 `probe = true` 才啟用）：執行 `claude -p` 送一則極短的 Haiku 訊息讀取用量。
//!    **每次會消耗一點額度**，所以頻率嚴格受限，見 `maybe_probe`。
//!
//! 效能：
//! - 收到資料時只更新數字；面板收起時不繪製。
//! - 倒數只在面板展開時每分鐘更新一次。
//! - 探測在背景執行緒跑，完成後用 Waker 通知主執行緒；不會阻塞畫面。
//! - 顯示用的字串存在結構裡重複寫入，繪製不配置記憶體。

mod probe;

use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use ovelo_api::{Align, Canvas, Color, Context, Event, Module, Rect, Size, Table, TextStyle, Waker};

const TICK: u8 = 0;
/// 5 小時用量到這些百分比時提醒（每個重置週期各一次）。
const FIVE_ALERTS: [f64; 2] = [80.0, 95.0];
/// 每週用量到這些百分比時提醒。
const WEEK_ALERTS: [f64; 1] = [90.0];

/// 兩次探測至少間隔多久（秒）。資料不到這麼舊就不探測。
const PROBE_MIN_INTERVAL: i64 = 10 * 60;
/// 探測卡住（Claude Code 沒有結束）多久之後，允許再開一次。
const PROBE_STUCK_AFTER: i64 = 2 * 60;
/// 5 小時週期長度。最近這麼久內有用過 Claude，就視為週期正在進行。
const FIVE_HOURS: i64 = 5 * 3600;
/// 同一個週期的用量只會增加，所以比較低的數字是別的 Claude Code 視窗手上的舊資料，不採用。
/// 但換方案會讓百分比真的變低，所以目前的數字這麼久沒有更新（秒）就改用新的。
const LOWER_IS_OLD_FOR: i64 = 3600;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Window {
    pct: f64,
    /// 重置時間（Unix 秒）。
    resets_at: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Ok,
    /// 終端機版 Claude Code 登入過期，探測無法進行。
    NeedsLogin,
    /// 探測失敗（網路、Claude Code 找不到等）。
    Failed,
}

/// 某個窗口的提醒狀態：這個週期已經提醒到哪個等級。
#[derive(Clone, Copy, Debug, Default)]
struct AlertState {
    level: f64,
    cycle: Option<i64>,
}

impl Window {
    /// 重置時間已經過了：這個百分比是上一個週期的，不能再當成現在的用量。
    fn expired(&self, now: i64) -> bool {
        self.resets_at.is_some_and(|t| t <= now)
    }
}

/// 用新的數字取代目前的，`seen` 記錄採用的時間。上一個週期的、或同一個週期但比較低的不採用。
fn update(current: &mut Option<Window>, seen: &mut i64, new: Option<Window>, now: i64) {
    let Some(w) = new.filter(|w| !w.expired(now)) else { return };
    let older = current.is_some_and(|c| c.resets_at.is_some() && c.resets_at == w.resets_at && w.pct < c.pct);
    if older && now - *seen < LOWER_IS_OLD_FOR {
        return;
    }
    *current = Some(w);
    *seen = now;
}

impl AlertState {
    /// 越過新的等級時回傳 true。重置時間改變代表新週期，重新計算。
    fn cross(&mut self, w: Window, levels: &[f64]) -> bool {
        if w.resets_at != self.cycle {
            self.cycle = w.resets_at;
            self.level = 0.0;
        }
        let level = levels.iter().copied().filter(|l| w.pct >= *l).fold(0.0, f64::max);
        if level > self.level {
            self.level = level;
            return true;
        }
        false
    }
}

pub struct ClaudeUsage {
    alerts: bool,
    probe_enabled: bool,
    claude_path: Option<String>,
    five: Option<Window>,
    week: Option<Window>,
    /// `five`、`week` 目前的數字是什麼時候採用的（Unix 秒）。
    five_seen: i64,
    week_seen: i64,
    /// 最後一次拿到用量的時間（Unix 秒），不論來源。
    sent_at: i64,
    /// 最後一次知道使用者在用 Claude 的時間（Stop hook 通知）。
    last_activity: i64,
    status: Status,
    five_alert: AlertState,
    week_alert: AlertState,
    waker: Option<Waker>,
    /// 探測進行中：開始時間。
    probing_since: Option<i64>,
    /// 背景探測的結果，主執行緒在 Event::Wake 時取走。
    inbox: Arc<Mutex<Option<probe::Outcome>>>,
    // 顯示用字串（refresh 時寫入，draw 時只讀）
    five_text: String,
    week_text: String,
    header: String,
}

impl Default for ClaudeUsage {
    fn default() -> Self {
        Self::new()
    }
}

fn now_unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// 秒數 → 「1 小時 42 分」「42 分」「3 天 4 小時」「不到 1 分」。
fn format_duration(secs: i64, out: &mut String) {
    let mins = secs.max(0) / 60;
    let (d, h, m) = (mins / 1440, mins / 60 % 24, mins % 60);
    let _ = match (d, h, m) {
        (0, 0, 0) => write!(out, "不到 1 分"),
        (0, 0, m) => write!(out, "{m} 分"),
        (0, h, 0) => write!(out, "{h} 小時"),
        (0, h, m) => write!(out, "{h} 小時 {m} 分"),
        (d, 0, _) => write!(out, "{d} 天"),
        (d, h, _) => write!(out, "{d} 天 {h} 小時"),
    };
}

impl ClaudeUsage {
    pub fn new() -> Self {
        ClaudeUsage {
            alerts: true,
            probe_enabled: false,
            claude_path: None,
            five: None,
            week: None,
            five_seen: 0,
            week_seen: 0,
            sent_at: 0,
            last_activity: 0,
            status: Status::Ok,
            five_alert: AlertState::default(),
            week_alert: AlertState::default(),
            waker: None,
            probing_since: None,
            inbox: Arc::new(Mutex::new(None)),
            five_text: String::with_capacity(8),
            week_text: String::with_capacity(8),
            header: String::with_capacity(48),
        }
    }

    fn read_window(data: &Table, key: &str) -> Option<Window> {
        let pct = data.float(&format!("{key}_pct")).ok().flatten()?;
        let resets_at = data.int(&format!("{key}_resets_at")).ok().flatten();
        Some(Window { pct: pct.clamp(0.0, 100.0), resets_at })
    }

    /// 套用一筆新的用量（來自 status line 或探測），必要時提醒。
    fn apply(&mut self, five: Option<Window>, week: Option<Window>, at: i64, cx: &mut dyn Context) {
        // 只更新有送來的窗口：Claude Code 會在窗口重置後暫時不送那個窗口
        // 別的 Claude Code 視窗可能還拿著比較舊的數字，不要蓋掉新的
        let now = now_unix();
        update(&mut self.five, &mut self.five_seen, five, now);
        update(&mut self.week, &mut self.week_seen, week, now);
        self.sent_at = at;
        self.status = Status::Ok;
        if let Some(msg) = self.check_alerts() {
            cx.show_activity(&msg, Color::Danger, 6000);
        }
        self.refresh(now);
        cx.request_redraw();
    }

    /// 用量越過提醒等級時，回傳要顯示的提醒。每個重置週期每個等級只提醒一次；5 小時優先。
    fn check_alerts(&mut self) -> Option<String> {
        let five = self.five.filter(|w| self.five_alert.cross(*w, &FIVE_ALERTS));
        let week = self.week.filter(|w| self.week_alert.cross(*w, &WEEK_ALERTS));
        if !self.alerts {
            return None;
        }
        match (five, week) {
            (Some(w), _) => Some(format!("Claude 5 小時用量已達 {}%", w.pct.round() as i64)),
            (None, Some(w)) => Some(format!("Claude 本週用量已達 {}%", w.pct.round() as i64)),
            (None, None) => None,
        }
    }

    /// 決定要不要探測。條件全部成立才探測：
    /// - 設定開啟、目前沒有探測在跑；
    /// - 資料超過 10 分鐘（任何來源）；
    /// - 5 小時週期正在進行（重置時間還沒到，或 5 小時內有用過 Claude）——
    ///   週期沒開始時探測，這則訊息本身就會開啟一個新週期，白白浪費。
    fn should_probe(&self, now: i64) -> bool {
        let busy = self.probing_since.is_some_and(|t| now - t < PROBE_STUCK_AFTER);
        let fresh = now - self.sent_at < PROBE_MIN_INTERVAL;
        let running =
            self.five.and_then(|w| w.resets_at).is_some_and(|t| t > now) || now - self.last_activity < FIVE_HOURS;
        self.probe_enabled && !busy && !fresh && running
    }

    fn maybe_probe(&mut self, cx: &mut dyn Context, now: i64) {
        if !self.should_probe(now) {
            return;
        }
        let Some(exe) = probe::find_claude(self.claude_path.as_deref()) else {
            self.status = Status::Failed;
            self.header.clear();
            self.header.push_str("找不到 Claude Code");
            cx.request_redraw();
            return;
        };
        let waker = *self.waker.get_or_insert_with(|| cx.waker());
        let inbox = self.inbox.clone();
        let spawned = std::thread::Builder::new().name("claude-probe".into()).stack_size(256 * 1024).spawn(move || {
            let outcome = probe::run(&exe);
            *inbox.lock().unwrap_or_else(PoisonError::into_inner) = Some(outcome);
            waker.wake();
        });
        if spawned.is_ok() {
            self.probing_since = Some(now);
        }
    }

    fn take_probe_result(&mut self, cx: &mut dyn Context) {
        let Some(outcome) = self.inbox.lock().unwrap_or_else(PoisonError::into_inner).take() else { return };
        self.probing_since = None;
        let now = now_unix();
        match outcome {
            probe::Outcome::Ok { five, week } => {
                let conv = |r: probe::WindowReading| Window { pct: r.pct, resets_at: r.resets_at };
                self.apply(five.map(conv), week.map(conv), now, cx);
            }
            probe::Outcome::NeedsLogin => {
                self.status = Status::NeedsLogin;
                // 算成「剛查過」，10 分鐘內不再重試，避免一直失敗
                self.sent_at = now;
                self.refresh(now);
                cx.request_redraw();
            }
            probe::Outcome::Failed(_) => {
                self.status = Status::Failed;
                self.sent_at = now;
                self.refresh(now);
                cx.request_redraw();
            }
        }
    }

    /// 依目前時間重寫顯示字串。
    fn refresh(&mut self, now: i64) {
        // 重置後還沒有新數字：顯示「—」，不要停在上一個週期的百分比
        self.five = self.five.filter(|w| !w.expired(now));
        self.week = self.week.filter(|w| !w.expired(now));
        self.five_text.clear();
        self.week_text.clear();
        self.header.clear();
        if let Some(w) = self.five {
            let _ = write!(self.five_text, "{}%", w.pct.round() as i64);
        }
        if let Some(w) = self.week {
            let _ = write!(self.week_text, "{}%", w.pct.round() as i64);
        }
        match self.status {
            Status::NeedsLogin => {
                self.header.push_str("請在終端機執行 claude /login");
                return;
            }
            Status::Failed => {
                self.header.push_str("查詢失敗，稍後再試");
                return;
            }
            Status::Ok => {}
        }
        match self.five.and_then(|w| w.resets_at).filter(|at| *at > now) {
            Some(at) => {
                format_duration(at - now, &mut self.header);
                self.header.push_str("後重置");
            }
            None if self.sent_at > 0 => {
                self.header.push_str("更新於 ");
                format_duration(now - self.sent_at, &mut self.header);
                self.header.push('前');
            }
            None => {}
        }
    }

    fn row(c: &mut Canvas, y: f32, label: &str, window: Option<Window>, pct_text: &str, warn_at: f64) {
        let w = c.size().w;
        c.text(label, Rect::new(14.0, y, 52.0, 20.0), TextStyle::Small, Color::TextDim, Align::Leading);
        let (bx, bw) = (68.0, w - 68.0 - 58.0);
        c.fill(Rect::new(bx, y + 7.0, bw, 6.0), Color::Background, 3.0);
        if let Some(win) = window {
            let color = if win.pct >= warn_at { Color::Danger } else { Color::Accent };
            let fw = (bw * (win.pct / 100.0) as f32).max(6.0);
            c.fill(Rect::new(bx, y + 7.0, fw, 6.0), color, 3.0);
            c.text(pct_text, Rect::new(w - 54.0, y, 40.0, 20.0), TextStyle::Label, Color::Text, Align::Trailing);
        } else {
            c.text("—", Rect::new(w - 54.0, y, 40.0, 20.0), TextStyle::Label, Color::TextDim, Align::Trailing);
        }
    }
}

impl Module for ClaudeUsage {
    fn id(&self) -> &'static str {
        "claude"
    }

    fn anchor_top(&self) -> bool {
        true
    }

    fn size(&self) -> Size {
        Size { w: 236.0, h: 92.0 }
    }

    fn configure(&mut self, table: &Table) -> Result<(), String> {
        let alerts = table.bool("alerts")?.unwrap_or(true);
        let probe_enabled = table.bool("probe")?.unwrap_or(false);
        let claude_path = table.str("claude_path")?.map(str::to_owned);
        self.alerts = alerts;
        self.probe_enabled = probe_enabled;
        self.claude_path = claude_path;
        Ok(())
    }

    fn event(&mut self, event: Event, cx: &mut dyn Context) {
        // 第一個事件（啟動時的 Hidden）就取得 Waker，之後背景探測才能回報
        if self.waker.is_none() {
            self.waker = Some(cx.waker());
        }
        match event {
            Event::Shown => {
                let now = now_unix();
                self.refresh(now);
                cx.request_redraw();
                // 倒數以分鐘顯示，每分鐘更新一次就夠；面板收起時核心會自動停掉
                cx.set_timer(TICK, 60_000);
                self.maybe_probe(cx, now);
            }
            Event::Timer(TICK) => {
                self.refresh(now_unix());
                cx.request_redraw();
                cx.set_timer(TICK, 60_000);
            }
            Event::Wake => self.take_probe_result(cx),
            _ => {}
        }
    }

    fn receive(&mut self, data: &Table, cx: &mut dyn Context) {
        let now = now_unix();
        // Claude 剛完成一次回應（ovelo-cli hook 送來）：代表 5 小時週期正在進行，資料舊了就探測一次
        if data.str("activity") == Ok(Some("stop")) {
            self.last_activity = now;
            self.maybe_probe(cx, now);
        }
        let five = Self::read_window(data, "five_hour");
        let week = Self::read_window(data, "seven_day");
        if five.is_none() && week.is_none() {
            return;
        }
        let at = data.int("sent_at").ok().flatten().unwrap_or(now);
        self.apply(five, week, at, cx);
    }

    fn draw(&mut self, c: &mut Canvas) {
        let Size { w, h } = c.size();
        c.fill(Rect::new(0.0, 0.0, w, h), Color::Surface, 14.0);
        c.text("Claude", Rect::new(14.0, 8.0, 80.0, 22.0), TextStyle::Label, Color::Text, Align::Leading);
        let header_color = if self.status == Status::Ok { Color::TextDim } else { Color::Danger };
        if self.five.is_none() && self.week.is_none() {
            let msg = match self.status {
                Status::Ok if self.probing_since.is_some() => "查詢用量中…",
                Status::Ok if self.probe_enabled => "等你使用 Claude 後查詢用量",
                Status::Ok => "等待 Claude Code 回傳用量…",
                _ => &self.header,
            };
            c.text(msg, Rect::new(14.0, 40.0, w - 28.0, 24.0), TextStyle::Small, header_color, Align::Leading);
            return;
        }
        c.text(&self.header, Rect::new(84.0, 8.0, w - 98.0, 22.0), TextStyle::Small, header_color, Align::Trailing);
        Self::row(c, 36.0, "5 小時", self.five, &self.five_text, FIVE_ALERTS[0]);
        Self::row(c, 62.0, "本週", self.week, &self.week_text, WEEK_ALERTS[0]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(src: &str) -> Table {
        ovelo_api::config::parse(src).unwrap()
    }

    fn feed(m: &mut ClaudeUsage, pct: f64, resets_at: i64) -> Option<String> {
        m.five = Some(Window { pct, resets_at: Some(resets_at) });
        m.check_alerts()
    }

    #[test]
    fn durations() {
        let cases = [(30, "不到 1 分"), (5 * 60, "5 分"), (3600, "1 小時"), (6120, "1 小時 42 分"), (86400 * 3 + 3600 * 4, "3 天 4 小時"), (86400 * 2, "2 天"), (-5, "不到 1 分")];
        for (secs, expect) in cases {
            let mut s = String::new();
            format_duration(secs, &mut s);
            assert_eq!(s, expect, "{secs}");
        }
    }

    #[test]
    fn alerts_once_per_level_per_cycle() {
        let mut m = ClaudeUsage::new();
        assert_eq!(feed(&mut m, 50.0, 1000), None);
        assert_eq!(feed(&mut m, 81.0, 1000).as_deref(), Some("Claude 5 小時用量已達 81%"));
        assert_eq!(feed(&mut m, 85.0, 1000), None, "同一等級不重複提醒");
        assert_eq!(feed(&mut m, 96.0, 1000).as_deref(), Some("Claude 5 小時用量已達 96%"));
        assert_eq!(feed(&mut m, 99.0, 1000), None);
        // 新的 5 小時週期重新計算
        assert_eq!(feed(&mut m, 10.0, 2000), None);
        assert!(feed(&mut m, 82.0, 2000).is_some());
    }

    #[test]
    fn weekly_alert_and_five_hour_takes_priority() {
        let mut m = ClaudeUsage::new();
        m.week = Some(Window { pct: 94.0, resets_at: Some(9000) });
        assert_eq!(feed(&mut m, 13.0, 1000).as_deref(), Some("Claude 本週用量已達 94%"));
        assert_eq!(feed(&mut m, 13.0, 1000), None, "每週提醒每個週期一次");
        m.week = Some(Window { pct: 95.0, resets_at: Some(9000) });
        assert_eq!(feed(&mut m, 85.0, 1000).as_deref(), Some("Claude 5 小時用量已達 85%"));
    }

    #[test]
    fn alerts_can_be_disabled_but_state_still_tracks() {
        let mut m = ClaudeUsage::new();
        m.configure(&data("alerts = false")).unwrap();
        assert_eq!(feed(&mut m, 90.0, 1), None);
        m.configure(&data("alerts = true")).unwrap();
        assert_eq!(feed(&mut m, 91.0, 1), None, "已經越過的等級不會補提醒");
        assert!(m.configure(&data("alerts = \"yes\"")).is_err());
    }

    #[test]
    fn probe_is_off_by_default_and_configurable() {
        let mut m = ClaudeUsage::new();
        m.configure(&data("")).unwrap();
        assert!(!m.probe_enabled, "會消耗額度，預設必須關閉");
        m.configure(&data("probe = true\nclaude_path = 'C:\\x\\claude.exe'")).unwrap();
        assert!(m.probe_enabled);
        assert_eq!(m.claude_path.as_deref(), Some("C:\\x\\claude.exe"));
        assert!(m.configure(&data("probe = 1")).is_err());
    }

    #[test]
    fn probe_frequency_is_strictly_limited() {
        let now = 1_000_000;
        let mut m = ClaudeUsage::new();
        assert!(!m.should_probe(now), "沒開啟就不探測");
        m.probe_enabled = true;
        assert!(!m.should_probe(now), "不知道週期有沒有開始（啟動時）就不探測，避免開啟新週期");
        m.last_activity = now - 60;
        assert!(m.should_probe(now), "剛用過 Claude、沒有資料：探測");
        m.sent_at = now - PROBE_MIN_INTERVAL + 1;
        assert!(!m.should_probe(now), "資料不到 10 分鐘：不探測");
        m.sent_at = now - PROBE_MIN_INTERVAL;
        assert!(m.should_probe(now));
        m.probing_since = Some(now - 30);
        assert!(!m.should_probe(now), "已經在探測：不重複");
        m.probing_since = Some(now - PROBE_STUCK_AFTER);
        assert!(m.should_probe(now), "上一次卡住太久：允許再試");
        m.probing_since = None;
        m.last_activity = now - FIVE_HOURS;
        assert!(!m.should_probe(now), "5 小時沒用 Claude、也不知道重置時間：不探測");
        m.five = Some(Window { pct: 10.0, resets_at: Some(now + 600) });
        assert!(m.should_probe(now), "重置時間還沒到：週期進行中，可以探測");
    }

    #[test]
    fn header_shows_countdown_age_or_problem() {
        let mut m = ClaudeUsage::new();
        m.five = Some(Window { pct: 23.5, resets_at: Some(10_000 + 6120) });
        m.week = Some(Window { pct: 41.2, resets_at: None });
        m.refresh(10_000);
        assert_eq!((m.five_text.as_str(), m.week_text.as_str()), ("24%", "41%"));
        assert_eq!(m.header, "1 小時 42 分後重置");
        // 重置時間已過：改顯示多久前更新
        m.sent_at = 10_000;
        m.refresh(20_000);
        assert_eq!(m.header, "更新於 2 小時 46 分前");
        assert_eq!((m.five, m.five_text.as_str()), (None, ""), "上一個週期的數字不再顯示");
        assert_eq!(m.week_text, "41%", "不知道重置時間的照舊");
        m.status = Status::NeedsLogin;
        m.refresh(20_000);
        assert!(m.header.contains("claude /login"));
    }

    #[test]
    fn older_numbers_from_another_window_are_ignored() {
        let w = |pct, resets_at| Some(Window { pct, resets_at });
        let (mut cur, mut seen) = (None, 0);
        update(&mut cur, &mut seen, w(62.0, Some(9000)), 100);
        update(&mut cur, &mut seen, w(35.0, Some(9000)), 200);
        assert_eq!((cur, seen), (w(62.0, Some(9000)), 100), "同一個週期不會變少");
        update(&mut cur, &mut seen, w(64.0, Some(9000)), 300);
        assert_eq!(cur, w(64.0, Some(9000)));
        update(&mut cur, &mut seen, None, 310);
        update(&mut cur, &mut seen, w(99.0, Some(310)), 310);
        assert_eq!(cur, w(64.0, Some(9000)), "沒送來、已經過期的都不採用");
        update(&mut cur, &mut seen, w(20.0, Some(9000)), 300 + LOWER_IS_OLD_FOR);
        assert_eq!(cur, w(20.0, Some(9000)), "很久沒有更高的數字：可能換了方案");
        update(&mut cur, &mut seen, w(3.0, Some(20_000)), 4000);
        assert_eq!(cur, w(3.0, Some(20_000)), "新的週期從頭算");
    }

    #[test]
    fn read_window_handles_missing_and_bad_values() {
        let d = data("five_hour_pct = 120.0\nfive_hour_resets_at = 5\nseven_day_pct = \"x\"");
        assert_eq!(ClaudeUsage::read_window(&d, "five_hour"), Some(Window { pct: 100.0, resets_at: Some(5) }));
        assert_eq!(ClaudeUsage::read_window(&d, "seven_day"), None);
    }
}
