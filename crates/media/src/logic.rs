//! 純邏輯：進度推算、時間格式、裁切範圍。不碰 Windows API，全部可以單元測試。

use std::fmt::Write as _;

/// WinRT 的時間單位是 100 奈秒。
const TICKS_PER_MS: i64 = 10_000;

/// 由系統回報的 timeline 算出「現在」的位置與總長（毫秒）。
///
/// - `start`、`end`、`position`：`TimeSpan` 的 100 奈秒單位。
/// - `updated`、`now`：`DateTime`／`FILETIME` 的 100 奈秒單位（1601 年起算，兩者同一個基準）。
///
/// 播放器回報的 position 是「`updated` 那一刻」的位置；播放中要補上之後經過的時間。
/// `updated` 為 0 或在未來（時鐘不同步）時不補。
pub fn timeline_ms(start: i64, end: i64, position: i64, updated: i64, now: i64, playing: bool, rate: f64) -> (u64, u64) {
    let dur = end.saturating_sub(start).max(0);
    let mut pos = position.saturating_sub(start).max(0) as f64;
    if playing && updated > 0 && now > updated {
        pos += (now - updated) as f64 * rate;
    }
    if dur > 0 {
        pos = pos.min(dur as f64);
    }
    ((pos / TICKS_PER_MS as f64) as u64, (dur / TICKS_PER_MS) as u64)
}

/// 本機推算目前位置：最後一次取樣的位置加上經過時間。`dur_ms` 為 0（直播、未知長度）時不設上限。
pub fn estimate_ms(base_ms: u64, elapsed_ms: u64, playing: bool, rate: f64, dur_ms: u64) -> u64 {
    let pos = if playing { base_ms.saturating_add((elapsed_ms as f64 * rate) as u64) } else { base_ms };
    if dur_ms > 0 { pos.min(dur_ms) } else { pos }
}

/// 到「下一個整秒」還要多久（牆上時間，毫秒），讓秒數一換就更新，而不是固定每秒醒一次、和顯示錯開。
/// 多加一點點，確保醒來時秒數已經換了。
pub fn ms_until_next_second(pos_ms: u64, rate: f64) -> u32 {
    let rate = if rate.is_finite() && rate > 0.0 { rate } else { 1.0 };
    let remaining = 1000 - (pos_ms % 1000);
    ((remaining as f64 / rate).ceil() as u32).clamp(50, 4000) + 15
}

/// 進度條比例 0.0 ~ 1.0。
pub fn fraction(pos_ms: u64, dur_ms: u64) -> f32 {
    if dur_ms == 0 { 0.0 } else { (pos_ms as f64 / dur_ms as f64).clamp(0.0, 1.0) as f32 }
}

/// `m:ss`，滿一小時改成 `h:mm:ss`。寫進既有緩衝區，不配置記憶體。
pub fn format_time(ms: u64, out: &mut String) {
    out.clear();
    let s = ms / 1000;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        let _ = write!(out, "{h}:{m:02}:{s:02}");
    } else {
        let _ = write!(out, "{m}:{s:02}");
    }
}

/// 即時活動的文字：「♪ 曲名 – 歌手」，沒有歌手時只顯示曲名。
pub fn announce_text(title: &str, artist: &str, out: &mut String) {
    out.clear();
    out.push_str("♪ ");
    out.push_str(title);
    if !artist.is_empty() {
        out.push_str(" – ");
        out.push_str(artist);
    }
}

/// 封面裁成置中的正方形：回傳 (x, y, 邊長)。YouTube 等縮圖是 16:9，直接縮會變形。
pub fn center_square(w: u32, h: u32) -> Option<(u32, u32, u32)> {
    if w == 0 || h == 0 {
        return None;
    }
    let side = w.min(h);
    Some(((w - side) / 2, (h - side) / 2, side))
}

/// 播放速度的防呆：系統可能回報 0、負數或沒有值。
pub fn sane_rate(rate: Option<f64>) -> f64 {
    match rate {
        Some(r) if r.is_finite() && r > 0.0 => r,
        _ => 1.0,
    }
}

