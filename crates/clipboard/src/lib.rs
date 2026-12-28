//! 剪貼簿歷史模組：記住最近複製的文字，點一下再放回剪貼簿；可以釘選、刪除單則、全部清除。
//!
//! 隱私：
//! - 標示「不要記錄」的內容（密碼管理員、無痕視窗等，見 [`logic::may_record`]）一律略過，連內容都不讀。
//! - 歷史只放在記憶體，結束就消失；`persist = true` 才用 DPAPI 加密存到磁碟，關掉時刪除檔案。
//! - 內容不寫進 log、trace 或錯誤訊息；裝內容的型別不實作 `Debug`。
//!
//! 效能重點：
//! - 核心用系統的 `WM_CLIPBOARDUPDATE` 通知，不輪詢；沒放進任何模式就不註冊。
//! - 讀寫剪貼簿、加密、存檔都在背景執行緒（見 [`worker`]），它平常停在 `recv()`。
//! - 繪製只用記錄時就準備好的一行預覽，不配置記憶體。

pub mod logic;
pub mod worker;

use std::fmt::Write as _;
use std::sync::mpsc::{Receiver, Sender};

use ovelo_api::{Align, Canvas, Color, Context, Event, ListView, Module, Rect, Size, Table, TextStyle};

use logic::{HEADER_H, History, Hit, MAX_PINNED, PAD, ROW_H, W, clear_button, hit, row};
use worker::{Cmd, Out};

const DEFAULT_ROWS: usize = 5;
// Segoe Fluent Icons：Delete、Pin、Pinned、Cancel
const ICON_CLEAR: &str = "\u{E74D}";
const ICON_PIN: &str = "\u{E718}";
const ICON_PINNED: &str = "\u{E840}";
const ICON_DELETE: &str = "\u{E711}";

/// 磁碟上的存檔目前是什麼狀態。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Disk {
    /// 還沒處理（啟動時，或設定剛改）。
    Unknown,
    /// 沒有開：檔案已要求刪除。
    Off,
    /// 正在讀舊的歷史，讀完之前不能存（會蓋掉還沒讀到的）。
    Loading,
    /// 存檔讀不到。先不存（會蓋掉舊的），下次清單改變時再讀一次。
    Failed,
    /// 每次改變就存。
    On,
}

pub struct Clipboard {
    history: History,
    view: ListView,
    persist: bool,
    /// 設定成功套用過。設定有錯時 `persist` 只是預設值，不能照它去刪使用者的存檔。
    configured: bool,
    disk: Disk,
    header: String,
    tx: Option<Sender<Cmd>>,
    rx: Option<Receiver<Out>>,
}

impl Default for Clipboard {
    fn default() -> Self {
        Self::new()
    }
}

impl Clipboard {
    pub fn new() -> Self {
        let mut c = Clipboard {
            history: History::default(),
            view: ListView::new(DEFAULT_ROWS),
            persist: false,
            configured: false,
            disk: Disk::Unknown,
            header: String::with_capacity(32),
            tx: None,
            rx: None,
        };
        c.refresh();
        c
    }

