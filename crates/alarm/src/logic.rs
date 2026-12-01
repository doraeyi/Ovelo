//! 不碰 Windows 的部分：時間解析、下一個鬧鐘、版面與文字（可以直接測試）。

use std::fmt::Write as _;

use ovelo_api::Rect;

pub const W: f32 = 260.0;
pub const H: f32 = 120.0;
pub const PAD: f32 = 14.0;
/// 設定檔最多幾個鬧鐘（設定視窗也用這個上限）。
pub const MAX_ALARMS: usize = 4;
const CHIP_H: f32 = 28.0;
const CHIP_GAP: f32 = 8.0;

/// 「07:30」→ 450（一天中的第幾分鐘）。小時 0–23、分鐘 0–59，小時可以是一位數。
pub fn parse_time(s: &str) -> Option<u16> {
    let (h, m) = s.trim().split_once(':')?;
    if h.is_empty() || h.len() > 2 || m.len() != 2 || !h.bytes().chain(m.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (h, m): (u16, u16) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

/// 設定檔的 `times`：全部合法才回傳（排序、去掉重複），否則回傳給使用者看的錯誤。
pub fn parse_times(items: &[&str]) -> Result<Vec<u16>, String> {
    if items.len() > MAX_ALARMS {
        return Err(format!("[module.alarm] times 最多 {MAX_ALARMS} 個"));
    }
    let mut out = Vec::with_capacity(items.len());
    for s in items {
        out.push(parse_time(s).ok_or_else(|| format!("[module.alarm] times 的「{s}」不是時間（要像 \"07:30\"）"))?);
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// 下一個要響的鬧鐘：（第幾分鐘, 是不是明天）。`now_sec` 是今天過了幾秒。
/// 剛好在響的那一秒內（例如 07:30:00.3）算已經過了，才不會同一個鬧鐘響兩次。
pub fn next_alarm(sorted: &[u16], now_sec: u32) -> Option<(u16, bool)> {
    let first = *sorted.first()?;
    Some(sorted.iter().find(|&&t| u32::from(t) * 60 > now_sec).map_or((first, true), |&t| (t, false)))
}

/// 「07:30」。
pub fn write_hhmm(minute: u16, out: &mut String) {
    let _ = write!(out, "{:02}:{:02}", minute / 60, minute % 60);
}

/// 下排每個鬧鐘一個小方塊（最多 [`MAX_ALARMS`] 個，平均分配寬度）。
pub fn chip(i: usize, n: usize) -> Rect {
    let n = n.max(1) as f32;
    let w = ((W - 2.0 * PAD - CHIP_GAP * (n - 1.0)) / n).min(56.0);
    let total = w * n + CHIP_GAP * (n - 1.0);
    Rect::new((W - total) / 2.0 + i as f32 * (w + CHIP_GAP), H - PAD - CHIP_H, w, CHIP_H)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse() {
        assert_eq!(parse_time("07:30"), Some(450));
        assert_eq!(parse_time("7:05"), Some(425));
        assert_eq!(parse_time("23:59"), Some(1439));
        for bad in ["24:00", "07:60", "0730", "7:5", "", ":30", "-1:00", "07:3a"] {
            assert_eq!(parse_time(bad), None, "{bad}");
        }
        assert_eq!(parse_times(&["13:00", "07:30", "07:30"]).unwrap(), vec![450, 780]);
        assert!(parse_times(&["7:30", "abc"]).unwrap_err().contains("abc"));
        assert!(parse_times(&["1:00", "2:00", "3:00", "4:00", "5:00"]).is_err());
    }

    #[test]
    fn next() {
        let t = [450, 780]; // 07:30、13:00
        assert_eq!(next_alarm(&t, 0), Some((450, false)));
        assert_eq!(next_alarm(&t, 450 * 60 - 1), Some((450, false)));
        assert_eq!(next_alarm(&t, 450 * 60), Some((780, false)), "響的那一秒不再排同一個");
        assert_eq!(next_alarm(&t, 780 * 60 + 5), Some((450, true)), "今天都過了就是明天第一個");
        assert_eq!(next_alarm(&[], 0), None);
    }

    #[test]
    fn chips_fit() {
        for n in 1..=MAX_ALARMS {
            let last = chip(n - 1, n);
            assert!(chip(0, n).x >= PAD && last.x + last.w <= W - PAD + 0.01);
        }
        let mut s = String::new();
        write_hhmm(425, &mut s);
        assert_eq!(s, "07:05");
    }
}