/// 點在音量條上的 x（模組座標）換算成音量 0.0 ~ 1.0，取到整數百分比。
/// 點在條的左右兩端外一點點也算，分別是 0% 和 100%，比較好點到。
pub fn volume_at(x: f32, bar_x: f32, bar_w: f32) -> f32 {
    if bar_w <= 0.0 {
        return 0.0;
    }
    (((x - bar_x) / bar_w).clamp(0.0, 1.0) * 100.0).round() / 100.0
}

/// 滾輪滾了 `notches` 格（往上為正）之後的音量，一格 2%；沒有變就回傳 None。不到 1% 的先存在 `acc`。
pub fn wheel_volume(acc: &mut f32, notches: f32, level: f32) -> Option<f32> {
    // 換方向時丟掉之前剩下的
    if *acc * notches < 0.0 {
        *acc = 0.0;
    }
    *acc += notches * 2.0;
    let step = acc.trunc();
    *acc -= step;
    let now = (level * 100.0).round();
    let next = (now + step).clamp(0.0, 100.0);
    (next != now).then_some(next / 100.0)
}

/// 音量圖示（Segoe Fluent Icons）：靜音、0、低、中、高。
pub fn volume_icon(level: f32, muted: bool) -> &'static str {
    if muted {
        "\u{E74F}"
    } else if level <= 0.0 {
        "\u{E992}"
    } else if level < 0.34 {
        "\u{E993}"
    } else if level < 0.67 {
        "\u{E994}"
    } else {
        "\u{E995}"
    }
}

