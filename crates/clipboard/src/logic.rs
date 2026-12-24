//! 不碰 Windows 的部分：歷史清單的規則、敏感格式判斷、存檔格式、版面與點擊判定（可以直接測試）。
//!
//! 這裡的型別故意不實作 `Debug`：剪貼簿內容不可以不小心被印進 log 或錯誤訊息。

use ovelo_api::Rect;

/// 最多保留幾則（不含釘選的）。
pub const MAX_ITEMS: usize = 30;
/// 最多釘選幾則。釘選的不會被新內容擠掉，所以要另外設上限，記憶體才有界。
pub const MAX_PINNED: usize = 10;
/// 單則上限（UTF-8 位元組）。超過的整則不記錄：截斷後再貼上會少一段，比沒記錄更糟。
pub const MAX_BYTES: usize = 64 * 1024;
/// 面板與提示顯示的一行預覽最多幾個字。
const PREVIEW_CHARS: usize = 120;

pub struct Entry {
    pub text: String,
    /// 壓成一行的開頭，畫面直接用，`draw` 不必配置記憶體。
    pub preview: String,
    pub pinned: bool,
}

/// 剪貼簿歷史。釘選的排在最前面，其餘由新到舊。
#[derive(Default)]
pub struct History {
    items: Vec<Entry>,
}

impl History {
    pub fn items(&self) -> &[Entry] {
        &self.items
    }

    fn pinned(&self) -> usize {
        self.items.iter().take_while(|e| e.pinned).count()
    }

    pub fn has_unpinned(&self) -> bool {
        self.items.last().is_some_and(|e| !e.pinned)
    }

    /// 記錄一則文字。已經有的移到最前面（釘選的移到釘選區最前面）。空白或太長的不記錄，回傳 false。
    pub fn add(&mut self, text: String) -> bool {
        if text.len() > MAX_BYTES || text.trim().is_empty() {
            return false;
        }
        if let Some(i) = self.items.iter().position(|e| e.text == text) {
            self.touch(i);
            return true;
        }
        let at = self.pinned();
        self.items.insert(at, Entry { preview: preview(&text), text, pinned: false });
        self.trim();
        true
    }

    /// 移到自己那一區的最前面。
    pub fn touch(&mut self, i: usize) {
        let Some(e) = self.items.get(i) else { return };
        let top = if e.pinned { 0 } else { self.pinned() };
        self.items[top..=i].rotate_right(1);
    }

    /// 釘選／取消釘選。已經釘滿時不動，回傳 false。
    pub fn toggle_pin(&mut self, i: usize) -> bool {
        let Some(e) = self.items.get(i) else { return true };
        if !e.pinned && self.pinned() >= MAX_PINNED {
            return false;
        }
        let mut e = self.items.remove(i);
        e.pinned = !e.pinned;
        let at = if e.pinned { 0 } else { self.pinned() };
        self.items.insert(at, e);
        self.trim();
        true
    }

    pub fn remove(&mut self, i: usize) {
        if i < self.items.len() {
            self.items.remove(i);
        }
    }

    /// 全部清除，保留釘選的。
    pub fn clear_unpinned(&mut self) {
        self.items.retain(|e| e.pinned);
        self.items.shrink_to_fit();
    }

    /// 併入從磁碟讀回來的舊歷史：接在後面，重複的略過。
    pub fn merge_older(&mut self, older: Vec<(bool, String)>) {
        for (pinned, text) in older {
            if text.len() > MAX_BYTES || text.trim().is_empty() || self.items.iter().any(|e| e.text == text) {
                continue;
            }
            let pinned = pinned && self.pinned() < MAX_PINNED;
            let at = if pinned { self.pinned() } else { self.items.len() };
            self.items.insert(at, Entry { preview: preview(&text), text, pinned });
        }
        self.trim();
    }

    fn trim(&mut self) {
        self.items.truncate(self.pinned() + MAX_ITEMS);
    }

    /// 存檔內容（加密前）。
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(MAGIC.len() + self.items.iter().map(|e| e.text.len() + 5).sum::<usize>());
        out.extend_from_slice(MAGIC);
        for e in &self.items {
            out.push(u8::from(e.pinned));
            out.extend_from_slice(&(e.text.len() as u32).to_le_bytes());
            out.extend_from_slice(e.text.as_bytes());
        }
        out
    }
}

const MAGIC: &[u8] = b"OVCLIP1\n";

/// 解開 [`History::encode`] 的內容。格式不對時，讀得懂的部分照樣回傳。
pub fn decode(data: &[u8]) -> Vec<(bool, String)> {
    let mut out = Vec::new();
    let Some(mut rest) = data.strip_prefix(MAGIC) else { return out };
    while let Some((head, tail)) = rest.split_first_chunk::<5>() {
        let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
        if len > MAX_BYTES || tail.len() < len || out.len() >= MAX_ITEMS + MAX_PINNED {
            break;
        }
        let Ok(text) = std::str::from_utf8(&tail[..len]) else { break };
        out.push((head[0] != 0, text.to_owned()));
        rest = &tail[len..];
    }
    out
}

