//! 「回到剛才」模組：被打斷之後，點一下回到原本在做的視窗。
//!
//! 什麼時候提醒（規則見 [`logic::Tracker`]）：只在自然的空檔，也就是剛關掉一個視窗（通話、會議結束），
//! 或鎖定一陣子後回來；而且主要在做的事不在眼前。平常切換視窗不會出聲。
//!
//! 關掉的是不是通話，看那個程式剛剛有沒有用過麥克風（見 [`call`]），是的話不管開多久都提醒。
//!
//! 隱私：只記視窗標題與時間，只放在記憶體，結束就消失；不寫檔、不寫 log、不連網。
//!
//! 效能重點：只聽系統的「前景視窗改變」與「鎖定／解鎖」通知，不輪詢（見 [`worker`]）。
//! 計時器只在面板看得到時跑，每分鐘更新一次「幾分鐘前」。

mod call;
pub mod logic;
mod worker;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use ovelo_api::{Align, Canvas, Color, Context, Event, Module, Rect, Size, Table, TextStyle};

use logic::{HEADER_H, PAD, ROW_H, W, Win, hit, row};
use worker::Shared;

const DEFAULT_ROWS: usize = 4;
const CUE_MS: u32 = 8000;
const TICK: u8 = 0;

struct Row {
    win: Win,
    title: String,
    /// 去掉程式名稱後的長度（位元組）。
    short: usize,
    ago: String,
}

pub struct Resume {
    cue: bool,
    rows: usize,
    items: Vec<Row>,
    /// 膠囊上正在提醒的視窗。
    offered: Option<Win>,
    visible: bool,
    started: bool,
    shared: Arc<Shared>,
}

impl Default for Resume {
    fn default() -> Self {
        Self::new()
    }
}

impl Resume {
    pub fn new() -> Self {
        Resume {
            cue: true,
            rows: DEFAULT_ROWS,
            items: Vec::new(),
            offered: None,
            visible: false,
            started: false,
            shared: Arc::default(),
        }
    }

    fn refresh(&mut self, cx: &mut dyn Context) {
        let now = worker::now();
        self.items.clear();
        let state = self.shared.state();
        for i in state.tracker.recent().into_iter().filter(|i| worker::alive(i.win)).take(self.rows) {
            let mut ago = String::new();
            logic::write_ago(&mut ago, now.saturating_sub(i.left));
            // 標題前面的空白一起去掉，short 才能當成從頭算的長度
            let title = i.title.trim().to_owned();
            let short = logic::short_title(&title).len();
            self.items.push(Row { win: i.win, title, short, ago });
        }
        drop(state);
        cx.request_redraw();
        cx.kill_timer(TICK);
        if !self.items.is_empty() {
            cx.set_timer(TICK, 60_000);
        }
    }

    fn go(&mut self, win: Win, cx: &mut dyn Context) {
        if !worker::activate(win) {
            cx.show_activity("那個視窗已經關掉了", Color::Danger, 2500);
        }
    }
}

impl Drop for Resume {
    fn drop(&mut self) {
        self.shared.stop();
    }
}

impl Module for Resume {
    fn id(&self) -> &'static str {
        "resume"
    }

    fn anchor_top(&self) -> bool {
        true
    }

    fn size(&self) -> Size {
        Size { w: W, h: logic::height(self.rows) }
    }

    fn configure(&mut self, table: &Table) -> Result<(), String> {
        let cue = table.bool("cue")?.unwrap_or(true);
        let rows = table.int("rows")?.unwrap_or(DEFAULT_ROWS as i64);
        if !(2..=6).contains(&rows) {
            return Err(format!("[module.resume] rows = {rows} 超出範圍，請填 2 到 6"));
        }
        self.cue = cue;
        self.rows = rows as usize;
        Ok(())
    }

    fn event(&mut self, event: Event, cx: &mut dyn Context) {
        if !self.started {
            self.started = worker::spawn(self.shared.clone(), cx.waker()).is_ok();
        }
        match event {
            Event::Shown => {
                self.visible = true;
                self.shared.visible.store(true, Ordering::Release);
                self.refresh(cx);
            }
            Event::Hidden => {
                self.visible = false;
                self.shared.visible.store(false, Ordering::Release);
            }
            Event::Timer(TICK) => self.refresh(cx),
            Event::Wake => {
                let cue = self.shared.state().cue.take();
                if let Some(cue) = cue.filter(|_| self.cue) {
                    self.offered = Some(cue.win);
                    cx.show_action(&logic::cue_text(&cue), Color::Accent, CUE_MS);
                }
                if self.visible {
                    self.refresh(cx);
                }
            }
            Event::ActivityClicked => {
                if let Some(win) = self.offered.take() {
                    self.go(win, cx);
                }
            }
            Event::Click { x, y } => {
                if let Some(win) = hit(x, y, self.items.len()).map(|r| self.items[r].win) {
                    self.go(win, cx);
                }
            }
            _ => {}
        }
    }

    fn tooltip(&self, x: f32, y: f32) -> Option<&str> {
        hit(x, y, self.items.len()).map(|r| self.items[r].title.as_str())
    }

    fn draw(&mut self, c: &mut Canvas) {
        let Size { w, h } = c.size();
        c.fill(Rect::new(0.0, 0.0, w, h), Color::Surface, 14.0);
        c.text("回到剛才", Rect::new(PAD, 6.0, w - 2.0 * PAD, HEADER_H - 8.0), TextStyle::Label, Color::Text, Align::Leading);
        if self.items.is_empty() {
            let r = Rect::new(PAD, HEADER_H, w - 2.0 * PAD, ROW_H * 2.0);
            c.text("切換視窗後，剛才在看的會列在這裡", r, TextStyle::Small, Color::TextDim, Align::Center);
            return;
        }
        const AGO_W: f32 = 72.0;
        for (n, i) in self.items.iter().enumerate() {
            let y = row(n).y;
            c.text(&i.title[..i.short], Rect::new(PAD, y, w - 2.0 * PAD - AGO_W - 8.0, ROW_H), TextStyle::Body, Color::Text, Align::Leading);
            c.text(&i.ago, Rect::new(w - PAD - AGO_W, y, AGO_W, ROW_H), TextStyle::Small, Color::TextDim, Align::Trailing);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ovelo_api::config::parse;

    #[test]
    fn configure_accepts_valid_and_rejects_bad_values() {
        let mut m = Resume::new();
        assert!(m.configure(&parse("cue = false\nrows = 2").unwrap()).is_ok());
        assert_eq!((m.cue, m.rows), (false, 2));
        assert!(m.configure(&parse("cue = true\nrows = 9").unwrap()).is_err());
        assert!(m.configure(&parse("cue = 1").unwrap()).is_err());
        assert_eq!((m.cue, m.rows), (false, 2), "錯誤時保留原本的設定");
        assert!(m.configure(&Table::new("module.resume")).is_ok());
        assert_eq!((m.cue, m.rows), (true, DEFAULT_ROWS));
    }
}
