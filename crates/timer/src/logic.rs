//! 不碰 Windows 的部分：版面、點擊判定、時間文字（可以直接測試）。

use std::fmt::Write as _;

use ovelo_api::Rect;

pub const W: f32 = 260.0;
pub const H: f32 = 120.0;
pub const PAD: f32 = 14.0;
/// 快速開始的分鐘數。
pub const PRESETS: [u32; 3] = [5, 15, 25];
/// 自訂時長的範圍（分鐘）。
pub const CUSTOM_MIN: u32 = 1;
pub const CUSTOM_MAX: u32 = 600;
const CHIP_H: f32 = 28.0;
const CHIP_GAP: f32 = 8.0;
/// 大字兩側「−」「＋」的大小與位置。
const ADJ: f32 = 32.0;
const ADJ_Y: f32 = 13.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    /// 第 i 個快速開始。
    Preset(usize),
    /// 用自訂的分鐘數開始。
    Start,
    /// 少一分鐘（閒置時改自訂時長，計時中改剩餘時間）。
    Minus,
    /// 多一分鐘。
    Plus,
    /// 暫停／繼續。
    Toggle,
    /// 停止並歸零。
    Reset,
}

/// 最多幾個按鈕（閒置時：−、＋、三個預設、開始）。
pub const MAX_BUTTONS: usize = 6;

/// 所有按鈕：（按鈕們, 實際個數）。固定大小的陣列，繪製時不配置記憶體。
/// 兩側永遠是「−」「＋」；下排計時中（或暫停中）是「暫停／繼續」與「停止」，閒置時是快速開始與「開始」。
pub fn buttons(active: bool) -> ([(Hit, Rect); MAX_BUTTONS], usize) {
    let none = (Hit::Reset, Rect::new(0.0, 0.0, 0.0, 0.0));
    let mut out = [none; MAX_BUTTONS];
    out[0] = (Hit::Minus, Rect::new(PAD, ADJ_Y, ADJ, ADJ));
    out[1] = (Hit::Plus, Rect::new(W - PAD - ADJ, ADJ_Y, ADJ, ADJ));
    let y = H - PAD - CHIP_H;
    if active {
        let w = (W - 2.0 * PAD - CHIP_GAP) / 2.0;
        out[2] = (Hit::Toggle, Rect::new(PAD, y, w, CHIP_H));
        out[3] = (Hit::Reset, Rect::new(PAD + w + CHIP_GAP, y, w, CHIP_H));
        (out, 4)
    } else {
        let n = (PRESETS.len() + 1) as f32;
        let w = (W - 2.0 * PAD - CHIP_GAP * (n - 1.0)) / n;
        for i in 0..=PRESETS.len() {
            let hit = if i < PRESETS.len() { Hit::Preset(i) } else { Hit::Start };
            out[2 + i] = (hit, Rect::new(PAD + i as f32 * (w + CHIP_GAP), y, w, CHIP_H));
        }
        (out, 3 + PRESETS.len())
    }
}

pub fn hit(x: f32, y: f32, active: bool) -> Option<Hit> {
    let (b, n) = buttons(active);
    b[..n].iter().find(|(_, r)| r.contains(x, y)).map(|(h, _)| *h)
}

/// 剩餘時間加減一分鐘後的值；剩不到一分鐘時不能再減（回傳 None）。
pub fn adjust_left(left_ms: u64, plus: bool) -> Option<u64> {
    if plus {
        Some((left_ms + 60_000).min(u64::from(CUSTOM_MAX) * 60_000))
    } else {
        (left_ms > 60_000).then(|| left_ms - 60_000)
    }
}

/// 剩餘時間「24:59」；一小時以上「1:02:03」。秒數無條件進位（還剩 0.2 秒顯示 0:01）。
pub fn write_remaining(ms: u64, out: &mut String) {
    out.clear();
    let s = ms.div_ceil(1000);
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        let _ = write!(out, "{h}:{m:02}:{s:02}");
    } else {
        let _ = write!(out, "{m:02}:{s:02}");
    }
}

/// 收合膠囊右側的標記：結束的時刻「⏱15:30」（不用逐秒更新，收合時不必喚醒）。
pub fn write_badge(end_minute_of_day: u32, out: &mut String) {
    out.clear();
    let _ = write!(out, "⏱\u{FE0E}{:02}:{:02}", end_minute_of_day / 60 % 24, end_minute_of_day % 60);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remaining_text() {
        let mut s = String::new();
        write_remaining(25 * 60 * 1000, &mut s);
        assert_eq!(s, "25:00");
        write_remaining(200, &mut s);
        assert_eq!(s, "00:01");
        write_remaining(3_723_000, &mut s);
        assert_eq!(s, "1:02:03");
    }

    #[test]
    fn badge_fits_core_limit() {
        let mut s = String::new();
        write_badge(23 * 60 + 59, &mut s);
        assert_eq!(s, "⏱\u{FE0E}23:59");
        assert!(s.len() <= ovelo_api::BADGE_MAX);
        write_badge(24 * 60 + 5, &mut s);
        assert_eq!(s, "⏱\u{FE0E}00:05", "過午夜");
    }

    #[test]
    fn buttons_hit() {
        let (idle, n) = buttons(false);
        assert_eq!(n, PRESETS.len() + 3);
        let r = idle[4].1;
        assert_eq!(hit(r.x + 2.0, r.y + 2.0, false), Some(Hit::Preset(2)));
        let r = idle[n - 1].1;
        assert_eq!(hit(r.x + 2.0, r.y + 2.0, false), Some(Hit::Start));
        assert!(r.x + r.w <= W - PAD + 0.01);
        let (run, n) = buttons(true);
        assert_eq!(n, 4);
        assert_eq!(hit(run[3].1.x + 2.0, run[3].1.y + 2.0, true), Some(Hit::Reset));
        assert_eq!(hit(PAD + 2.0, ADJ_Y + 2.0, true), Some(Hit::Minus));
        assert_eq!(hit(W - PAD - 2.0, ADJ_Y + 2.0, false), Some(Hit::Plus));
        assert_eq!(hit(W / 2.0, 5.0, true), None);
    }

    #[test]
    fn adjust() {
        assert_eq!(adjust_left(90_000, false), Some(30_000));
        assert_eq!(adjust_left(60_000, false), None, "剩不到一分鐘不能再減");
        assert_eq!(adjust_left(30_000, true), Some(90_000));
        assert_eq!(adjust_left(u64::from(CUSTOM_MAX) * 60_000, true), Some(u64::from(CUSTOM_MAX) * 60_000));
    }
}