    fn send(&self, cmd: Cmd) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(cmd);
        }
    }

    /// 讓磁碟狀態跟上 `persist` 設定。背景執行緒還沒開時，等第一個事件再做；設定還沒成功套用過就不碰磁碟。
    fn sync_disk(&mut self) {
        if self.tx.is_none() || !self.configured {
            return;
        }
        if self.persist && matches!(self.disk, Disk::Unknown | Disk::Off) {
            self.disk = Disk::Loading;
            self.send(Cmd::Load);
        } else if !self.persist && self.disk != Disk::Off {
            self.disk = Disk::Off;
            self.send(Cmd::Delete);
        }
    }

    /// 清單改變後：更新標題、修正捲動位置、需要的話存檔。
    fn changed(&mut self, cx: &mut dyn Context) {
        self.refresh();
        match self.disk {
            Disk::On => self.send(Cmd::Save(self.history.encode())),
            Disk::Failed => {
                self.disk = Disk::Loading;
                self.send(Cmd::Load);
            }
            _ => {}
        }
        cx.request_redraw();
    }

    fn refresh(&mut self) {
        self.view.clamp(self.history.items().len());
        self.header.clear();
        self.header.push_str("剪貼簿");
        let n = self.history.items().len();
        if n > 0 {
            let _ = write!(self.header, "・{n} 則");
        }
    }

    /// 畫面上第一列是第幾則。
    fn first(&self) -> usize {
        self.view.first(self.history.items().len())
    }

    fn visible(&self) -> usize {
        self.view.visible(self.history.items().len())
    }

    fn take_results(&mut self, cx: &mut dyn Context) {
        while let Some(out) = self.rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            match out {
                Out::Text(text) => {
                    if self.history.add(text) {
                        self.changed(cx);
                    }
                }
                Out::Wrote(true) => cx.show_activity("已複製", Color::Accent, 1500),
                Out::Wrote(false) => cx.show_activity("剪貼簿被其他程式占用，請再點一次", Color::Danger, 3000),
                Out::DiskError(text) => cx.show_activity(text, Color::Danger, 4000),
                Out::LoadFailed => {
                    if self.disk == Disk::Loading {
                        self.disk = Disk::Failed;
                    }
                }
                Out::Loaded(old) => {
                    // 讀的期間又把 persist 關掉了：不要把舊歷史帶回來
                    if self.disk == Disk::Loading {
                        self.disk = Disk::On;
                        let had_new = !self.history.items().is_empty();
                        self.history.merge_older(old);
                        self.refresh();
                        // 只是讀回來就不必再寫一次：設定視窗的預覽也會讀，不可以拿它的舊資料蓋掉本體剛存的
                        if had_new {
                            self.changed(cx);
                        }
                        cx.request_redraw();
                    }
                }
            }
        }
    }

    fn click(&mut self, x: f32, y: f32, cx: &mut dyn Context) {
        let first = self.first();
        match hit(x, y, self.visible()) {
            Some(Hit::Clear) => {
                if !self.history.has_unpinned() {
                    return;
                }
                self.history.clear_unpinned();
            }
            Some(Hit::Copy(r)) => {
                let i = first + r;
                let Some(text) = self.history.items().get(i).map(|e| e.text.clone()) else { return };
                self.send(Cmd::Write(text));
                self.history.touch(i);
            }
            Some(Hit::Pin(r)) => {
                if !self.history.toggle_pin(first + r) {
                    cx.show_activity(&format!("最多釘選 {MAX_PINNED} 則"), Color::Danger, 2500);
                    return;
                }
            }
            Some(Hit::Delete(r)) => self.history.remove(first + r),
            None => return,
        }
        self.changed(cx);
    }
}

