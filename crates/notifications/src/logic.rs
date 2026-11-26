//! 純邏輯：時間顯示、文字整理、版面與點擊判斷。不碰 Windows API，方便測試。

use std::fmt::Write as _;

/// 當地時間（只取顯示需要的欄位）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stamp {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
}

/// 西元日期換成連續的天數，用來判斷「昨天」（跨月、跨年都對）。
fn day_number(y: u16, m: u16, d: u16) -> i64 {
    let (y, m, d) = (i64::from(y), i64::from(m), i64::from(d));
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe
}

/// 今天的通知顯示「14:05」，昨天顯示「昨天」，更早顯示「11/24」。
pub fn format_when(t: Stamp, now: Stamp, out: &mut String) {
    out.clear();
    let diff = day_number(now.year, now.month, now.day) - day_number(t.year, t.month, t.day);
    match diff {
        i64::MIN..=0 => {
            let _ = write!(out, "{:02}:{:02}", t.hour, t.minute);
        }
        1 => out.push_str("昨天"),
        _ => {
            let _ = write!(out, "{}/{}", t.month, t.day);
        }
    }
}

/// 通知文字可能有換行或多個空白；面板一行顯示，所以合併成單一空白、去掉頭尾，並限制長度。
pub fn one_line(s: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max_chars * 3));
    let mut n = 0;
    for word in s.split_whitespace() {
        if n >= max_chars {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
            n += 1;
        }
        for ch in word.chars() {
            if n >= max_chars {
                break;
            }
            out.push(ch);
            n += 1;
        }
    }
    out
}

// ── 版面（DIP） ─────────────────────────────────────────

pub const W: f32 = 380.0;
pub const PAD: f32 = 14.0;
pub const HEADER_H: f32 = 36.0;
pub const ROW_H: f32 = 48.0;
pub const ICON: f32 = 28.0;
pub const CLOSE_W: f32 = 32.0;
/// 「全部清除」按鈕寬度。
pub const CLEAR_ALL_W: f32 = 76.0;

pub fn height(rows: usize) -> f32 {
    HEADER_H + ROW_H * rows as f32 + 8.0
}

pub fn row_top(i: usize) -> f32 {
    HEADER_H + ROW_H * i as f32
}

/// 最多能捲到第幾則（讓最後一頁剛好填滿）。
pub fn max_scroll(len: usize, rows: usize) -> usize {
    len.saturating_sub(rows)
}

/// 捲軸滑塊的位置與長度（DIP）。全部放得下時不畫，回傳 None。
pub fn scrollbar(len: usize, rows: usize, scroll: usize) -> Option<(f32, f32)> {
    if len <= rows || rows == 0 {
        return None;
    }
    let track = ROW_H * rows as f32 - 8.0;
    let len_f = len as f32;
    let thumb = (track * rows as f32 / len_f).max(12.0);
    let top = HEADER_H + 4.0 + (track - thumb) * scroll as f32 / max_scroll(len, rows) as f32;
    Some((top, thumb))
}

/// 點擊落在哪裡。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    ClearAll,
    /// 第 i 列的「×」。
    Dismiss(usize),
    /// 第 i 列的其他地方：把那個 App 叫到前景。
    Open(usize),
}

/// `shown` 是目前畫出來的列數。
pub fn hit(x: f32, y: f32, shown: usize) -> Option<Hit> {
    if y < HEADER_H {
        return (shown > 0 && x >= W - PAD - CLEAR_ALL_W && y >= 4.0).then_some(Hit::ClearAll);
    }
    let i = ((y - HEADER_H) / ROW_H) as usize;
    if i >= shown {
        return None;
    }
    Some(if x >= W - PAD - CLOSE_W { Hit::Dismiss(i) } else { Hit::Open(i) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(month: u16, day: u16, hour: u16, minute: u16) -> Stamp {
        Stamp { year: 2026, month, day, hour, minute }
    }

    #[test]
    fn when_today_yesterday_and_older() {
        let now = at(11, 26, 10, 0);
        let mut s = String::new();
        format_when(at(11, 26, 9, 5), now, &mut s);
        assert_eq!(s, "09:05");
        format_when(at(11, 25, 23, 59), now, &mut s);
        assert_eq!(s, "昨天");
        format_when(at(11, 24, 8, 0), now, &mut s);
        assert_eq!(s, "11/24");
    }

    #[test]
    fn yesterday_across_month_and_year() {
        let mut s = String::new();
        format_when(at(2, 28, 12, 0), at(3, 1, 8, 0), &mut s);
        assert_eq!(s, "昨天");
        let dec31 = Stamp { year: 2025, month: 12, day: 31, hour: 1, minute: 0 };
        format_when(dec31, at(1, 1, 8, 0), &mut s);
        assert_eq!(s, "昨天");
    }

    #[test]
    fn one_line_collapses_whitespace_and_truncates() {
        assert_eq!(one_line("  會議\n\n10:00  開始 ", 100), "會議 10:00 開始");
        assert_eq!(one_line("一二三四五", 3), "一二三");
        assert_eq!(one_line("", 10), "");
    }

    #[test]
    fn scrolling_bounds_and_bar() {
        assert_eq!(max_scroll(3, 4), 0);
        assert_eq!(max_scroll(31, 4), 27);
        assert_eq!(scrollbar(3, 4, 0), None, "放得下就不畫");
        let (top0, thumb) = scrollbar(31, 4, 0).unwrap();
        let (top_end, _) = scrollbar(31, 4, 27).unwrap();
        assert_eq!(top0, HEADER_H + 4.0);
        assert!((top_end + thumb - (HEADER_H + 4.0 + ROW_H * 4.0 - 8.0)).abs() < 0.01, "捲到底時滑塊貼齊底部");
    }

    #[test]
    fn hits() {
        assert_eq!(hit(W - PAD - 10.0, 18.0, 2), Some(Hit::ClearAll));
        assert_eq!(hit(W - PAD - 10.0, 18.0, 0), None, "沒有通知時不能清除");
        assert_eq!(hit(50.0, row_top(1) + 10.0, 2), Some(Hit::Open(1)));
        assert_eq!(hit(W - PAD - 5.0, row_top(0) + 10.0, 2), Some(Hit::Dismiss(0)));
        assert_eq!(hit(50.0, row_top(2) + 10.0, 2), None);
    }
}
