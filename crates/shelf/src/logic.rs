//! 不碰 Windows 的部分：清單規則、圖示、版面與點擊判定（可以直接測試）。

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use ovelo_api::Rect;

/// 最多暫存幾個。
pub const MAX_ITEMS: usize = 50;

/// 原檔的狀態。背景檢查，檢查完之前照樣可以開啟、拖出。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Checking,
    File,
    Folder,
    /// 原檔不在了（被搬走、改名或刪除）。
    Missing,
    /// 連不到或沒有權限，不能確定還在不在（例如網路磁碟離線）。
    Unreachable,
}

/// 檢查失敗的錯誤屬於哪一種。只有「找不到檔案／路徑」才能說原檔不存在；
/// Rust 把網路連不到也歸成 NotFound，要看 Windows 的錯誤碼分開。
pub fn classify(e: &std::io::Error) -> Status {
    const FILE_NOT_FOUND: i32 = 2;
    const PATH_NOT_FOUND: i32 = 3;
    match e.raw_os_error() {
        Some(FILE_NOT_FOUND | PATH_NOT_FOUND) => Status::Missing,
        None if e.kind() == ErrorKind::NotFound => Status::Missing,
        _ => Status::Unreachable,
    }
}

#[derive(Debug)]
pub struct Item {
    pub id: u32,
    pub path: PathBuf,
    pub name: String,
    /// 所在資料夾（畫面用，太長時只留最後幾層，見 [`short_dir`]）。
    pub dir: String,
    /// 完整路徑（提示用）。
    pub full: String,
    pub status: Status,
}

/// 資料夾那一行大約放得下的寬度（英數字算 1，中文算 2）。
const DIR_UNITS: usize = 32;

fn units(s: &str) -> usize {
    s.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
}

/// 太長的路徑只留最後幾層。開頭通常都是 `C:\Users\…`，看不出檔案在哪；完整路徑在提示裡。
fn short_dir(dir: &str) -> String {
    if units(dir) <= DIR_UNITS {
        return dir.to_owned();
    }
    // 至少留最後一層；「…\」佔 3
    let mut start = dir.trim_end_matches('\\').rfind('\\').map_or(0, |i| i + 1);
    if start == 0 {
        return dir.to_owned();
    }
    while let Some(i) = dir[..start - 1].rfind('\\') {
        if units(&dir[i + 1..]) + 3 > DIR_UNITS {
            break;
        }
        start = i + 1;
    }
    format!("…\\{}", &dir[start..])
}

/// 置物架的清單，新的在前面。只有路徑：這裡的任何操作都不會動到檔案。
#[derive(Debug, Default)]
pub struct List {
    items: Vec<Item>,
    next: u32,
}

/// 一次放下的結果。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Added {
    /// 放上去幾個（含本來就在、移到最前面的）。
    pub kept: usize,
    /// 滿了放不下的。
    pub dropped: usize,
}

impl List {
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// 放上一批檔案，排在最前面、保持原本的順序。已經有的移到前面，不會重複。
    pub fn add(&mut self, paths: Vec<PathBuf>) -> Added {
        let mut out = Added::default();
        for path in paths {
            let full = path.display().to_string();
            // Windows 的路徑不分大小寫
            let key = full.to_lowercase();
            let old = self.items.iter().position(|i| i.full.to_lowercase() == key);
            let item = match old {
                Some(i) => {
                    // 這一批裡已經放過的（排在前 kept 個）不用再動
                    if i < out.kept {
                        continue;
                    }
                    self.items.remove(i)
                }
                None if self.items.len() >= MAX_ITEMS => {
                    out.dropped += 1;
                    continue;
                }
                None => {
                    self.next = self.next.wrapping_add(1);
                    // 磁碟根目錄沒有檔名，用整個路徑
                    let name = path.file_name().map_or_else(|| full.clone(), |n| n.to_string_lossy().into_owned());
                    let dir = path.parent().map(|d| short_dir(&d.display().to_string())).unwrap_or_default();
                    Item { id: self.next, name, dir, full, path, status: Status::Checking }
                }
            };
            self.items.insert(out.kept, item);
            out.kept += 1;
        }
        out
    }

