//! 收合膠囊上的時間（`[capsule] clock`，預設關閉）：只有文字與「還要多久換分鐘」，計時器在 main.rs。
//! 開著時每分鐘喚醒一次；關閉、或全螢幕藏起來時完全不計時。

use std::fmt::Write as _;

use windows::Win32::Foundation::SYSTEMTIME;

/// 寫成「15:05」；12 小時制是「3:05」，不寫上午／下午：膠囊最窄、點點最多時也要放得下，看一眼也不會弄錯。
pub fn format(now: &SYSTEMTIME, hour12: bool, out: &mut String) {
    out.clear();
    let (h, m) = (now.wHour, now.wMinute);
    let _ = if hour12 {
        write!(out, "{}:{m:02}", if h % 12 == 0 { 12 } else { h % 12 })
    } else {
        write!(out, "{h:02}:{m:02}")
    };
}

/// 到下一個整分後一點點還有幾毫秒，確保醒來時分鐘數已經換了。
pub fn until_next_minute(now: &SYSTEMTIME) -> u32 {
    60_030 - (u32::from(now.wSecond) * 1000 + u32::from(now.wMilliseconds)).min(59_999)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(h: u16, m: u16, s: u16, ms: u16) -> SYSTEMTIME {
        SYSTEMTIME { wHour: h, wMinute: m, wSecond: s, wMilliseconds: ms, ..Default::default() }
    }

    #[test]
    fn formats_both_styles() {
        let mut s = String::new();
        for (h, m, h24, h12) in [(0, 5, "00:05", "12:05"), (12, 0, "12:00", "12:00"), (23, 59, "23:59", "11:59")] {
            format(&at(h, m, 0, 0), false, &mut s);
            assert_eq!(s, h24);
            format(&at(h, m, 0, 0), true, &mut s);
            assert_eq!(s, h12);
        }
    }

    #[test]
    fn wakes_once_just_after_the_minute_changes() {
        assert_eq!(until_next_minute(&at(8, 0, 0, 0)), 60_030);
        assert_eq!(until_next_minute(&at(8, 0, 59, 999)), 31);
        assert_eq!(until_next_minute(&at(8, 0, 30, 500)), 29_530);
    }
}
