//! 通知列模組：像手機的通知中心，列出 Windows 上各程式的通知（Outlook、Teams、LINE、瀏覽器…）
//! 與 Ovelo 自己收到的通知，可以逐一或全部清除，點一下把那個 App 叫到前景。
//!
//! 效能重點：
//! - **只在展開面板時讀清單。** 未打包的程式收不到 `NotificationChanged` 事件，
//!   而 CLAUDE.md 禁止輪詢，所以其他 App 的新通知不會有即時活動（見 docs/decisions.md）。
//! - WinRT 呼叫與圖示解碼都在背景執行緒（見 [`worker`]），它平常停在 `recv()`，不會自己醒來；
//!   第一次展開面板才建立。
//! - 圖示用 WIC 解碼成 48 px，每個 App 只解碼一次、留在快取。
//! - `draw` 不配置記憶體：字串都在收到結果時寫好。
//!
//! - LINE 不走 Windows 通知，另外用視窗事件偵測它的彈出視窗（見 [`line`]），只知道「有新訊息」，
//!   收合時也會用即時活動提示。
//!
//! Ovelo 自己的通知：外部程式用 `cmd = "send"`、`module = "notifications"`、`title`／`text` 送來，
//! 會放進清單並顯示即時活動。

mod line;
mod logic;
mod worker;

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::mpsc::{Receiver, Sender};

use ovelo_api::{Align, Canvas, Color, Context, Event, Image, ListView, Module, Rect, Size, Table, TextStyle};
use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTimeAsFileTime};

use logic::{CLEAR_ALL_W, CLOSE_W, HEADER_H, Hit, ICON, PAD, ROW_H, Stamp, W, format_when, hit, one_line, row_top};
use worker::{Cmd, Out};

const DEFAULT_ROWS: usize = 4;
/// 一直看得到時（面板固定開著、或放在副螢幕儀表板上）多久重讀一次清單。
/// Windows 不讓未打包的程式即時收到新通知，只能重讀；面板收起時核心會停掉這個計時器，閒置時不喚醒。
const REFRESH: u8 = 0;
const REFRESH_MS: u32 = 30_000;
const MAX_ROWS: i64 = 6;
/// Ovelo 自己的通知最多留幾則。
const MAX_OWN: usize = 50;
const TEXT_X: f32 = PAD + ICON + 10.0;
const TIME_W: f32 = 44.0;

const ICON_BELL: &str = "\u{EA8F}";
const ICON_CHAT: &str = "\u{E8BD}";
const ICON_CLOSE: &str = "\u{E711}";
const CLEAR_ALL: &str = "全部清除";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    /// Windows 通知中心的通知 id。
    Windows(u32),
    /// Ovelo 自己收到的通知，模組內流水號。
    Own(u32),
    /// LINE 新訊息（同時只有一則，再來就累加次數）。
    Line,
}

struct Item {
    key: Key,
    aumid: String,
    title: String,
    body: String,
    sort: i64,
    when: Stamp,
    time: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    /// 還沒讀過（第一次展開前）或正在讀。
    Loading,
    Ready,
    Denied,
    Failed,
}

pub struct Notifications {
    view: ListView,
    announce: bool,
    line: bool,
    /// 正在監看 LINE；丟掉就停止。
    watch: Option<line::Watch>,
    /// 上次處理過的 LINE 偵測次數。
    line_seen: u32,
    /// 清單裡那則 LINE 通知累積了幾次。
    line_unread: u32,

    tx: Option<Sender<Cmd>>,
    rx: Option<Receiver<Out>>,
    /// 已送出重讀、還沒收到結果。
    pending: bool,
    /// 送出重讀之後才清除的 id：結果裡若還有，要濾掉，否則會閃回來。
    removed_since_refresh: Vec<u32>,

    status: Status,
    items: Vec<Item>,
    next_own: u32,
    icons: HashMap<String, Image>,
    header: String,
}