    pub fn remove(&mut self, i: usize) {
        if i < self.items.len() {
            self.items.remove(i);
        }
    }

    pub fn clear(&mut self) {
        self.items = Vec::new();
    }

    /// 背景檢查的結果。項目可能已經移除了。回傳是否有改變。
    pub fn set_status(&mut self, id: u32, status: Status) -> bool {
        match self.items.iter_mut().find(|i| i.id == id) {
            Some(i) if i.status != status => {
                i.status = status;
                true
            }
            _ => false,
        }
    }
}

/// Segoe Fluent Icons 圖示：資料夾，或依副檔名分類。
pub fn icon(item: &Item) -> &'static str {
    match item.status {
        Status::Folder => return "\u{E8B7}",
        Status::Missing | Status::Unreachable => return "\u{E7BA}",
        Status::Checking | Status::File => {}
    }
    let is = |list: &[&str]| {
        Path::new(&item.name).extension().and_then(|e| e.to_str()).is_some_and(|e| list.iter().any(|x| e.eq_ignore_ascii_case(x)))
    };
    if is(&["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "heic", "ico"]) {
        "\u{EB9F}"
    } else if is(&["mp4", "mkv", "mov", "avi", "webm", "wmv"]) {
        "\u{E714}"
    } else if is(&["mp3", "wav", "flac", "m4a", "ogg", "aac"]) {
        "\u{E8D6}"
    } else {
        "\u{E8A5}"
    }
}

// ── 版面（DIP） ─────────────────────────────────────────

pub const W: f32 = 320.0;
pub const PAD: f32 = 14.0;
pub const HEADER_H: f32 = 36.0;
pub const ROW_H: f32 = 42.0;
pub const ICON_W: f32 = 26.0;
pub const BTN: f32 = 26.0;

pub fn height(rows: usize) -> f32 {
    HEADER_H + ROW_H * rows as f32 + 8.0
}

pub fn clear_button() -> Rect {
    Rect::new(W - PAD - BTN + 4.0, (HEADER_H - BTN) / 2.0 + 2.0, BTN, BTN)
}

/// 第 r 列的（在檔案總管顯示, 移除）按鈕。
pub fn buttons(r: usize) -> (Rect, Rect) {
    let y = HEADER_H + r as f32 * ROW_H;
    let remove = Rect::new(W - PAD - BTN + 4.0, y, BTN, ROW_H);
    (Rect::new(remove.x - BTN, y, BTN, ROW_H), remove)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Clear,
    /// 畫面上第 r 列（不含捲動）。
    Open(usize),
    Reveal(usize),
    Remove(usize),
}

