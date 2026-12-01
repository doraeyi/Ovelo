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

/// 讀 memo.txt。空行略過；`- [ ]`、`- [x]`、`* [X]` 都認得，沒有前綴的整行就是一項未完成。
pub fn parse(src: &str) -> Vec<Item> {
    src.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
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
        })
        .collect()
}

/// 寫回 memo.txt 的內容（Windows 換行）。
pub fn render(items: &[Item]) -> String {
    let mut out = String::new();
    for i in items {
        out.push_str(if i.done { "- [x] " } else { "- [ ] " });
        out.push_str(&i.text);
        out.push_str("\r\n");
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

    #[test]
    fn render_round_trips() {
        let items = parse("- [ ] a\n- [x] b\n");
        assert_eq!(render(&items), "- [ ] a\r\n- [x] b\r\n");
        assert_eq!(parse(&render(&items)), items);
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