impl Module for Clipboard {
    fn id(&self) -> &'static str {
        "clipboard"
    }

    /// 隔壁的模組比較高時撐滿卡片，多顯示幾列。
    fn fill_card(&self) -> bool {
        true
    }

    fn set_height(&mut self, height: f32) {
        self.view.fit(height - logic::height(0), ROW_H);
    }

    fn watches_clipboard(&self) -> bool {
        true
    }

    fn size(&self) -> Size {
        Size { w: W, h: logic::height(self.view.rows()) }
    }

    fn configure(&mut self, table: &Table) -> Result<(), String> {
        let rows = table.int("rows")?.unwrap_or(DEFAULT_ROWS as i64);
        if !(2..=8).contains(&rows) {
            return Err(format!("[module.clipboard] rows = {rows} 超出範圍，請填 2 到 8"));
        }
        let persist = table.bool("persist")?.unwrap_or(false);
        self.view.set_rows(rows as usize);
        self.persist = persist;
        self.configured = true;
        self.refresh();
        self.sync_disk();
        Ok(())
    }

    fn event(&mut self, event: Event, cx: &mut dyn Context) {
        if self.tx.is_none()
            && let Ok((tx, rx)) = worker::spawn(cx.waker())
        {
            self.tx = Some(tx);
            self.rx = Some(rx);
            self.sync_disk();
        }
        match event {
            Event::ClipboardChanged => self.send(Cmd::Read),
            Event::Wake => self.take_results(cx),
            // 每次展開從最新的開始看
            Event::Shown => {
                if self.view.reset() {
                    cx.request_redraw();
                }
            }
            Event::Click { x, y } => self.click(x, y, cx),
            Event::Wheel { notches, .. } => {
                let moved = self.view.wheel(notches, self.history.items().len());
                if moved {
                    cx.request_redraw();
                }
            }
            _ => {}
        }
    }

    fn tooltip(&self, x: f32, y: f32) -> Option<&str> {
        let entry = |r: usize| self.history.items().get(self.first() + r);
        match hit(x, y, self.visible())? {
            Hit::Clear => self.history.has_unpinned().then_some("全部清除（保留釘選的）"),
            Hit::Copy(r) => entry(r).map(|e| e.preview.as_str()),
            Hit::Pin(r) => entry(r).map(|e| if e.pinned { "取消釘選" } else { "釘選：不會被新內容擠掉" }),
            Hit::Delete(_) => Some("刪除這一則"),
        }
    }

    fn draw(&mut self, c: &mut Canvas) {
        let Size { w, h } = c.size();
        c.fill(Rect::new(0.0, 0.0, w, h), Color::Surface, 14.0);
        c.text(&self.header, Rect::new(PAD, 6.0, w - 2.0 * PAD - 40.0, HEADER_H - 8.0), TextStyle::Label, Color::Text, Align::Leading);
        let items = self.history.items();
        if items.is_empty() {
            let r = Rect::new(PAD, HEADER_H, w - 2.0 * PAD, h - HEADER_H - PAD);
            c.text("複製文字後會出現在這裡", r, TextStyle::Small, Color::TextDim, Align::Center);
            return;
        }
        if self.history.has_unpinned() {
            c.text(ICON_CLEAR, clear_button(), TextStyle::Icon, Color::TextDim, Align::Center);
        }
        let (first, max) = (self.view.first(items.len()), self.view.max_first(items.len()));
        for (r, e) in items.iter().skip(first).take(self.view.capacity()).enumerate() {
            let (text, pin, del) = row(r);
            c.text(&e.preview, text, TextStyle::Body, Color::Text, Align::Leading);
            let (icon, color) = if e.pinned { (ICON_PINNED, Color::Accent) } else { (ICON_PIN, Color::TextDim) };
            c.text(icon, pin, TextStyle::Icon, color, Align::Center);
            c.text(ICON_DELETE, del, TextStyle::Icon, Color::TextDim, Align::Center);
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
        let mut m = Clipboard::new();
        assert!(!m.persist, "預設不存磁碟");
        assert!(m.configure(&parse("rows = 3\npersist = true").unwrap()).is_ok());
        assert_eq!((m.view.rows(), m.persist), (3, true));
        assert!(m.configure(&parse("rows = 9\npersist = false").unwrap()).is_err());
        assert!(m.configure(&parse("rows = 4\npersist = \"yes\"").unwrap()).is_err());
        assert_eq!((m.view.rows(), m.persist), (3, true), "錯誤時保留原本的設定");
        assert!(m.configure(&Table::new("module.clipboard")).is_ok());
        assert_eq!((m.view.rows(), m.persist), (DEFAULT_ROWS, false));
    }

    #[test]
    fn a_config_mistake_never_deletes_saved_history() {
        let mut m = Clipboard::new();
        let (tx, sent) = std::sync::mpsc::channel();
        assert!(m.configure(&parse("rows = 20\npersist = true").unwrap()).is_err());
        m.tx = Some(tx);
        m.sync_disk();
        assert!(sent.try_recv().is_err(), "設定有錯時不碰存檔");
        // 改好之後照常讀回來
        assert!(m.configure(&parse("rows = 5\npersist = true").unwrap()).is_ok());
        assert!(matches!(sent.try_recv(), Ok(Cmd::Load)));
        // 使用者真的關掉才刪除
        assert!(m.configure(&parse("persist = false").unwrap()).is_ok());
        assert!(matches!(sent.try_recv(), Ok(Cmd::Delete)));
    }

    #[test]
    fn a_taller_card_shows_and_hits_more_rows() {
        let mut m = Clipboard::new();
        for n in 0..12 {
            m.history.add(format!("第 {n} 則"));
        }
        let y = |r: usize| logic::HEADER_H + r as f32 * ROW_H + 5.0;
        m.set_height(m.size().h);
        assert_eq!(m.tooltip(60.0, y(DEFAULT_ROWS)), None, "自己的高度就是設定的列數");
        m.set_height(logic::height(8));
        assert_eq!(m.tooltip(60.0, y(7)), Some("第 4 則"), "最新的在最上面");
        assert_eq!(m.tooltip(60.0, y(8)), None);
        assert_eq!(m.size().h, logic::height(DEFAULT_ROWS), "不會把面板越撐越高");
    }
}