/// `shown`：目前畫出來的列數。
pub fn hit(x: f32, y: f32, shown: usize) -> Option<Hit> {
    if y < HEADER_H {
        return clear_button().contains(x, y).then_some(Hit::Clear);
    }
    let r = ((y - HEADER_H) / ROW_H) as usize;
    if r >= shown {
        return None;
    }
    let (reveal, remove) = buttons(r);
    Some(if remove.contains(x, y) {
        Hit::Remove(r)
    } else if reveal.contains(x, y) {
        Hit::Reveal(r)
    } else {
        Hit::Open(r)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_folders_keep_the_last_levels() {
        assert_eq!(short_dir(r"D:\工作\報告"), r"D:\工作\報告");
        assert_eq!(short_dir(r"C:\Users\someone\Documents\2026\客戶資料"), r"…\Documents\2026\客戶資料");
        assert_eq!(short_dir(r"\\server\share\department\projects\q4"), r"…\share\department\projects\q4");
        // 只有一層就很長：不會變成空的，畫面自己截尾
        let long = "很長的資料夾名稱".repeat(4);
        assert_eq!(short_dir(&format!(r"C:\{long}")), format!(r"…\{long}"));
        assert_eq!(short_dir(&long), long);
        assert_eq!(short_dir(""), "");
    }

    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }

    fn names(l: &List) -> Vec<&str> {
        l.items().iter().map(|i| i.name.as_str()).collect()
    }

    #[test]
    fn new_batch_goes_first_in_order() {
        let mut l = List::default();
        l.add(paths(&[r"C:\x\a.txt", r"C:\x\b.txt"]));
        l.add(paths(&[r"D:\c.txt", r"D:\d.txt"]));
        assert_eq!(names(&l), ["c.txt", "d.txt", "a.txt", "b.txt"]);
        assert_eq!(l.items()[2].dir, r"C:\x");
    }

    #[test]
    fn duplicates_move_to_front_ignoring_case() {
        let mut l = List::default();
        l.add(paths(&[r"C:\a.txt", r"C:\b.txt"]));
        let id = l.items()[1].id;
        assert_eq!(l.add(paths(&[r"c:\B.TXT", r"C:\b.txt"])), Added { kept: 1, dropped: 0 });
        assert_eq!(names(&l), ["b.txt", "a.txt"]);
        assert_eq!(l.items()[0].id, id, "同一個項目，狀態保留");
        // 不同資料夾的同名檔案是兩個項目
        l.add(paths(&[r"D:\a.txt"]));
        assert_eq!(l.items().len(), 3);
    }

    #[test]
    fn full_shelf_keeps_existing_items() {
        let mut l = List::default();
        let many: Vec<PathBuf> = (0..MAX_ITEMS + 3).map(|i| PathBuf::from(format!(r"C:\{i}.txt"))).collect();
        assert_eq!(l.add(many), Added { kept: MAX_ITEMS, dropped: 3 });
        assert_eq!(l.add(paths(&[r"C:\new.txt", r"C:\7.txt"])), Added { kept: 1, dropped: 1 });
        assert_eq!(l.items()[0].name, "7.txt");
        assert_eq!(l.items().len(), MAX_ITEMS);
    }

    #[test]
    fn removing_never_touches_the_file() {
        let file = std::env::temp_dir().join(format!("ovelo-shelf-test-{}.txt", std::process::id()));
        std::fs::write(&file, "x").unwrap();
        let mut l = List::default();
        l.add(vec![file.clone()]);
        l.remove(0);
        l.add(vec![file.clone()]);
        l.clear();
        assert!(l.items().is_empty());
        assert!(file.exists());
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn status_only_for_items_still_there() {
        let mut l = List::default();
        l.add(paths(&[r"C:\a.txt"]));
        let id = l.items()[0].id;
        assert!(l.set_status(id, Status::Missing));
        assert!(!l.set_status(id, Status::Missing), "沒變就不用重畫");
        l.clear();
        assert!(!l.set_status(id, Status::File));
    }

    #[test]
    fn only_not_found_means_missing() {
        let e = std::io::Error::from_raw_os_error;
        assert_eq!(classify(&e(2)), Status::Missing);
        assert_eq!(classify(&e(3)), Status::Missing);
        assert_eq!(classify(&e(5)), Status::Unreachable, "沒有權限");
        assert_eq!(classify(&e(53)), Status::Unreachable, "找不到網路路徑");
    }

    #[test]
    fn drive_root_has_a_name() {
        let mut l = List::default();
        l.add(paths(&[r"D:\"]));
        assert_eq!(names(&l), [r"D:\"]);
    }

    #[test]
    fn hits() {
        let (reveal, remove) = buttons(1);
        assert_eq!(hit(reveal.x + 2.0, reveal.y + 2.0, 2), Some(Hit::Reveal(1)));
        assert_eq!(hit(remove.x + 2.0, remove.y + 2.0, 2), Some(Hit::Remove(1)));
        assert_eq!(hit(40.0, HEADER_H + 2.0, 2), Some(Hit::Open(0)));
        assert_eq!(hit(40.0, HEADER_H + ROW_H * 2.0 + 2.0, 2), None);
        let c = clear_button();
        assert_eq!(hit(c.x + 2.0, c.y + 2.0, 0), Some(Hit::Clear));
    }
}
