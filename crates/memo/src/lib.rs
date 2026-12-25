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
//!   寫之前先重讀，只改相關的行：面板釘住或放在儀表板上時，使用者可能剛用記事本改過檔案。
//! - 繪製只用結構裡已經存好的字串，不配置記憶體。

mod logic;

use std::collections::VecDeque;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, MutexGuard};

use ovelo_api::{Align, Canvas, Color, Context, Event, Module, Rect, Size, Table, TextStyle};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, w};

pub use logic::{Item, append_line, parse};
use logic::{CHECK_W, Change, HEADER_H, PAD, ROW_H, Hit, hit};

const W: f32 = 280.0;

/// 排隊中的讀寫（`None` = 只是重讀）。同一時間只有一個執行緒碰檔案。
#[derive(Default)]
struct Jobs {
    queue: Mutex<VecDeque<Option<Change>>>,
    file: Mutex<()>,
}

/// 背景讀寫的結果。
struct Outcome {
    /// 檔案現在的內容；讀不到時是 None，畫面維持原樣。
    items: Option<Vec<Item>>,
    /// 失敗時要告訴使用者的話。
    error: Option<&'static str>,
}

pub struct Memo {
    items: Vec<Item>,
    rows: usize,
    scroll: usize,
    wheel_acc: f32,
    /// 「3 項待辦」這類標題文字。
    header: String,
    loading: Option<Receiver<Outcome>>,
    jobs: Arc<Jobs>,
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

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 先寫到旁邊再換過去：直接覆寫會先把檔案清空，這時當機的話整份備忘錄就不見了。
fn replace(p: &Path, text: &str) -> std::io::Result<()> {
    // 檔案可能是連結（例如放在同步資料夾）：換掉連結指到的檔案，不是連結本身
    let p = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_owned());
    let tmp = p.with_extension("txt.tmp");
    std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, &p)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// 讀檔並套用修改，回傳最新的清單。讀不到（檔案不存在以外的錯誤）就不寫，免得蓋掉使用者的內容。
fn update(p: &Path, change: Option<&Change>) -> std::io::Result<Vec<Item>> {
    let text = match std::fs::read_to_string(p) {
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        r => r?,
    };
    let Some(change) = change else { return Ok(parse(&text)) };
    let new = logic::apply(&text, change);
    if new != text {
        replace(p, &new)?;
    }
    Ok(parse(&new))
}

/// 做一件讀寫。寫不進去時再讀一次：畫面已經先改了，要改回檔案真正的內容。
fn work(p: &Path, change: Option<&Change>) -> Outcome {
    match update(p, change) {
        Ok(items) => Outcome { items: Some(items), error: None },
        Err(e) => Outcome { items: change.and_then(|_| update(p, None).ok()), error: Some(why(&e, change.is_some())) },
    }
}

fn why(e: &std::io::Error, writing: bool) -> &'static str {
    match e.kind() {
        // 常見原因：記事本存成了 UTF-16 之類的編碼
        ErrorKind::InvalidData => "備忘錄讀不懂，檔案要存成 UTF-8",
        _ if writing => "備忘錄存不了，檔案唯讀或正被使用",
        _ => "備忘錄讀不到，檔案可能正被使用",
    }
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
            jobs: Arc::default(),
            loaded: false,
        }
    }

    fn load(&mut self, cx: &mut dyn Context) {
        self.run(None, cx);
    }

    /// 在背景讀檔；有 `change` 時套用到檔案現在的內容再寫回。做完 `Wake`。
    fn run(&mut self, change: Option<Change>, cx: &mut dyn Context) {
        let waker = cx.waker();
        let (tx, rx) = channel();
        let jobs = self.jobs.clone();
        lock(&jobs.queue).push_back(change);
        let spawned = std::thread::Builder::new().stack_size(64 * 1024).spawn(move || {
            // 每個執行緒做最前面的那一件：連點時照點的順序寫檔
            let _busy = lock(&jobs.file);
            let Some(change) = lock(&jobs.queue).pop_front() else { return };
            let _ = tx.send(work(&path(), change.as_ref()));
            waker.wake();
        });
        if spawned.is_ok() {
            self.loading = Some(rx);
        } else {
            lock(&self.jobs.queue).pop_back();
        }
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
                    self.run(Some(Change::ClearDone), cx);
                    self.refresh_header();
                    cx.request_redraw();
                }
            }
            Some(Hit::Row(r)) => {
                let index = self.scroll + r;
                if let Some(item) = self.items.get_mut(index) {
                    item.done = !item.done;
                    let change = Change::SetDone { index, text: item.text.clone(), done: item.done };
                    self.run(Some(change), cx);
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
                if let Some(Outcome { items, error }) = self.loading.as_ref().and_then(|rx| rx.try_recv().ok()) {
                    self.loading = None;
                    if let Some(items) = items {
                        self.items = items;
                        self.loaded = true;
                    }
                    if let Some(text) = error {
                        cx.show_activity(text, Color::Danger, 3000);
                    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_never_overwrites_what_it_cannot_read() {
        let p = std::env::temp_dir().join(format!("ovelo-memo-test-{}.txt", std::process::id()));
        let tick = Change::SetDone { index: 0, text: "a".into(), done: true };
        assert_eq!(update(&p, Some(&tick)).unwrap(), []);
        assert!(!p.exists(), "沒有檔案就不建立");
        std::fs::write(&p, "- [ ] a\r\n- [ ] 剛加的\r\n").unwrap();
        assert_eq!(update(&p, Some(&tick)).unwrap().len(), 2);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "- [x] a\r\n- [ ] 剛加的\r\n");
        // 記事本存成 UTF-16：讀不懂，不可以寫
        let utf16 = [0xFF, 0xFE, b'a', 0];
        std::fs::write(&p, utf16).unwrap();
        assert!(update(&p, Some(&tick)).is_err());
        assert_eq!(std::fs::read(&p).unwrap(), utf16);
        std::fs::remove_file(&p).unwrap();
    }

    /// 寫不進去時要拿到檔案真正的內容，畫面才不會停在「已完成」。
    #[test]
    fn failed_write_reports_what_is_really_in_the_file() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let p = std::env::temp_dir().join(format!("ovelo-memo-fail-{}.txt", std::process::id()));
        std::fs::write(&p, "- [ ] a\n").unwrap();
        let tick = Change::SetDone { index: 0, text: "a".into(), done: true };
        // 別的程式開著、只讓人讀
        let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&p).unwrap();
        let r = work(&p, Some(&tick));
        assert_eq!(r.items.unwrap(), [Item { text: "a".into(), done: false }]);
        assert!(r.error.unwrap().contains("存不了"));
        drop(held);
        let r = work(&p, Some(&tick));
        assert!(r.items.unwrap()[0].done && r.error.is_none());
        std::fs::write(&p, [0xFF, 0xFE, b'a', 0]).unwrap();
        let r = work(&p, None);
        assert!(r.items.is_none() && r.error.unwrap().contains("UTF-8"));
        std::fs::remove_file(&p).unwrap();
    }
}