/// 「65%」。寫進既有緩衝區，不配置記憶體。
pub fn format_percent(level: f32, out: &mut String) {
    out.clear();
    let _ = write!(out, "{}%", (level.clamp(0.0, 1.0) * 100.0).round() as u32);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_changes_volume_by_two_percent() {
        let mut acc = 0.0;
        assert_eq!(wheel_volume(&mut acc, 1.0, 0.32), Some(0.34));
        assert_eq!(wheel_volume(&mut acc, -2.0, 0.32), Some(0.28));
        assert_eq!(wheel_volume(&mut acc, 1.0, 0.99), Some(1.0));
        assert_eq!(wheel_volume(&mut acc, 1.0, 1.0), None, "已經最大");
        assert_eq!(wheel_volume(&mut acc, -1.0, 0.0), None, "已經最小");
        // 觸控板：累積到 1% 才動
        assert_eq!(wheel_volume(&mut acc, 0.25, 0.5), None);
        assert_eq!(wheel_volume(&mut acc, 0.25, 0.5), Some(0.51));
    }

    #[test]
    fn volume_from_click() {
        assert_eq!(volume_at(150.0, 100.0, 200.0), 0.25);
        assert_eq!(volume_at(95.0, 100.0, 200.0), 0.0);
        assert_eq!(volume_at(310.0, 100.0, 200.0), 1.0);
        assert_eq!(volume_at(100.0 + 200.0 * 0.333, 100.0, 200.0), 0.33);
        assert_eq!(volume_at(5.0, 100.0, 0.0), 0.0);
    }

    #[test]
    fn volume_icons_and_percent() {
        assert_eq!(volume_icon(0.8, true), "\u{E74F}");
        assert_eq!(volume_icon(0.0, false), "\u{E992}");
        assert_eq!(volume_icon(0.2, false), "\u{E993}");
        assert_eq!(volume_icon(0.5, false), "\u{E994}");
        assert_eq!(volume_icon(1.0, false), "\u{E995}");
        let mut s = String::with_capacity(8);
        format_percent(0.654, &mut s);
        assert_eq!(s, "65%");
        format_percent(1.2, &mut s);
        assert_eq!(s, "100%");
        format_percent(0.0, &mut s);
        assert_eq!(s, "0%");
    }

    const SEC: i64 = 10_000_000;

    #[test]
    fn timeline_adds_elapsed_only_while_playing() {
        // 3 分鐘的歌，系統在 10 秒前回報位置是 1:00
        let now = 1_000_000 * SEC;
        let (pos, dur) = timeline_ms(0, 180 * SEC, 60 * SEC, now - 10 * SEC, now, true, 1.0);
        assert_eq!((pos, dur), (70_000, 180_000));
        let (pos, _) = timeline_ms(0, 180 * SEC, 60 * SEC, now - 10 * SEC, now, false, 1.0);
        assert_eq!(pos, 60_000);
        // 1.5 倍速
        let (pos, _) = timeline_ms(0, 180 * SEC, 60 * SEC, now - 10 * SEC, now, true, 1.5);
        assert_eq!(pos, 75_000);
    }

    #[test]
    fn timeline_handles_odd_reports() {
        let now = 1_000_000 * SEC;
        // 沒有更新時間、或更新時間在未來：不補
        assert_eq!(timeline_ms(0, 100 * SEC, 5 * SEC, 0, now, true, 1.0).0, 5_000);
        assert_eq!(timeline_ms(0, 100 * SEC, 5 * SEC, now + SEC, now, true, 1.0).0, 5_000);
        // 補過頭不超過總長
        assert_eq!(timeline_ms(0, 100 * SEC, 95 * SEC, now - 60 * SEC, now, true, 1.0).0, 100_000);
        // StartTime 不是 0
        assert_eq!(timeline_ms(10 * SEC, 70 * SEC, 40 * SEC, 0, now, false, 1.0), (30_000, 60_000));
        // 長度未知（直播）
        assert_eq!(timeline_ms(0, 0, 5 * SEC, now - SEC, now, true, 1.0), (6_000, 0));
        // 負數位置
        assert_eq!(timeline_ms(0, 100 * SEC, -SEC, 0, now, false, 1.0).0, 0);
    }

    #[test]
    fn estimate_progress() {
        assert_eq!(estimate_ms(60_000, 2_500, true, 1.0, 180_000), 62_500);
        assert_eq!(estimate_ms(60_000, 2_500, false, 1.0, 180_000), 60_000);
        assert_eq!(estimate_ms(60_000, 2_000, true, 2.0, 180_000), 64_000);
        assert_eq!(estimate_ms(179_000, 5_000, true, 1.0, 180_000), 180_000);
        assert_eq!(estimate_ms(179_000, 5_000, true, 1.0, 0), 184_000);
    }

    #[test]
    fn next_tick_aligns_to_whole_seconds() {
        assert_eq!(ms_until_next_second(61_000, 1.0), 1015);
        assert_eq!(ms_until_next_second(61_900, 1.0), 115);
        assert_eq!(ms_until_next_second(61_990, 1.0), 65); // 最少 50 ms，避免連續喚醒
        assert_eq!(ms_until_next_second(61_000, 2.0), 515);
        assert_eq!(ms_until_next_second(61_000, 0.0), 1015);
    }

    #[test]
    fn time_formats() {
        let mut s = String::new();
        format_time(0, &mut s);
        assert_eq!(s, "0:00");
        format_time(65_999, &mut s);
        assert_eq!(s, "1:05");
        format_time(600_000, &mut s);
        assert_eq!(s, "10:00");
        format_time(3_723_000, &mut s);
        assert_eq!(s, "1:02:03");
    }

    #[test]
    fn buffers_are_reused() {
        let mut s = String::with_capacity(16);
        let cap = s.capacity();
        for ms in (0..10_000_000).step_by(997) {
            format_time(ms, &mut s);
        }
        assert_eq!(s.capacity(), cap);
    }

    #[test]
    fn announce_formats() {
        let mut s = String::new();
        announce_text("夜曲", "周杰倫", &mut s);
        assert_eq!(s, "♪ 夜曲 – 周杰倫");
        announce_text("Podcast", "", &mut s);
        assert_eq!(s, "♪ Podcast");
    }

    #[test]
    fn fraction_and_crop_and_rate() {
        assert_eq!(fraction(50, 100), 0.5);
        assert_eq!(fraction(150, 100), 1.0);
        assert_eq!(fraction(5, 0), 0.0);
        assert_eq!(center_square(1280, 720), Some((280, 0, 720)));
        assert_eq!(center_square(300, 300), Some((0, 0, 300)));
        assert_eq!(center_square(0, 300), None);
        assert_eq!(sane_rate(Some(1.25)), 1.25);
        assert_eq!(sane_rate(Some(0.0)), 1.0);
        assert_eq!(sane_rate(Some(f64::NAN)), 1.0);
        assert_eq!(sane_rate(None), 1.0);
    }
}
