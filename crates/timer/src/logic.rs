//! 不碰 Windows 的部分：版面、點擊判定、時間文字（可以直接測試）。

use std::fmt::Write as _;

use ovelo_api::Rect;

pub const W: f32 = 260.0;
pub const H: f32 = 120.0;
pub const PAD: f32 = 14.0;
/// 快速開始的分鐘數。
pub const PRESETS: [u32; 4] = [5, 15, 25, 45];
const CHIP_H: f32 = 28.0;
const CHIP_GAP: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    /// 第 i 個快速開始。
    Preset(usize),
    /// 暫停／繼續。
    Toggle,
    /// 停止並歸零。
    Reset,
}

/// 下排的按鈕。計時中（或暫停中）是「暫停／繼續」與「停止」，閒置時是快速開始的分鐘數。
pub fn buttons(active: bool) -> Vec<(Hit, Rect)> {
    let y = H - PAD - CHIP_H;
    if active {
        let w = (W - 2.0 * PAD - CHIP_GAP) / 2.0;
        vec![(Hit::Toggle, Rect::new(PAD, y, w, CHIP_H)), (Hit::Reset, Rect::new(PAD + w + CHIP_GAP, y, w, CHIP_H))]
    } else {
        let n = PRESETS.len() as f32;
        let w = (W - 2.0 * PAD - CHIP_GAP * (n - 1.0)) / n;
        (0..PRESETS.len()).map(|i| (Hit::Preset(i), Rect::new(PAD + i as f32 * (w + CHIP_GAP), y, w, CHIP_H))).collect()
    }
}

pub fn hit(x: f32, y: f32, active: bool) -> Option<Hit> {
    buttons(active).into_iter().find(|(_, r)| r.contains(x, y)).map(|(h, _)| h)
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
    let _ = write!(out, "⏱{:02}:{:02}", end_minute_of_day / 60 % 24, end_minute_of_day % 60);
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
        assert_eq!(s, "⏱23:59");
        assert!(s.len() <= ovelo_api::BADGE_MAX);
        write_badge(24 * 60 + 5, &mut s);
        assert_eq!(s, "⏱00:05", "過午夜");
    }

    #[test]
    fn buttons_hit() {
        let idle = buttons(false);
        assert_eq!(idle.len(), PRESETS.len());
        let r = idle[2].1;
        assert_eq!(hit(r.x + 2.0, r.y + 2.0, false), Some(Hit::Preset(2)));
        let run = buttons(true);
        assert_eq!(hit(run[1].1.x + 2.0, run[1].1.y + 2.0, true), Some(Hit::Reset));
        assert_eq!(hit(5.0, 5.0, true), None);
    }
}
