//! Outlook 會議模組：今天接下來的會議（傳統版 Outlook）。
//!
//! 效能重點：
//! - 不常駐、不監聽：每次面板展開（`Shown`）才開一條背景執行緒，用 COM 問一次已經開著的 Outlook，問完就結束。
//! - 展開期間只在整分喚醒，更新「還有幾分鐘」；收起時核心會停掉計時器。
//! - 顯示用的字串在資料更新時寫好，`draw` 不配置記憶體。
//!
//! 限制：新版 Outlook（olk.exe）沒有 COM 介面，讀不到；Outlook 沒開時顯示提示，不會替使用者啟動 Outlook。

mod com;
#[cfg(test)]
mod countdown_tests;
pub mod logic;

use std::sync::mpsc::{Receiver, channel};

use ovelo_api::{Align, Canvas, Color, Context, Event, ListView, Module, Rect, Size, Table, TextStyle};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, w};

use com::Fetch;
use logic::Meeting;

const TICK: u8 = 0;
/// 一直看得到時每幾分鐘重新讀一次會議（每分鐘的倒數不必問 Outlook）。
const REFETCH_MINUTES: u8 = 5;
const W: f32 = 300.0;
const PAD: f32 = 14.0;
const HEADER_H: f32 = 36.0;
const ROW_H: f32 = 36.0;
const TIME_W: f32 = 92.0;
const NOT_INSTALLED: &str = "只能讀傳統版 Outlook，這台電腦沒有安裝";

struct Row {
    range: String,
    title: String,
    /// 提示文字：主旨與地點的全文。
    tip: String,
    /// 正在進行中，左邊的直線用強調色。
    current: bool,
}

pub struct Outlook {
    view: ListView,
    meetings: Vec<Meeting>,
    lines: Vec<Row>,
    header: String,
    /// 讀不到時的說明（Outlook 沒開、發生錯誤）；空字串代表正常。
    status: String,
    /// 電腦上沒有傳統版 Outlook，點了也沒有東西可以開。
    missing: bool,
    loading: Option<Receiver<Fetch>>,
    /// 上次問 Outlook 之後過了幾分鐘。一直看得到時（面板固定開著、副螢幕儀表板）每 5 分鐘重問一次，接住新排的會議。
    minutes: u8,
}

impl Default for Outlook {
    fn default() -> Self {
        Self::new()
    }
}

impl Outlook {
    pub fn new() -> Self {
        Outlook {
            view: ListView::new(3),
            meetings: Vec::new(),
            lines: Vec::new(),
            header: "Outlook 會議".to_owned(),
            status: String::new(),
            missing: false,
            loading: None,
            minutes: 0,
        }
    }

    fn fetch(&mut self, cx: &mut dyn Context) {
        if self.loading.is_some() {
            return;
        }
        let waker = cx.waker();
        let (tx, rx) = channel();
        // COM 呼叫 Outlook 可能要幾百毫秒，放背景執行緒；做完就結束
        let spawned = std::thread::Builder::new().stack_size(256 * 1024).spawn(move || {
            let _ = tx.send(com::fetch());
            waker.wake();
        });
        if spawned.is_ok() {
            self.loading = Some(rx);
        }
    }

    /// 依現在時間丟掉已結束的會議、更新所有顯示文字，並排定下一個整分喚醒。
    fn refresh(&mut self, now: f64, cx: &mut dyn Context) {
        self.meetings.retain(|m| m.end > now);
        if self.status.is_empty() {
            logic::write_header(&self.meetings, now, &mut self.header);
        }
        self.lines.clear();
        for m in &self.meetings {
            let mut range = String::new();
            logic::write_range(m, &mut range);
            let title = if m.subject.is_empty() { "（沒有主旨）".to_owned() } else { m.subject.clone() };
            let tip = if m.location.is_empty() { title.clone() } else { format!("{title}\n地點：{}", m.location) };
            self.lines.push(Row { range, title, tip, current: logic::is_current(m, now) });
        }
        self.view.clamp(self.lines.len());
        cx.request_redraw();
        // 下一個整分（多 1 秒，確保分鐘數已經換了）
        let sec = ((now - now.floor()) * 86400.0) as u32 % 60;
        cx.set_timer(TICK, (60 - sec) * 1000 + 1000);
    }

