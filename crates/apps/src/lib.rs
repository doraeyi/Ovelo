//! 程式切換模組：讓使用者把 Windows 工作列設成自動隱藏，改用 Ovelo 切換程式。
//!
//! 效能重點：
//! - 不輪詢。背景執行緒用 Shell hook 接收「視窗開啟／關閉／切到前景／標題改變」，面板收起時只記 dirty、不喚醒主執行緒。
//! - 展開時才列舉視窗（dirty 時），圖示也只在展開時讀，讀完依視窗快取，關掉的視窗連同圖示一起丟掉。
//! - 繪製時不配置記憶體：標題、頁碼字串都存在結構裡。

mod logic;
mod win;
mod worker;

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use logic::{GAP, GRID_H, GRID_W, HEIGHT, Hit, PAD, PAGER_W, PER_PAGE, TILE_H, TILE_W, WIDTH};
use ovelo_api::{Align, Canvas, Color, Context, Event, Image, Module, Rect, Size, Table, TextStyle};

/// 圖示大小（DIP）。
const ICON: f32 = 28.0;
/// Segoe Fluent Icons：拿不到圖示時的通用程式圖示、分頁箭頭。
const GLYPH_APP: &str = "\u{E737}";
const GLYPH_UP: &str = "\u{E70E}";
const GLYPH_DOWN: &str = "\u{E70D}";

struct Entry {
    hwnd: isize,
    title: String,
    icon: Option<Image>,
    /// 已經請背景讀過圖示（不論成功與否），不再重讀。
    icon_requested: bool,
}

pub struct Apps {
    show_titles: bool,
    shared: Arc<Shared>,
    started: bool,
    visible: bool,
    entries: Vec<Entry>,
    foreground: isize,
    page: usize,
    page_label: String,
    /// 滾輪累積的格數（觸控板一次只送一小格）。
    wheel_acc: f32,
    /// 列舉用的暫存，重複使用。
    scratch: Vec<isize>,
    pending: Vec<isize>,
}

use worker::Shared;

impl Default for Apps {
    fn default() -> Self {
        Self::new()
    }
}

impl Apps {
    pub fn new() -> Self {
        let shared = Arc::new(Shared::default());
        // 第一次展開一定要列舉
        shared.dirty.store(true, Ordering::Relaxed);
        Apps {
            show_titles: true,
            shared,
            started: false,
            visible: false,
            entries: Vec::new(),
            foreground: 0,
            page: 0,
            page_label: String::with_capacity(8),
            wheel_acc: 0.0,
            scratch: Vec::with_capacity(64),
            pending: Vec::with_capacity(64),
        }
    }

    fn start(&mut self, cx: &mut dyn Context) {
        if !self.started {
            self.started = worker::spawn(self.shared.clone(), cx.waker()).is_ok();
        }
    }

    /// 有變動時重新列舉；回傳畫面是否需要更新。
    fn refresh(&mut self) -> bool {
        if !self.shared.dirty.swap(false, Ordering::AcqRel) {
            return false;
        }
        win::enumerate(&mut self.scratch);
        logic::merge_order(&mut self.entries, &self.scratch, |e| e.hwnd, |hwnd| Entry {
            hwnd,
            title: String::new(),
            icon: None,
            icon_requested: false,
        });
        // 標題可能改了（HSHELL_REDRAW），一起重讀；不需要等對方程式回應
        for e in &mut self.entries {
            win::title(e.hwnd, &mut e.title);
        }
        self.foreground = win::foreground();
        self.clamp_page();
        true
    }

    fn clamp_page(&mut self) {
        let pages = logic::page_count(self.entries.len());
        self.page = self.page.min(pages - 1);
        self.page_label.clear();
        let _ = write!(self.page_label, "{}/{}", self.page + 1, pages);
    }

    /// 這一頁還沒讀圖示的視窗，交給背景執行緒。只讀看得到的那一頁。
    fn request_icons(&mut self) {
        self.pending.clear();
        let start = self.page * PER_PAGE;
        for e in self.entries.iter_mut().skip(start).take(PER_PAGE) {
            if !e.icon_requested {
                e.icon_requested = true;
                self.pending.push(e.hwnd);
            }
        }
        self.shared.request_icons(&self.pending);
    }

    fn take_icons(&mut self) -> bool {
        let Ok(mut icons) = self.shared.icons.lock() else { return false };
        let mut changed = false;
        for icon in icons.drain(..) {
            if let Some(e) = self.entries.iter_mut().find(|e| e.hwnd == icon.hwnd) {
                e.icon = icon.pixels.and_then(|p| Image::from_bgra(icon.size, icon.size, p));
                changed = true;
            }
        }
        changed
    }

    fn update(&mut self, cx: &mut dyn Context) {
        // 收起時被喚醒（圖示讀完）只收圖示，不列舉；展開時才看 dirty
        let mut changed = self.visible && self.refresh();
        changed |= self.take_icons();
        if self.visible {
            self.request_icons();
        }
        if changed {
            cx.request_redraw();
        }
    }

    fn click(&mut self, x: f32, y: f32, cx: &mut dyn Context) {
        let pages = logic::page_count(self.entries.len());
        match logic::hit(x, y, pages > 1) {
            Hit::Tile(i) => {
                if let Some(e) = self.entries.get(self.page * PER_PAGE + i) {
                    win::activate(e.hwnd);
                }
            }
            Hit::PrevPage => self.turn(pages - 1, cx),
            Hit::NextPage => self.turn(1, cx),
            Hit::None => {}
        }
    }