impl Default for Notifications {
    fn default() -> Self {
        Self::new()
    }
}

impl Notifications {
    pub fn new() -> Self {
        Notifications {
            view: ListView::new(DEFAULT_ROWS),
            announce: true,
            line: true,
            watch: None,
            line_seen: 0,
            line_unread: 0,
            tx: None,
            rx: None,
            pending: false,
            removed_since_refresh: Vec::new(),
            status: Status::Loading,
            items: Vec::new(),
            next_own: 0,
            icons: HashMap::new(),
            header: String::with_capacity(32),
        }
    }

    fn refresh(&mut self, cx: &mut dyn Context) {
        if self.tx.is_none() {
            match worker::spawn(cx.waker()) {
                Ok((tx, rx)) => {
                    self.tx = Some(tx);
                    self.rx = Some(rx);
                }
                Err(_) => {
                    self.status = Status::Failed;
                    return;
                }
            }
        }
        if self.pending {
            return;
        }
        let known: HashSet<String> = self.icons.keys().cloned().collect();
        if let Some(tx) = &self.tx
            && tx.send(Cmd::Refresh { known }).is_ok()
        {
            self.pending = true;
            self.removed_since_refresh.clear();
        }
    }

    fn take_results(&mut self, cx: &mut dyn Context) {
        let Some(rx) = &self.rx else { return };
        let mut latest = None;
        while let Ok(out) = rx.try_recv() {
            latest = Some(out);
        }
        let Some(out) = latest else { return };
        self.pending = false;
        match out {
            Out::List { items, icons } => {
                for icon in icons {
                    if let Some(img) = Image::from_bgra(icon.width, icon.height, icon.pixels) {
                        self.icons.insert(icon.aumid, img);
                    }
                }
                self.items.retain(|i| !matches!(i.key, Key::Windows(_)));
                let removed = &self.removed_since_refresh;
                self.items.extend(items.into_iter().filter(|r| !removed.contains(&r.id)).map(|r| Item {
                    key: Key::Windows(r.id),
                    aumid: r.aumid,
                    title: if r.title.is_empty() { r.app } else { r.title },
                    body: r.body,
                    sort: r.sort,
                    when: r.when,
                    time: String::with_capacity(8),
                }));
                self.status = Status::Ready;
            }
            Out::Denied => self.status = Status::Denied,
            Out::Failed => self.status = Status::Failed,
        }
        self.relayout();
        cx.request_redraw();
    }

    /// 排序、重寫時間與標題列文字。只在資料改變時呼叫，`draw` 不再配置記憶體。
    fn relayout(&mut self) {
        self.view.clamp(self.items.len());
        self.items.sort_by_key(|i| std::cmp::Reverse(i.sort));
        let now = unsafe { GetLocalTime() };
        let now = Stamp { year: now.wYear, month: now.wMonth, day: now.wDay, hour: now.wHour, minute: now.wMinute };
        for item in &mut self.items {
            format_when(item.when, now, &mut item.time);
        }
        self.header.clear();
        self.header.push_str("通知");
        if !self.items.is_empty() {
            let _ = write!(self.header, " · {}", self.items.len());
        }
    }

    fn remove_windows(&mut self, ids: Vec<u32>) {
        if ids.is_empty() {
            return;
        }
        if self.pending {
            self.removed_since_refresh.extend_from_slice(&ids);
        }
        if let Some(tx) = &self.tx {
            let _ = tx.send(Cmd::Remove(ids));
        }
    }