/// 換行、連續空白合併成一個空白，只取開頭。
fn preview(text: &str) -> String {
    let mut out = String::new();
    let mut n = 0;
    for word in text.split_whitespace() {
        if n > 0 {
            out.push(' ');
            n += 1;
        }
        for ch in word.chars() {
            if n >= PREVIEW_CHARS {
                out.push('…');
                return out;
            }
            out.push(ch);
            n += 1;
        }
    }
    out
}

/// 剪貼簿上跟「要不要記錄」有關的格式。
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Flags {
    /// 有 `ExcludeClipboardContentFromMonitorProcessing`（內容不重要，有這個格式就算）。
    pub exclude: bool,
    /// 有 `Clipboard Viewer Ignore`（KeePass 等舊的慣例）。
    pub viewer_ignore: bool,
    /// `CanIncludeInClipboardHistory`：None = 沒有這個格式；Some(None) = 有但讀不到值；Some(Some(v)) = 值。
    pub can_include: Option<Option<u32>>,
    /// Ovelo 自己寫回去的（帶著自己的標記格式）。
    pub own: bool,
}

/// 這份內容可不可以記錄。讀不到 `CanIncludeInClipboardHistory` 的值時當成不可以（寧可少記）。
pub fn may_record(f: Flags) -> bool {
    !f.exclude && !f.viewer_ignore && !f.own && matches!(f.can_include, None | Some(Some(1..)))
}

/// 剪貼簿的 UTF-16 內容 → 文字。到第一個 NUL 為止；`units` 超過上限時回傳 None。
pub fn from_utf16(units: &[u16]) -> Option<String> {
    let n = units.iter().take(MAX_BYTES + 1).position(|&c| c == 0).unwrap_or(units.len());
    if n > MAX_BYTES {
        return None;
    }
    let s = String::from_utf16_lossy(&units[..n]);
    (s.len() <= MAX_BYTES).then_some(s)
}

// ── 版面（DIP） ─────────────────────────────────────────

pub const W: f32 = 320.0;
pub const PAD: f32 = 14.0;
pub const HEADER_H: f32 = 36.0;
pub const ROW_H: f32 = 30.0;
pub const BTN: f32 = 26.0;

pub fn height(rows: usize) -> f32 {
    HEADER_H + ROW_H * rows as f32 + 10.0
}

/// 右上角的「全部清除」。
pub fn clear_button() -> Rect {
    Rect::new(W - PAD - BTN + 4.0, (HEADER_H - BTN) / 2.0 + 2.0, BTN, BTN)
}

