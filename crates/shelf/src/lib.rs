//! 檔案置物架模組：把檔案拖到膠囊或面板上暫存，之後點一下開啟，或拖到其他程式。
//!
//! 只記住路徑：不搬移、不複製；移除、清空也只拿掉記錄，**絕不刪除原檔**。清單只在記憶體，結束就清空。
//!
//! 效能重點：
//! - 拖放由核心接（`Module::accepts_files`），沒放進任何模式就不註冊。平常沒有任何執行緒或計時器。
//! - 原檔還在不在，只在放下時與面板展開時檢查，在背景執行緒（見 [`worker`]），網路路徑不會卡住畫面。

mod logic;
mod worker;

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};

use ovelo_api::{Align, Canvas, Color, Context, Event, ListView, Module, Rect, Size, Table, TextStyle};

use logic::{HEADER_H, Hit, ICON_W, List, MAX_ITEMS, PAD, ROW_H, Status, W, buttons, clear_button, hit};
use worker::Out;

const DEFAULT_ROWS: usize = 4;
// Segoe Fluent Icons：Delete、FolderOpen、Cancel
const ICON_CLEAR: &str = "\u{E74D}";
const ICON_REVEAL: &str = "\u{E838}";
const ICON_REMOVE: &str = "\u{E711}";

pub struct Shelf {
    list: List,
    view: ListView,
    header: String,
    /// 有人拖著檔案停在面板上：畫醒目的框。
    hover: bool,
    /// 面板展開中（看得到清單，放下時不用另外提示）。
    visible: bool,
    /// 整份清單的檢查還沒做完（可能卡在網路路徑），做完前不再開新的。
    checking: bool,
    tx: Sender<Out>,
    rx: Receiver<Out>,
}

impl Default for Shelf {
    fn default() -> Self {
        Self::new()
    }
}

impl Shelf {
    pub fn new() -> Self {
        let (tx, rx) = channel();
        let mut s = Shelf {
            list: List::default(),
            view: ListView::new(DEFAULT_ROWS),
            header: String::with_capacity(32),
            hover: false,
            visible: false,
            checking: false,
            tx,
            rx,
        };
        s.refresh();
        s
    }

    /// 畫面上第一列是第幾個。
    fn first(&self) -> usize {
        self.view.first(self.list.items().len())
    }

    fn visible_rows(&self) -> usize {
        self.view.visible(self.list.items().len())
    }

    /// 清單改變後更新標題與捲動位置。
    fn refresh(&mut self) {
        self.view.clamp(self.list.items().len());
        self.header.clear();
        self.header.push_str("置物架");
        let n = self.list.items().len();
        if n > 0 {
            let _ = write!(self.header, "・{n} 個");
        }
    }

    /// 重新檢查整份清單。上一次還沒做完就算了，免得卡住的網路路徑越積越多執行緒。
    fn check_all(&mut self, cx: &mut dyn Context) {
        if self.checking || self.list.items().is_empty() {
            return;
        }
        let all = self.list.items().iter().map(|i| (i.id, i.path.clone())).collect();
        self.checking = worker::check(all, true, self.tx.clone(), cx.waker());
    }

    fn drop_files(&mut self, files: Vec<PathBuf>, cx: &mut dyn Context) {
        if files.is_empty() {
            return;
        }
        let added = self.list.add(files);
        self.view.reset();
        self.refresh();
        // 只檢查剛放下的，不等可能卡住的整份檢查
        let new = self.list.items()[..added.kept].iter().map(|i| (i.id, i.path.clone())).collect();
        worker::check(new, false, self.tx.clone(), cx.waker());
        if added.dropped > 0 {
            cx.show_activity(&format!("置物架滿了（最多 {MAX_ITEMS} 個），{} 個沒放進來", added.dropped), Color::Danger, 3500);
        } else if !self.visible {
            cx.show_activity(&format!("已暫存 {} 個項目", added.kept), Color::Accent, 2000);
        }
        cx.request_redraw();
    }

    fn take_results(&mut self, cx: &mut dyn Context) {
        while let Ok(out) = self.rx.try_recv() {
            match out {
                Out::Status(id, status) => {
                    if self.list.set_status(id, status) {
                        cx.request_redraw();
                    }
                }
                Out::AllChecked => self.checking = false,
                Out::RevealFailed => cx.show_activity("打不開檔案所在的資料夾", Color::Danger, 2500),
            }
        }
    }

