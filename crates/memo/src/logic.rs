//! 不碰 Windows 的部分：檔案格式與點擊判定（可以直接測試）。

use ovelo_api::Rect;

pub const PAD: f32 = 14.0;
pub const HEADER_H: f32 = 36.0;
pub const ROW_H: f32 = 28.0;
/// 打勾圓圈的寬度。
pub const CHECK_W: f32 = 22.0;
const BTN: f32 = 26.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub text: String,
    pub done: bool,
}

const BOM: &str = "\u{feff}";

/// 讀 memo.txt。空行略過；`- [ ]`、`- [x]`、`* [X]` 都認得，沒有前綴的整行就是一項未完成。
pub fn parse(src: &str) -> Vec<Item> {
    src.trim_start_matches(BOM).lines().filter_map(parse_line).collect()
}

fn parse_line(line: &str) -> Option<Item> {
    let line = line.trim();
    let rest = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")).unwrap_or(line);
    let (done, text) = if let Some(t) = rest.strip_prefix("[ ]") {
        (false, t)
    } else if let Some(t) = rest.strip_prefix("[x]").or_else(|| rest.strip_prefix("[X]")) {
        (true, t)
    } else {
        (false, rest)
    };
    let text = text.trim();
    (!text.is_empty()).then(|| Item { text: text.to_owned(), done })
}

/// 使用者在面板上做的修改。
#[derive(Debug)]
pub enum Change {
    /// 第 `index` 項（畫面上的順序）標成完成或未完成。
    SetDone { index: usize, text: String, done: bool },
    ClearDone,
}

/// 把修改套用到檔案「現在的」內容，只動相關的行，其他行（含空行、縮排）原封不動：
/// 畫面上的清單可能是舊的，使用者或許剛用記事本加了幾項。找不到那一項時不改。
pub fn apply(src: &str, change: &Change) -> String {
    let body = src.trim_start_matches(BOM);
    let mut out = String::with_capacity(src.len() + 8);
    out.push_str(&src[..src.len() - body.len()]);
    let target = match change {
        Change::ClearDone => None,
        // 同樣文字的有好幾項時，挑位置最接近的
        Change::SetDone { index, text, done } => {
            let found = parse(body).into_iter().enumerate().filter(|(_, i)| i.text == *text && i.done != *done);
            found.map(|(n, _)| n).min_by_key(|n| n.abs_diff(*index))
        }
    };
    let mut n = 0;
    for line in body.split_inclusive('\n') {
        let Some(item) = parse_line(line) else {
            out.push_str(line);
            continue;
        };
        let hit = target == Some(n);
        n += 1;
        match change {
            Change::ClearDone if item.done => {}
            Change::SetDone { done, .. } if hit => {
                let start = line.trim_start();
                out.push_str(&line[..line.len() - start.len()]);
                out.push_str(if start.starts_with("* ") { "* " } else { "- " });
                out.push_str(if *done { "[x] " } else { "[ ] " });
                out.push_str(&item.text);
                out.push_str(&line[line.trim_end().len()..]);
            }
            _ => out.push_str(line),
        }
    }
    out
}

/// `ovelo-cli memo` 新增一項時附加到檔案最後的一行（含換行）。`existing` 沒以換行結尾時先補一個。
pub fn append_line(existing: &str, text: &str) -> String {
    let mut out = String::new();
    if !existing.is_empty() && !existing.ends_with('\n') {
        out.push_str("\r\n");
    }
    out.push_str("- [ ] ");
    out.push_str(text.trim());
    out.push_str("\r\n");
    out
}

/// 右上角的「編輯」與「清除已完成」按鈕。
pub fn buttons(w: f32) -> (Rect, Rect) {
    let y = (HEADER_H - BTN) / 2.0 + 2.0;
    (Rect::new(w - PAD - BTN + 4.0, y, BTN, BTN), Rect::new(w - PAD - 2.0 * BTN, y, BTN, BTN))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Edit,
    ClearDone,
    /// 畫面上第 r 列（不含捲動）。
    Row(usize),
}

