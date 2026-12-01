//! 備忘錄模組：顯示 `%APPDATA%\Ovelo\memo.txt` 的待辦事項，點圓圈打勾。
//!
//! 檔案格式（一行一項，和 Markdown 的待辦清單相同，用記事本就能改）：
//! ```text
//! - [ ] 買牛奶
//! - [x] 回信給客戶
//! 沒有前綴的行也算一項（未完成）
//! ```
//! 新增：`ovelo-cli memo "買牛奶"`，或點面板右上角的筆用記事本編輯。
//!
//! 效能重點：
//! - 不監看檔案、不計時：每次面板展開（`Shown`）才在背景執行緒讀一次，讀完 `Wake` 回來。
//! - 打勾、清除已完成也在背景執行緒寫回；畫面先更新，不等寫檔。
//! - 繪製只用結構裡已經存好的字串，不配置記憶體。

mod logic;

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};

use ovelo_api::{Align, Canvas, Color, Context, Event, Module, Rect, Size, Table, TextStyle};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, w};

pub use logic::{Item, append_line, parse, render};
use logic::{CHECK_W, HEADER_H, PAD, ROW_H, Hit, hit};

const W: f32 = 280.0;

pub struct Memo {
    items: Vec<Item>,
    rows: usize,
    scroll: usize,
    wheel_acc: f32,
    /// 「3 項待辦」這類標題文字。
    header: String,
    loading: Option<Receiver<Vec<Item>>>,
    loaded: bool,
}

impl Default for Memo {
    fn default() -> Self {
        Self::new()
    }
}

/// 備忘錄檔案的位置。
pub fn path() -> PathBuf {
    let base = std::env::var_os("APPDATA").map_or_else(std::env::temp_dir, PathBuf::from);
    base.join("Ovelo").join("memo.txt")
}

impl Memo {
    pub fn new() -> Self {
        Memo {
            items: Vec::new(),
            rows: 4,
            scroll: 0,
            wheel_acc: 0.0,
            header: String::with_capacity(32),
            loading: None,
            loaded: false,
        }
    }

    fn load(&mut self, cx: &mut dyn Context) {
        let waker = cx.waker();
        let (tx, rx) = channel();
        let spawned = std::thread::Builder::new().stack_size(64 * 1024).spawn(move || {
            let text = std::fs::read_to_string(path()).unwrap_or_default();
            let _ = tx.send(parse(&text));
            waker.wake();
        });
        if spawned.is_ok() {
            self.loading = Some(rx);
        }
    }

    fn save(&self) {
        let text = render(&self.items);
        let _ = std::thread::Builder::new().stack_size(64 * 1024).spawn(move || {
            let p = path();
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(p, text);
        });
    }

    fn refresh_header(&mut self) {
        use std::fmt::Write as _;
        self.header.clear();
        let open = self.items.iter().filter(|i| !i.done).count();
        if !self.loaded {
            self.header.push_str("備忘錄");
        } else if open == 0 {
            self.header.push_str("備忘錄・都完成了");
        } else {
            let _ = write!(self.header, "備忘錄・{open} 項待辦");
        }
    }

    fn max_scroll(&self) -> usize {
        self.items.len().saturating_sub(self.rows)
    }

    fn click(&mut self, x: f32, y: f32, cx: &mut dyn Context) {
        match hit(x, y, W, self.visible()) {
            Some(Hit::Edit) => open_in_notepad(),
            Some(Hit::ClearDone) => {
                if self.items.iter().any(|i| i.done) {
                    self.items.retain(|i| !i.done);
                    self.scroll = self.scroll.min(self.max_scroll());
                    self.save();
                    self.refresh_header();
                    cx.request_redraw();
                }
            }
            Some(Hit::Row(r)) => {
                if let Some(item) = self.items.get_mut(self.scroll + r) {
                    item.done = !item.done;
                    self.save();
                    self.refresh_header();
                    cx.request_redraw();
                }
            }
            None => {}
        }
    }

    fn visible(&self) -> usize {
        self.items.len().saturating_sub(self.scroll).min(self.rows)
    }
}

fn open_in_notepad() {
    let p = path();
    if !p.exists() {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&p, "- [ ] 第一件事\n");
    }
    let p = HSTRING::from(p.to_string_lossy().as_ref());
    unsafe {
        ShellExecuteW(None, w!("open"), w!("notepad.exe"), &p, PCWSTR::null(), SW_SHOWNORMAL);
    }
}