/// 第 r 列的（文字, 釘選, 刪除）。
pub fn row(r: usize) -> (Rect, Rect, Rect) {
    let y = HEADER_H + r as f32 * ROW_H;
    let del = Rect::new(W - PAD - BTN + 4.0, y, BTN, ROW_H);
    let pin = Rect::new(del.x - BTN, y, BTN, ROW_H);
    (Rect::new(PAD, y, pin.x - PAD - 6.0, ROW_H), pin, del)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Clear,
    /// 畫面上第 r 列（不含捲動）。
    Copy(usize),
    Pin(usize),
    Delete(usize),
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
    let (_, pin, del) = row(r);
    Some(if del.contains(x, y) {
        Hit::Delete(r)
    } else if pin.contains(x, y) {
        Hit::Pin(r)
    } else {
        Hit::Copy(r)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(h: &History) -> Vec<&str> {
        h.items().iter().map(|e| e.text.as_str()).collect()
    }

    fn filled(list: &[&str]) -> History {
        let mut h = History::default();
        for t in list {
            assert!(h.add((*t).to_owned()));
        }
        h
    }

    #[test]
    fn duplicates_move_to_front() {
        let mut h = filled(&["a", "b", "c"]);
        assert_eq!(texts(&h), ["c", "b", "a"]);
        h.add("a".into());
        assert_eq!(texts(&h), ["a", "c", "b"]);
        // 大小寫、空白不同就是不同內容
        h.add("A".into());
        assert_eq!(texts(&h), ["A", "a", "c", "b"]);
    }

    #[test]
    fn keeps_latest_thirty() {
        let mut h = History::default();
        for i in 0..MAX_ITEMS + 5 {
            h.add(format!("第 {i} 則"));
        }
        assert_eq!(h.items().len(), MAX_ITEMS);
        assert_eq!(h.items()[0].text, "第 34 則");
        assert_eq!(h.items()[MAX_ITEMS - 1].text, "第 5 則");
    }

    #[test]
    fn oversized_and_blank_are_not_recorded() {
        let mut h = History::default();
        assert!(h.add("x".repeat(MAX_BYTES)));
        assert!(!h.add("x".repeat(MAX_BYTES + 1)));
        assert!(!h.add(" \r\n\t".into()));
        assert_eq!(h.items().len(), 1);
    }

    #[test]
    fn pinned_stay_on_top_and_survive_limit_and_clear() {
        let mut h = filled(&["a", "b", "c"]);
        assert!(h.toggle_pin(2));
        assert_eq!(texts(&h), ["a", "c", "b"]);
        for i in 0..MAX_ITEMS + 5 {
            h.add(format!("{i}"));
        }
        assert_eq!(h.items().len(), MAX_ITEMS + 1, "釘選的不佔 30 則的名額");
        assert!(h.items()[0].pinned && h.items()[0].text == "a");
        // 再複製一次釘選的：不會多一則，也不會取消釘選
        h.add("a".into());
        assert_eq!(h.items().iter().filter(|e| e.text == "a").count(), 1);
        assert!(h.items()[0].pinned);
        h.clear_unpinned();
        assert_eq!(texts(&h), ["a"]);
        assert!(!h.has_unpinned());
        // 取消釘選後變成最新的一般項目
        h.add("b".into());
        h.toggle_pin(0);
        assert_eq!(texts(&h), ["a", "b"]);
        assert!(h.items().iter().all(|e| !e.pinned));
    }

    #[test]
    fn pins_are_capped() {
        let mut h = History::default();
        for i in 0..=MAX_PINNED {
            h.add(format!("{i}"));
        }
        for i in 0..MAX_PINNED {
            assert!(h.toggle_pin(i), "第 {i} 則");
        }
        let last = h.items().len() - 1;
        assert!(!h.toggle_pin(last), "釘滿了");
        assert!(!h.items()[last].pinned);
        h.remove(0);
        assert!(h.toggle_pin(h.items().len() - 1));
    }

    #[test]
    fn sensitive_formats_are_skipped() {
        let ok = Flags::default();
        assert!(may_record(ok));
        assert!(!may_record(Flags { exclude: true, ..ok }));
        assert!(!may_record(Flags { viewer_ignore: true, ..ok }));
        assert!(!may_record(Flags { own: true, ..ok }));
        assert!(!may_record(Flags { can_include: Some(Some(0)), ..ok }));
        assert!(!may_record(Flags { can_include: Some(None), ..ok }), "讀不到值就當成不可以");
        assert!(may_record(Flags { can_include: Some(Some(1)), ..ok }));
        // 說可以記錄，但同時有排除標記：以排除為準
        assert!(!may_record(Flags { can_include: Some(Some(1)), exclude: true, ..ok }));
    }

    #[test]
    fn utf16_stops_at_nul_and_respects_limit() {
        let u = |s: &str| s.encode_utf16().collect::<Vec<_>>();
        assert!(from_utf16(&u("中文\0垃圾")).as_deref() == Some("中文"));
        assert!(from_utf16(&u("沒有結尾")).as_deref() == Some("沒有結尾"));
        assert!(from_utf16(&vec![b'a' as u16; MAX_BYTES]).is_some());
        assert!(from_utf16(&vec![b'a' as u16; MAX_BYTES + 1]).is_none());
        // 中文一個字 3 位元組：字數沒超過，位元組超過也不記錄
        assert!(from_utf16(&vec!['中' as u16; MAX_BYTES / 2]).is_none());
    }

    #[test]
    fn encode_round_trips_and_tolerates_garbage() {
        let mut h = filled(&["一\r\n二", "b"]);
        h.toggle_pin(1);
        let data = h.encode();
        let mut back = History::default();
        back.merge_older(decode(&data));
        assert_eq!(texts(&back), texts(&h));
        assert!(back.items()[0].pinned && !back.items()[1].pinned);
        assert_eq!(decode(&data[..data.len() - 1]).len(), 1, "尾巴壞掉時保留讀得懂的");
        assert!(decode(b"not a history").is_empty());
        assert!(decode(&[MAGIC, &[0, 255, 255, 255, 255, 1]].concat()).is_empty());
    }

    #[test]
    fn merge_keeps_new_items_first() {
        let mut h = filled(&["new", "both"]);
        h.merge_older(vec![(true, "pin".into()), (false, "both".into()), (false, "old".into())]);
        assert_eq!(texts(&h), ["pin", "both", "new", "old"]);
    }

    #[test]
    fn preview_is_one_short_line() {
        assert_eq!(preview("  a\r\n\tb  c "), "a b c");
        let long = preview(&"字".repeat(500));
        assert_eq!(long.chars().count(), PREVIEW_CHARS + 1);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn hits() {
        let (text, pin, del) = row(1);
        assert_eq!(hit(text.x + 2.0, text.y + 2.0, 2), Some(Hit::Copy(1)));
        assert_eq!(hit(pin.x + 2.0, pin.y + 2.0, 2), Some(Hit::Pin(1)));
        assert_eq!(hit(del.x + 2.0, del.y + 2.0, 2), Some(Hit::Delete(1)));
        assert_eq!(hit(text.x + 2.0, text.y + 2.0, 1), None);
        let c = clear_button();
        assert_eq!(hit(c.x + 2.0, c.y + 2.0, 0), Some(Hit::Clear));
    }
}