    fn click(&mut self, x: f32, y: f32, cx: &mut dyn Context) {
        let first = self.view.first(self.items.len());
        match hit(x, y, self.view.visible(self.items.len())) {
            Some(Hit::ClearAll) => {
                let ids = self
                    .items
                    .iter()
                    .filter_map(|i| match i.key {
                        Key::Windows(id) => Some(id),
                        Key::Own(_) | Key::Line => None,
                    })
                    .collect();
                self.items.clear();
                self.line_unread = 0;
                self.remove_windows(ids);
            }
            Some(Hit::Dismiss(i)) => {
                let item = self.items.remove(first + i);
                match item.key {
                    Key::Windows(id) => self.remove_windows(vec![id]),
                    Key::Line => self.line_unread = 0,
                    Key::Own(_) => {}
                }
            }
            Some(Hit::Open(i)) => {
                let item = &self.items[first + i];
                match item.key {
                    Key::Windows(_) if !item.aumid.is_empty() => {
                        worker::open(format!("shell:AppsFolder\\{}", item.aumid));
                    }
                    Key::Line => {
                        let exe = line::exe_path();
                        if !exe.is_empty() {
                            worker::open(exe);
                        }
                    }
                    _ => {}
                }
                return;
            }
            None => return,
        }
        self.relayout();
        cx.request_redraw();
    }

    /// LINE 監看執行緒偵測到彈出視窗。同一則 LINE 通知累加次數、更新時間，不會一直多出新列。
    fn take_line(&mut self, cx: &mut dyn Context) {
        let count = line::count();
        if count == self.line_seen {
            return;
        }
        let new = count.wrapping_sub(self.line_seen);
        self.line_seen = count;
        if !self.line {
            return;
        }
        self.line_unread = self.line_unread.saturating_add(new);
        let sort = now_filetime();
        let mut body = String::with_capacity(24);
        if self.line_unread == 1 {
            body.push_str("有新訊息");
        } else {
            let _ = write!(body, "{} 則新訊息", self.line_unread);
        }
        match self.items.iter_mut().find(|i| i.key == Key::Line) {
            Some(item) => {
                item.body = body;
                item.sort = sort;
                item.when = worker::local(sort);
            }
            None => self.items.push(Item {
                key: Key::Line,
                aumid: String::new(),
                title: "LINE".to_owned(),
                body,
                sort,
                when: worker::local(sort),
                time: String::with_capacity(8),
            }),
        }
        self.relayout();
        cx.show_activity("LINE 有新訊息", Color::Accent, 3000);
        cx.request_redraw();
    }

    fn push_own(&mut self, title: &str, body: &str) {
        let sort = now_filetime();
        self.next_own = self.next_own.wrapping_add(1);
        self.items.push(Item {
            key: Key::Own(self.next_own),
            aumid: String::new(),
            title: one_line(title, 80),
            body: one_line(body, 160),
            sort,
            when: worker::local(sort),
            time: String::with_capacity(8),
        });
        // 只限制 Ovelo 自己的通知數量，最舊的先丟
        let own = self.items.iter().filter(|i| matches!(i.key, Key::Own(_))).count();
        if own > MAX_OWN
            && let Some(oldest) = self
                .items
                .iter()
                .enumerate()
                .filter(|(_, i)| matches!(i.key, Key::Own(_)))
                .min_by_key(|(_, i)| i.sort)
                .map(|(n, _)| n)
        {
            self.items.remove(oldest);
        }
        self.relayout();
    }

    /// 第 `n` 則畫在第 `i` 列。
    fn draw_row(&mut self, c: &mut Canvas, n: usize, i: usize) {
        // 沒有圖示時的替代字形：LINE 用對話框，其他用鈴鐺
        let glyph = if self.items[n].key == Key::Line { ICON_CHAT } else { ICON_BELL };
        let top = row_top(i);
        let item = &self.items[n];
        let icon = Rect::new(PAD, top + (ROW_H - ICON) / 2.0, ICON, ICON);
        match self.icons.get_mut(&item.aumid) {
            Some(img) => c.image(img, icon, 6.0),
            None => {
                c.fill(icon, Color::Background, 6.0);
                c.text(glyph, icon, TextStyle::Icon, Color::TextDim, Align::Center);
            }
        }
        let text_w = W - TEXT_X - PAD - CLOSE_W;
        c.text(&item.title, Rect::new(TEXT_X, top + 6.0, text_w - TIME_W, 20.0), TextStyle::Label, Color::Text, Align::Leading);
        c.text(&item.time, Rect::new(TEXT_X + text_w - TIME_W, top + 6.0, TIME_W, 20.0), TextStyle::Small, Color::TextDim, Align::Trailing);
        if !item.body.is_empty() {
            c.text(&item.body, Rect::new(TEXT_X, top + 26.0, text_w, 18.0), TextStyle::Small, Color::TextDim, Align::Leading);
        }
        let close = Rect::new(W - PAD - CLOSE_W, top + 8.0, CLOSE_W, ROW_H - 16.0);
        c.text(ICON_CLOSE, close, TextStyle::Icon, Color::TextDim, Align::Center);
    }
}

