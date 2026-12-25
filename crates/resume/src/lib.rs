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

use ovelo_api::{Align, Canvas, Color, Context, Event, ListView, Module, Rect, Size, Table, TextStyle};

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
    view: ListView,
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
            view: ListView::new(DEFAULT_ROWS),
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
        for i in state.tracker.recent().into_iter().filter(|i| worker::alive(i.win)) {
            let mut ago = String::new();
            logic::write_ago(&mut ago, now.saturating_sub(i.left));
            // 標題前面的空白一起去掉，short 才能當成從頭算的長度
            let title = i.title.trim().to_owned();
            let short = logic::short_title(&title).len();
            self.items.push(Row { win: i.win, title, short, ago });
        }
        drop(state);
        self.view.clamp(self.items.len());
        cx.request_redraw();
        cx.kill_timer(TICK);
        if !self.items.is_empty() {
            cx.set_timer(TICK, 60_000);
        }
    }

    /// 這個位置是哪一列。
    fn at(&self, x: f32, y: f32) -> Option<&Row> {
        let len = self.items.len();
        hit(x, y, self.view.visible(len)).map(|r| &self.items[self.view.first(len) + r])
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
        let cue = table.bool("cue")?.unwrap_or(true);
        let rows = table.int("rows")?.unwrap_or(DEFAULT_ROWS as i64);
        if !(2..=6).contains(&rows) {
            return Err(format!("[module.resume] rows = {rows} 超出範圍，請填 2 到 6"));
        }
        self.cue = cue;
        self.view.set_rows(rows as usize);
        Ok(())
    }

    fn event(&mut self, event: Event, cx: &mut dyn Context) {
        if !self.started {
            self.started = worker::spawn(self.shared.clone(), cx.waker()).is_ok();
        }
        match event {
            Event::Shown => {
                self.visible = true;
                self.view.reset(); // 每次展開從最近的開始看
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
                if let Some(win) = self.at(x, y).map(|i| i.win) {
                    self.go(win, cx);
                }
            }
            Event::Wheel { notches, .. } => {
                let moved = self.view.wheel(notches, self.items.len());
                if moved {
                    cx.request_redraw();
                }
            }
            _ => {}
        }
    }

    fn tooltip(&self, x: f32, y: f32) -> Option<&str> {
        self.at(x, y).map(|i| i.title.as_str())
    }

    fn draw(&mut self, c: &mut Canvas) {
        let Size { w, h } = c.size();
        c.fill(Rect::new(0.0, 0.0, w, h), Color::Surface, 14.0);
        c.text("回到剛才", Rect::new(PAD, 6.0, w - 2.0 * PAD, HEADER_H - 8.0), TextStyle::Label, Color::Text, Align::Leading);
        if self.items.is_empty() {
            let r = Rect::new(PAD, HEADER_H, w - 2.0 * PAD, h - HEADER_H - PAD);
            c.text("切換視窗後，剛才在看的會列在這裡", r, TextStyle::Small, Color::TextDim, Align::Center);
            return;
        }
        const AGO_W: f32 = 72.0;
        let (first, max) = (self.view.first(self.items.len()), self.view.max_first(self.items.len()));
        for (n, i) in self.items.iter().skip(first).take(self.view.capacity()).enumerate() {
            let y = row(n).y;
            c.text(&i.title[..i.short], Rect::new(PAD, y, w - 2.0 * PAD - AGO_W - 8.0, ROW_H), TextStyle::Body, Color::Text, Align::Leading);
            c.text(&i.ago, Rect::new(w - PAD - AGO_W, y, AGO_W, ROW_H), TextStyle::Small, Color::TextDim, Align::Trailing);
        }
        if max > 0 {
            let rows = self.view.capacity() as f32;
            let track = ROW_H * rows;
            let thumb = (track * rows / self.items.len() as f32).max(12.0);
            let top = HEADER_H + (track - thumb) * first as f32 / max as f32;
            c.fill(Rect::new(w - 5.0, top, 3.0, thumb), Color::TextDim, 1.5);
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
        assert_eq!((m.cue, m.view.rows()), (false, 2));
        assert!(m.configure(&parse("cue = true\nrows = 9").unwrap()).is_err());
        assert!(m.configure(&parse("cue = 1").unwrap()).is_err());
        assert_eq!((m.cue, m.view.rows()), (false, 2), "錯誤時保留原本的設定");
        assert!(m.configure(&Table::new("module.resume")).is_ok());
        assert_eq!((m.cue, m.view.rows()), (true, DEFAULT_ROWS));
    }

    #[test]
    fn a_taller_card_shows_and_hits_more_rows() {
        let mut m = Resume::new();
        for n in 0..10 {
            let title = format!("視窗 {n}");
            m.items.push(Row { win: Win { hwnd: n, pid: 1 }, short: title.len(), title, ago: String::new() });
        }
        let y = |r: usize| HEADER_H + r as f32 * ROW_H + 5.0;
        m.set_height(m.size().h);
        assert_eq!(m.tooltip(60.0, y(DEFAULT_ROWS)), None, "自己的高度就是設定的列數");
        m.set_height(logic::height(7));
        assert_eq!(m.tooltip(60.0, y(6)), Some("視窗 6"));
        assert!(m.view.wheel(-9.0, m.items.len()));
        assert_eq!(m.tooltip(60.0, y(0)), Some("視窗 3"), "捲到底，點到的是畫面上那一列");
        assert_eq!(m.size().h, logic::height(DEFAULT_ROWS), "不會把面板越撐越高");
    }
}