    fn apply(&mut self, fetch: Fetch, cx: &mut dyn Context) {
        self.status.clear();
        self.missing = matches!(fetch, Fetch::NotInstalled);
        let now = match fetch {
            Fetch::Ok { meetings, now } => {
                self.meetings = meetings;
                now
            }
            Fetch::NotInstalled | Fetch::NotRunning => {
                self.meetings.clear();
                self.status.push_str(if self.missing { NOT_INSTALLED } else { "沒有開啟傳統版 Outlook" });
                self.header.clear();
                self.header.push_str("Outlook 會議");
                com::now_ole()
            }
            Fetch::Failed(e) => {
                // 標題不能停在上次的倒數
                self.header.clear();
                self.header.push_str("Outlook 會議");
                self.status.push_str("讀取行事曆失敗：");
                self.status.push_str(&e);
                com::now_ole()
            }
        };
        self.refresh(now, cx);
    }
}

/// 給 examples/outlook_probe.rs 用：讀一次今天的會議，回傳可讀的文字。
#[doc(hidden)]
pub fn probe() -> String {
    match com::fetch() {
        Fetch::Ok { meetings, .. } if meetings.is_empty() => "今天沒有其他會議".into(),
        Fetch::Ok { meetings, .. } => meetings
            .iter()
            .map(|m| {
                let mut r = String::new();
                logic::write_range(m, &mut r);
                format!("{r}  {}  {}", m.subject, m.location)
            })
            .collect::<Vec<_>>()
            .join("
"),
        Fetch::NotInstalled => NOT_INSTALLED.into(),
        Fetch::NotRunning => "沒有開啟傳統版 Outlook".into(),
        Fetch::Failed(e) => format!("失敗：{e}"),
    }
}

fn height_for(rows: usize) -> f32 {
    HEADER_H + ROW_H * rows as f32 + 8.0
}

fn open_calendar() {
    unsafe {
        ShellExecuteW(None, w!("open"), w!("outlook.exe"), w!("/select outlook:calendar"), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

impl Module for Outlook {
    fn id(&self) -> &'static str {
        "outlook"
    }

    /// 隔壁的模組比較高時撐滿卡片，多顯示幾列。
    fn fill_card(&self) -> bool {
        true
    }

    fn set_height(&mut self, height: f32) {
        self.view.fit(height - height_for(0), ROW_H);
    }

    fn size(&self) -> Size {
        Size { w: W, h: height_for(self.view.rows()) }
    }

    fn configure(&mut self, table: &Table) -> Result<(), String> {
        let rows = table.int("rows")?.unwrap_or(3);
        if !(1..=5).contains(&rows) {
            return Err(format!("[module.outlook] rows = {rows} 超出範圍，請填 1 到 5"));
        }
        self.view.set_rows(rows as usize);
        Ok(())
    }

    fn event(&mut self, event: Event, cx: &mut dyn Context) {
        match event {
            Event::Shown => {
                self.minutes = 0;
                self.view.reset(); // 每次展開從最近的會議開始看
                self.fetch(cx);
                // 收著時計時器是停的：先把上次的會議換成現在的倒數，不用等 Outlook 回答
                if !self.meetings.is_empty() {
                    self.refresh(com::now_ole(), cx);
                }
            }
            Event::Wake => {
                if let Some(f) = self.loading.as_ref().and_then(|rx| rx.try_recv().ok()) {
                    self.loading = None;
                    self.apply(f, cx);
                }
            }
            Event::Timer(TICK) => {
                self.minutes += 1;
                if self.minutes >= REFETCH_MINUTES {
                    self.minutes = 0;
                    self.fetch(cx);
                }
                self.refresh(com::now_ole(), cx);
            }
            Event::Click { .. } if self.missing => {}
            Event::Click { y, .. } if y < HEADER_H || !self.status.is_empty() => open_calendar(),
            Event::Wheel { notches, .. } => {
                let moved = self.view.wheel(notches, self.lines.len());
                if moved {
                    cx.request_redraw();
                }
            }
            _ => {}
        }
    }

    fn tooltip(&self, _x: f32, y: f32) -> Option<&str> {
        if self.missing {
            return None;
        }
        if y < HEADER_H || !self.status.is_empty() {
            return Some("開啟 Outlook 行事曆");
        }
        let r = ((y - HEADER_H) / ROW_H) as usize;
        let len = self.lines.len();
        (r < self.view.visible(len)).then(|| self.lines[self.view.first(len) + r].tip.as_str())
    }

    fn draw(&mut self, c: &mut Canvas) {
        let Size { w, h } = c.size();
        c.fill(Rect::new(0.0, 0.0, w, h), Color::Surface, 14.0);
        // Segoe Fluent Icons：Calendar
        c.text("\u{E787}", Rect::new(PAD - 2.0, 6.0, 22.0, HEADER_H - 8.0), TextStyle::Icon, Color::Accent, Align::Center);
        c.text(&self.header, Rect::new(PAD + 26.0, 6.0, w - 2.0 * PAD - 26.0, HEADER_H - 8.0), TextStyle::Label, Color::Text, Align::Leading);
        let body = Rect::new(PAD, HEADER_H, w - 2.0 * PAD, h - HEADER_H - 8.0);
        if !self.status.is_empty() {
            c.text(&self.status, body, TextStyle::Small, Color::TextDim, Align::Center);
            return;
        }
        if self.loading.is_some() && self.lines.is_empty() {
            c.text("讀取中…", body, TextStyle::Small, Color::TextDim, Align::Center);
            return;
        }
        let (first, max) = (self.view.first(self.lines.len()), self.view.max_first(self.lines.len()));
        for (i, l) in self.lines.iter().skip(first).take(self.view.capacity()).enumerate() {
            let y = HEADER_H + i as f32 * ROW_H;
            c.fill(Rect::new(PAD, y + 4.0, 3.0, ROW_H - 8.0), if l.current { Color::Accent } else { Color::TextDim }, 1.5);
            c.text(&l.range, Rect::new(PAD + 10.0, y, TIME_W, ROW_H), TextStyle::Small, Color::TextDim, Align::Leading);
            c.text(&l.title, Rect::new(PAD + 10.0 + TIME_W, y, w - 2.0 * PAD - 10.0 - TIME_W, ROW_H), TextStyle::Body, Color::Text, Align::Leading);
        }
        if max > 0 {
            let rows = self.view.capacity() as f32;
            let track = ROW_H * rows;
            let thumb = (track * rows / self.lines.len() as f32).max(12.0);
            let top = HEADER_H + (track - thumb) * first as f32 / max as f32;
            c.fill(Rect::new(w - 5.0, top, 3.0, thumb), Color::TextDim, 1.5);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_taller_card_shows_and_hits_more_rows() {
        let mut m = Outlook::new();
        for n in 0..8 {
            m.lines.push(Row { range: String::new(), title: String::new(), tip: format!("會議 {n}"), current: false });
        }
        let y = |r: usize| HEADER_H + r as f32 * ROW_H + 5.0;
        m.set_height(m.size().h);
        assert_eq!(m.tooltip(60.0, y(2)), Some("會議 2"));
        assert_eq!(m.tooltip(60.0, y(3)), None, "自己的高度就是設定的列數");
        m.set_height(height_for(5));
        assert_eq!(m.tooltip(60.0, y(4)), Some("會議 4"));
        assert!(m.view.wheel(-9.0, m.lines.len()));
        assert_eq!(m.tooltip(60.0, y(0)), Some("會議 3"), "捲到底，提示是畫面上那一列");
        assert_eq!(m.size().h, height_for(3), "不會把面板越撐越高");
    }
}