impl Module for Notifications {
    fn id(&self) -> &'static str {
        "notifications"
    }

    /// 隔壁的模組比較高時撐滿卡片，多顯示幾列。
    fn fill_card(&self) -> bool {
        true
    }

    fn set_height(&mut self, height: f32) {
        self.view.fit(height - logic::height(0), ROW_H);
    }

    fn size(&self) -> Size {
        Size { w: W, h: logic::height(self.view.rows()) }
    }

    fn configure(&mut self, table: &Table) -> Result<(), String> {
        let rows = match table.int("rows")? {
            None => DEFAULT_ROWS,
            Some(n) if (1..=MAX_ROWS).contains(&n) => n as usize,
            Some(n) => return Err(format!("module.notifications.rows = {n} 超出範圍，請填 1 到 {MAX_ROWS}")),
        };
        let announce = table.bool("announce")?.unwrap_or(true);
        let line = table.bool("line")?.unwrap_or(true);
        self.view.set_rows(rows);
        self.announce = announce;
        self.line = line;
        if !line {
            self.watch = None;
        }
        Ok(())
    }

    fn event(&mut self, event: Event, cx: &mut dyn Context) {
        // 第一個事件（啟動時的 Hidden）就開始監看 LINE：收合時也要能提示
        if self.line && self.watch.is_none() {
            // 之前（別的通知列模組、或關掉期間）偵測到的不算新訊息
            self.line_seen = line::count();
            self.watch = Some(line::start(cx.waker()));
        }
        match event {
            Event::Shown => {
                // 每次展開從最新的開始看
                self.view.reset();
                // 先用手上的資料更新時間（「昨天」可能已經變了），再去讀最新清單
                self.relayout();
                cx.request_redraw();
                self.refresh(cx);
                cx.set_timer(REFRESH, REFRESH_MS);
            }
            Event::Timer(REFRESH) => {
                self.relayout();
                self.refresh(cx);
                cx.set_timer(REFRESH, REFRESH_MS);
            }
            Event::Wake => {
                self.take_line(cx);
                self.take_results(cx);
            }
            Event::Click { x, y } => self.click(x, y, cx),
            // 滾輪往下看較舊的通知
            Event::Wheel { notches, .. } => {
                let moved = self.view.wheel(notches, self.items.len());
                if moved {
                    cx.request_redraw();
                }
            }
            _ => {}
        }
    }

    fn receive(&mut self, data: &Table, cx: &mut dyn Context) {
        let title = data.str("title").ok().flatten().unwrap_or("").trim();
        let text = data.str("text").ok().flatten().unwrap_or("").trim();
        if title.is_empty() && text.is_empty() {
            return;
        }
        let (title, body) = if title.is_empty() { (text, "") } else { (title, text) };
        self.push_own(title, body);
        // `cmd = "notify"`：核心已經顯示過即時活動，這裡只收進清單
        if self.announce && data.str("cmd") != Ok(Some("notify")) {
            cx.show_activity(title, Color::Accent, 3000);
        }
        cx.request_redraw();
    }

    fn tooltip(&self, x: f32, y: f32) -> Option<&str> {
        match hit(x, y, self.view.visible(self.items.len()))? {
            Hit::ClearAll => Some("全部清除"),
            Hit::Dismiss(_) => Some("清除這則通知"),
            Hit::Open(_) => Some("開啟這個程式"),
        }
    }

    fn draw(&mut self, c: &mut Canvas) {
        let Size { w, h } = c.size();
        c.fill(Rect::new(0.0, 0.0, w, h), Color::Surface, 14.0);
        c.text(&self.header, Rect::new(PAD, 8.0, 200.0, 22.0), TextStyle::Label, Color::Text, Align::Leading);

        if self.items.is_empty() {
            let msg = match self.status {
                Status::Loading => "讀取中…",
                Status::Ready => "沒有通知",
                Status::Denied => "Windows 不允許讀取通知：設定 → 隱私權與安全性 → 通知",
                Status::Failed => "讀不到通知",
            };
            let r = Rect::new(PAD, HEADER_H, W - 2.0 * PAD, c.size().h - HEADER_H - PAD);
            c.text(msg, r, TextStyle::Body, Color::TextDim, Align::Center);
            return;
        }
        let clear = Rect::new(W - PAD - CLEAR_ALL_W, 8.0, CLEAR_ALL_W, 22.0);
        c.text(CLEAR_ALL, clear, TextStyle::Small, Color::Accent, Align::Trailing);
        let (len, first) = (self.items.len(), self.view.first(self.items.len()));
        for i in 0..self.view.visible(len) {
            self.draw_row(c, first + i, i);
        }
        // 放不下時在右緣畫細捲軸，看得出還有多少、現在在哪
        if let Some((top, h)) = logic::scrollbar(len, self.view.capacity(), first) {
            let x = W - 5.0;
            c.fill(Rect::new(x, top, 3.0, h), Color::TextDim, 1.5);
        }
    }
}