/// `shown`：目前畫出來的列數。
pub fn hit(x: f32, y: f32, w: f32, shown: usize) -> Option<Hit> {
    if y < HEADER_H {
        let (edit, clear) = buttons(w);
        return if edit.contains(x, y) {
            Some(Hit::Edit)
        } else if clear.contains(x, y) {
            Some(Hit::ClearDone)
        } else {
            None
        };
    }
    let r = ((y - HEADER_H) / ROW_H) as usize;
    (r < shown).then_some(Hit::Row(r))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_markdown_tasks_and_plain_lines() {
        let items = parse("- [ ] 買牛奶\r\n\r\n- [x] 回信\n* [X] 繳費\n直接寫的一行\n- [ ]   \n");
        let got: Vec<(&str, bool)> = items.iter().map(|i| (i.text.as_str(), i.done)).collect();
        assert_eq!(got, [("買牛奶", false), ("回信", true), ("繳費", true), ("直接寫的一行", false)]);
    }

    fn set(src: &str, index: usize, text: &str, done: bool) -> String {
        apply(src, &Change::SetDone { index, text: text.into(), done })
    }

    #[test]
    fn ticking_keeps_everything_else_in_the_file() {
        // 畫面上只有「回信」在第 0 項；檔案裡使用者剛在前面加了標題、空行和新的一項
        let file = "今天\r\n\r\n- [ ] 剛加的\r\n  - [ ] 回信\r\n* [x] 繳費\r\n";
        assert_eq!(set(file, 0, "回信", true), "今天\r\n\r\n- [ ] 剛加的\r\n  - [x] 回信\r\n* [x] 繳費\r\n");
        assert_eq!(set(file, 1, "繳費", false), "今天\r\n\r\n- [ ] 剛加的\r\n  - [ ] 回信\r\n* [ ] 繳費\r\n");
        assert_eq!(set(file, 0, "已經刪掉的", true), file, "找不到就不改");
        assert_eq!(set(file, 0, "繳費", true), file, "已經是那個狀態");
        assert_eq!(apply(file, &Change::ClearDone), "今天\r\n\r\n- [ ] 剛加的\r\n  - [ ] 回信\r\n");
    }

    #[test]
    fn ticking_handles_plain_lines_duplicates_and_missing_newline() {
        assert_eq!(set("買牛奶", 0, "買牛奶", true), "- [x] 買牛奶");
        assert_eq!(set("- [ ] a\n- [ ] b\n- [ ] a\n", 2, "a", true), "- [ ] a\n- [ ] b\n- [x] a\n");
    }

    #[test]
    fn a_byte_order_mark_is_not_part_of_the_first_item() {
        let file = "\u{feff}- [ ] a\n";
        assert_eq!(parse(file), [Item { text: "a".into(), done: false }]);
        assert_eq!(set(file, 0, "a", true), "\u{feff}- [x] a\n");
    }

    #[test]
    fn append_adds_newline_only_when_needed() {
        assert_eq!(append_line("", " 新的 "), "- [ ] 新的\r\n");
        assert_eq!(append_line("- [ ] a", "b"), "\r\n- [ ] b\r\n");
        assert_eq!(append_line("- [ ] a\r\n", "b"), "- [ ] b\r\n");
    }

    #[test]
    fn hits_buttons_and_rows() {
        let (edit, clear) = buttons(280.0);
        assert_eq!(hit(edit.x + 2.0, edit.y + 2.0, 280.0, 3), Some(Hit::Edit));
        assert_eq!(hit(clear.x + 2.0, clear.y + 2.0, 280.0, 3), Some(Hit::ClearDone));
        assert_eq!(hit(50.0, HEADER_H + ROW_H * 1.5, 280.0, 3), Some(Hit::Row(1)));
        assert_eq!(hit(50.0, HEADER_H + ROW_H * 3.5, 280.0, 3), None);
    }
}