    /// 滾輪翻頁：往下是下一頁。和箭頭不同，到頭就停，不會繞回去。
    fn wheel(&mut self, notches: f32, cx: &mut dyn Context) {
        let next = logic::wheel_page(&mut self.wheel_acc, notches, self.page, logic::page_count(self.entries.len()));
        if next > self.page {
            self.turn(next - self.page, cx);
        } else if next < self.page {
            self.page = next;
            self.turn(0, cx);
        }
    }

    /// 往後翻 `by` 頁（循環）。
    fn turn(&mut self, by: usize, cx: &mut dyn Context) {
        let pages = logic::page_count(self.entries.len());
        self.page = (self.page + by) % pages;
        self.clamp_page();
        self.request_icons();
        cx.request_redraw();
    }
}

impl Drop for Apps {
    fn drop(&mut self) {
        self.shared.stop();
    }
}

impl Module for Apps {
    fn id(&self) -> &'static str {
        "apps"
    }

    fn size(&self) -> Size {
        Size { w: WIDTH, h: HEIGHT }
    }

    fn configure(&mut self, table: &Table) -> Result<(), String> {
        let show_titles = table.bool("show_titles")?.unwrap_or(true);
        self.show_titles = show_titles;
        Ok(())
    }

    fn event(&mut self, event: Event, cx: &mut dyn Context) {
        match event {
            Event::Hidden => {
                self.visible = false;
                self.shared.visible.store(false, Ordering::Release);
                // 第一個事件：開始接收 Shell hook，收起時的變動才記得到 dirty
                self.start(cx);
            }
            Event::Shown => {
                self.visible = true;
                self.shared.visible.store(true, Ordering::Release);
                self.start(cx);
                self.update(cx);
            }
            Event::Wake => self.update(cx),
            Event::Click { x, y } => self.click(x, y, cx),
            Event::Wheel { notches, .. } => self.wheel(notches, cx),
            _ => {}
        }
    }

    fn tooltip(&self, x: f32, y: f32) -> Option<&str> {
        let pages = logic::page_count(self.entries.len());
        match logic::hit(x, y, pages > 1) {
            Hit::Tile(i) => self.entries.get(self.page * PER_PAGE + i).map(|e| e.title.as_str()),
            Hit::PrevPage => Some("上一頁"),
            Hit::NextPage => Some("下一頁"),
            Hit::None => None,
        }
    }

    fn draw(&mut self, c: &mut Canvas) {
        let Size { w, h } = c.size();
        c.fill(Rect::new(0.0, 0.0, w, h), Color::Surface, 14.0);
        if self.entries.is_empty() {
            c.text("沒有開著的視窗", Rect::new(0.0, 0.0, w, h), TextStyle::Body, Color::TextDim, Align::Center);
            return;
        }
        let start = self.page * PER_PAGE;
        let fg = self.foreground;
        let show_titles = self.show_titles;
        for (i, e) in self.entries.iter_mut().skip(start).take(PER_PAGE).enumerate() {
            let (x, y) = logic::tile_rect(i);
            let active = e.hwnd == fg;
            if active {
                c.fill(Rect::new(x, y, TILE_W, TILE_H), Color::Background, 8.0);
                // 像工作列一樣，在下緣畫一條強調色的小橫線
                c.fill(Rect::new(x + TILE_W / 2.0 - 8.0, y + TILE_H - 4.0, 16.0, 3.0), Color::Accent, 1.5);
            }
            let icon_y = if show_titles { y + 6.0 } else { y + (TILE_H - ICON) / 2.0 };
            let icon_rect = Rect::new(x + (TILE_W - ICON) / 2.0, icon_y, ICON, ICON);
            match e.icon.as_mut() {
                Some(img) => c.image(img, icon_rect, 0.0),
                None => c.text(GLYPH_APP, icon_rect, TextStyle::Icon, Color::TextDim, Align::Center),
            }
            if show_titles {
                let color = if active { Color::Text } else { Color::TextDim };
                c.text(&e.title, Rect::new(x + 2.0, y + 36.0, TILE_W - 4.0, 14.0), TextStyle::Small, color, Align::Center);
            }
        }
        if self.entries.len() > PER_PAGE {
            let px = PAD + GRID_W + GAP;
            c.text(GLYPH_UP, Rect::new(px, PAD, PAGER_W, 28.0), TextStyle::Icon, Color::Text, Align::Center);
            c.text(&self.page_label, Rect::new(px - 4.0, PAD + GRID_H / 2.0 - 8.0, PAGER_W + 8.0, 16.0), TextStyle::Small, Color::TextDim, Align::Center);
            c.text(GLYPH_DOWN, Rect::new(px, PAD + GRID_H - 28.0, PAGER_W, 28.0), TextStyle::Icon, Color::Text, Align::Center);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ovelo_api::config::parse;

    #[test]
    fn configure_validates_types() {
        let mut m = Apps::new();
        let t = parse("[module.apps]\nshow_titles = false\n").unwrap();
        let t = t.table("module").and_then(|m| m.table("apps")).unwrap();
        assert!(m.configure(t).is_ok());
        assert!(!m.show_titles);
        let bad = parse("[module.apps]\nshow_titles = 1\n").unwrap();
        let bad = bad.table("module").and_then(|m| m.table("apps")).unwrap();
        assert!(m.configure(bad).is_err());
        assert!(!m.show_titles, "錯誤時保留原本的設定");
    }
}