fn now_filetime() -> i64 {
    let ft = unsafe { GetSystemTimeAsFileTime() };
    (i64::from(ft.dwHighDateTime) << 32) | i64::from(ft.dwLowDateTime)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ovelo_api::config::parse;

    #[test]
    fn configure_accepts_valid_and_rejects_bad_values() {
        let mut m = Notifications::new();
        assert!(m.configure(&parse("rows = 3\nannounce = false").unwrap()).is_ok());
        assert_eq!(m.view.rows(), 3);
        assert!(!m.announce);
        assert!(m.configure(&parse("rows = 9").unwrap()).is_err());
        assert!(m.configure(&parse("announce = \"yes\"").unwrap()).is_err());
        assert_eq!(m.view.rows(), 3, "錯誤時保留原本的設定");
        assert!(m.configure(&Table::new("module.notifications")).is_ok());
        assert_eq!(m.view.rows(), DEFAULT_ROWS);
    }

    #[test]
    fn own_notifications_are_newest_first_and_capped() {
        let mut m = Notifications::new();
        for n in 0..(MAX_OWN + 5) {
            m.push_own(&format!("第 {n} 則"), "");
        }
        assert_eq!(m.items.len(), MAX_OWN);
        assert!(m.items.windows(2).all(|w| w[0].sort >= w[1].sort));
        assert_eq!(m.header, format!("通知 · {MAX_OWN}"));
    }

    #[test]
    fn a_taller_card_shows_and_hits_more_rows() {
        let mut m = Notifications::new();
        for n in 0..10 {
            m.push_own(&format!("第 {n} 則"), "");
        }
        m.set_height(m.size().h);
        assert_eq!(m.tooltip(60.0, row_top(DEFAULT_ROWS) + 5.0), None, "自己的高度就是設定的列數");
        m.set_height(logic::height(6));
        assert!(m.tooltip(60.0, row_top(5) + 5.0).is_some());
        assert_eq!(m.tooltip(60.0, row_top(6) + 5.0), None);
        assert_eq!(m.size().h, logic::height(DEFAULT_ROWS), "不會把面板越撐越高");
    }
}