    fn click(&mut self, x: f32, y: f32, cx: &mut dyn Context) {
        match hit(x, y, self.visible_rows()) {
            Some(Hit::Open(r)) => {
                let Some(item) = self.list.items().get(self.first() + r) else { return };
                if item.status == Status::Missing {
                    cx.show_activity("原檔不存在，可能被搬走或刪除了", Color::Danger, 2500);
                } else {
                    worker::open(item.path.clone());
                }
            }
            Some(Hit::Reveal(r)) => {
                let Some(item) = self.list.items().get(self.first() + r) else { return };
                worker::reveal(item.path.clone(), self.tx.clone(), cx.waker());
            }
            Some(Hit::Remove(r)) => {
                self.list.remove(self.first() + r);
                self.refresh();
                cx.request_redraw();
            }
            Some(Hit::Clear) if !self.list.items().is_empty() => {
                self.list.clear();
                self.refresh();
                cx.request_redraw();
            }
            _ => {}
        }
    }
}

impl Module for Shelf {
    fn id(&self) -> &'static str {
        "shelf"
    }

    /// 隔壁的模組比較高時撐滿卡片，多顯示幾列。
    fn fill_card(&self) -> bool {
        true
    }

    fn set_height(&mut self, height: f32) {
        self.view.fit(height - logic::height(0), ROW_H);
    }

    fn accepts_files(&self) -> bool {
        true
    }

    fn drag_files(&self, x: f32, y: f32) -> Vec<PathBuf> {
        match hit(x, y, self.visible_rows()) {
            Some(Hit::Open(r)) => self
                .list
                .items()
                .get(self.first() + r)
                .filter(|i| i.status != Status::Missing)
                .map(|i| vec![i.path.clone()])
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    fn size(&self) -> Size {
        Size { w: W, h: logic::height(self.view.rows()) }
    }

    fn configure(&mut self, table: &Table) -> Result<(), String> {
        let rows = table.int("rows")?.unwrap_or(DEFAULT_ROWS as i64);
        if !(2..=6).contains(&rows) {
            return Err(format!("[module.shelf] rows = {rows} 超出範圍，請填 2 到 6"));
        }
        self.view.set_rows(rows as usize);
        self.refresh();
        Ok(())
    }

    fn event(&mut self, event: Event, cx: &mut dyn Context) {
        match event {
            Event::Shown => {
                self.visible = true;
                self.check_all(cx);
            }
            Event::Hidden => self.visible = false,
            Event::FilesHover(on) => {
                self.hover = on;
                cx.request_redraw();
            }
            Event::FilesDropped => {
                let files = cx.take_dropped_files();
                self.drop_files(files, cx);
            }
            Event::Wake => self.take_results(cx),
            Event::Click { x, y } => self.click(x, y, cx),
            Event::Wheel { notches, .. } => {
                let moved = self.view.wheel(notches, self.list.items().len());
                if moved {
                    cx.request_redraw();
                }
            }
            _ => {}
        }
    }

    fn tooltip(&self, x: f32, y: f32) -> Option<&str> {
        match hit(x, y, self.visible_rows())? {
            Hit::Clear => (!self.list.items().is_empty()).then_some("清空置物架（不會刪除原檔）"),
            Hit::Open(r) => self.list.items().get(self.first() + r).map(|i| i.full.as_str()),
            Hit::Reveal(_) => Some("在檔案總管顯示"),
            Hit::Remove(_) => Some("從置物架移除（不會刪除原檔）"),
        }
    }

    fn draw(&mut self, c: &mut Canvas) {
        let Size { w, h } = c.size();
        if self.hover {
            c.fill(Rect::new(0.0, 0.0, w, h), Color::Accent, 14.0);
            c.fill(Rect::new(2.0, 2.0, w - 4.0, h - 4.0), Color::Surface, 12.0);
        } else {
            c.fill(Rect::new(0.0, 0.0, w, h), Color::Surface, 14.0);
        }
        let (title, color) = if self.hover { ("放開就暫存在這裡", Color::Accent) } else { (self.header.as_str(), Color::Text) };
        c.text(title, Rect::new(PAD, 6.0, w - 2.0 * PAD - 40.0, HEADER_H - 8.0), TextStyle::Label, color, Align::Leading);
        let items = self.list.items();
        if items.is_empty() {
            let r = Rect::new(PAD, HEADER_H, w - 2.0 * PAD, h - HEADER_H - PAD);
            c.text("把檔案拖到膠囊或這裡暫存", r, TextStyle::Small, Color::TextDim, Align::Center);
            return;
        }
        c.text(ICON_CLEAR, clear_button(), TextStyle::Icon, Color::TextDim, Align::Center);
        let (first, max) = (self.view.first(items.len()), self.view.max_first(items.len()));
        for (r, item) in items.iter().skip(first).take(self.view.capacity()).enumerate() {
            let y = HEADER_H + r as f32 * ROW_H;
            let (reveal, remove) = buttons(r);
            let (note, bad) = match item.status {
                Status::Missing => ("原檔不存在", true),
                Status::Unreachable => ("目前無法存取", true),
                _ => (item.dir.as_str(), false),
            };
            let dim = if bad { Color::Danger } else { Color::TextDim };
            c.text(logic::icon(item), Rect::new(PAD, y, ICON_W, ROW_H), TextStyle::Icon, dim, Align::Center);
            let x = PAD + ICON_W + 8.0;
            let text_w = reveal.x - x - 6.0;
            let name_color = if item.status == Status::Missing { Color::TextDim } else { Color::Text };
            c.text(&item.name, Rect::new(x, y + 3.0, text_w, 20.0), TextStyle::Body, name_color, Align::Leading);
            c.text(note, Rect::new(x, y + 21.0, text_w, 16.0), TextStyle::Small, dim, Align::Leading);
            c.text(ICON_REVEAL, reveal, TextStyle::Icon, Color::TextDim, Align::Center);
            c.text(ICON_REMOVE, remove, TextStyle::Icon, Color::TextDim, Align::Center);
        }
        if max > 0 {
            let rows = self.view.capacity() as f32;
            let track = ROW_H * rows;
            let thumb = (track * rows / items.len() as f32).max(12.0);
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
        let mut m = Shelf::new();
        assert!(m.configure(&parse("rows = 3").unwrap()).is_ok());
        assert_eq!(m.view.rows(), 3);
        assert!(m.configure(&parse("rows = 9").unwrap()).is_err());
        assert!(m.configure(&parse("rows = \"3\"").unwrap()).is_err());
        assert_eq!(m.view.rows(), 3, "錯誤時保留原本的設定");
        assert!(m.configure(&Table::new("module.shelf")).is_ok());
        assert_eq!(m.view.rows(), DEFAULT_ROWS);
    }

    #[test]
    fn drags_out_only_from_rows_with_a_file() {
        let mut m = Shelf::new();
        m.list.add(vec![r"C:\a.txt".into(), r"C:\b.txt".into()]);
        assert_eq!(m.drag_files(60.0, HEADER_H + ROW_H + 5.0), [PathBuf::from(r"C:\b.txt")]);
        assert!(m.drag_files(60.0, 5.0).is_empty(), "標題列不能拖");
        let (_, remove) = buttons(0);
        assert!(m.drag_files(remove.x + 2.0, remove.y + 2.0).is_empty(), "按鈕不能拖");
        let id = m.list.items()[0].id;
        m.list.set_status(id, Status::Missing);
        assert!(m.drag_files(60.0, HEADER_H + 5.0).is_empty(), "原檔不在了就不能拖");
    }

    #[test]
    fn a_taller_card_shows_and_hits_more_rows() {
        let mut m = Shelf::new();
        m.list.add((0..10).map(|n| PathBuf::from(format!(r"C:\{n}.txt"))).collect());
        let y = |r: usize| HEADER_H + r as f32 * ROW_H + 5.0;
        let row = |m: &Shelf, r: usize| m.drag_files(60.0, y(r)).pop();
        m.set_height(m.size().h);
        assert_eq!(row(&m, DEFAULT_ROWS), None, "自己的高度就是設定的列數");
        m.set_height(logic::height(7));
        let last = m.list.items()[6].path.clone();
        assert_eq!(row(&m, 6), Some(last));
        assert_eq!(row(&m, 7), None);
        assert_eq!(m.size().h, logic::height(DEFAULT_ROWS), "不會把面板越撐越高");
    }
}