impl Module for Memo {
    fn id(&self) -> &'static str {
        "memo"
    }

    fn anchor_top(&self) -> bool {
        true
    }

    fn size(&self) -> Size {
        Size { w: W, h: HEADER_H + ROW_H * self.rows as f32 + PAD }
    }

    fn configure(&mut self, table: &Table) -> Result<(), String> {
        let rows = table.int("rows")?.unwrap_or(4);
        if !(2..=8).contains(&rows) {
            return Err(format!("[module.memo] rows = {rows} 超出範圍，請填 2 到 8"));
        }
        self.rows = rows as usize;
        self.scroll = self.scroll.min(self.max_scroll());
        Ok(())
    }

    fn event(&mut self, event: Event, cx: &mut dyn Context) {
        match event {
            // 每次展開都重讀：記事本或 ovelo-cli 可能改過檔案
            Event::Shown => self.load(cx),
            Event::Wake => {
                if let Some(items) = self.loading.as_ref().and_then(|rx| rx.try_recv().ok()) {
                    self.loading = None;
                    self.items = items;
                    self.loaded = true;
                    self.scroll = self.scroll.min(self.max_scroll());
                    self.refresh_header();
                    cx.request_redraw();
                }
            }
            Event::Click { x, y } => self.click(x, y, cx),
            Event::Wheel { notches, .. } => {
                self.wheel_acc += notches;
                let steps = self.wheel_acc.trunc();
                if steps != 0.0 {
                    self.wheel_acc -= steps;
                    let next = (self.scroll as i64 - steps as i64).clamp(0, self.max_scroll() as i64) as usize;
                    if next != self.scroll {
                        self.scroll = next;
                        cx.request_redraw();
                    }
                }
            }
            _ => {}
        }
    }

    /// `ovelo-cli memo` 寫完檔案後送 `reload = true`：重讀，副螢幕儀表板或開著的面板馬上看到新的一項。
    fn receive(&mut self, data: &Table, cx: &mut dyn Context) {
        if data.bool("reload") == Ok(Some(true)) {
            self.load(cx);
        }
    }

    fn tooltip(&self, x: f32, y: f32) -> Option<&str> {
        match hit(x, y, W, self.visible())? {
            Hit::Edit => Some("用記事本編輯備忘錄"),
            Hit::ClearDone => Some("清除已完成的項目"),
            Hit::Row(r) => {
                let item = self.items.get(self.scroll + r)?;
                if x < PAD + CHECK_W {
                    Some(if item.done { "標成未完成" } else { "標成完成" })
                } else {
                    // 文字太長被切掉時，提示看得到全文
                    Some(item.text.as_str())
                }
            }
        }
    }

    fn draw(&mut self, c: &mut Canvas) {
        let Size { w, h } = c.size();
        c.fill(Rect::new(0.0, 0.0, w, h), Color::Surface, 14.0);
        if self.header.is_empty() {
            self.refresh_header();
        }
        c.text(&self.header, Rect::new(PAD, 6.0, w - 2.0 * PAD - 56.0, HEADER_H - 8.0), TextStyle::Label, Color::Text, Align::Leading);
        // Segoe Fluent Icons：Edit、ClearSelection
        let (edit, clear) = logic::buttons(w);
        c.text("\u{E70F}", edit, TextStyle::Icon, Color::TextDim, Align::Center);
        if self.items.iter().any(|i| i.done) {
            c.text("\u{E8E6}", clear, TextStyle::Icon, Color::TextDim, Align::Center);
        }
        if self.loaded && self.items.is_empty() {
            let r = Rect::new(PAD, HEADER_H, w - 2.0 * PAD, ROW_H * 2.0);
            c.text("沒有待辦。點右上角的筆新增", r, TextStyle::Small, Color::TextDim, Align::Center);
            return;
        }
        for (r, item) in self.items.iter().skip(self.scroll).take(self.rows).enumerate() {
            let y = HEADER_H + r as f32 * ROW_H;
            // Segoe Fluent Icons：CheckboxCompositeReversed（打勾）、CircleRing（未完成）
            let (icon, color) = if item.done { ("\u{E73D}", Color::Accent) } else { ("\u{EA3A}", Color::TextDim) };
            c.text(icon, Rect::new(PAD, y, CHECK_W, ROW_H), TextStyle::Icon, color, Align::Center);
            let text_color = if item.done { Color::TextDim } else { Color::Text };
            c.text(&item.text, Rect::new(PAD + CHECK_W + 6.0, y, w - 2.0 * PAD - CHECK_W - 6.0, ROW_H), TextStyle::Body, text_color, Align::Leading);
        }
        if self.max_scroll() > 0 {
            // 右側細捲軸：看得出還有更多
            let track = ROW_H * self.rows as f32;
            let thumb = (track * self.rows as f32 / self.items.len() as f32).max(12.0);
            let top = HEADER_H + (track - thumb) * self.scroll as f32 / self.max_scroll() as f32;
            c.fill(Rect::new(w - 5.0, top, 3.0, thumb), Color::TextDim, 1.5);
        }
    }
}
