//! 版面計算：所有尺寸以 DIP（96 DPI 下的像素）定義，乘上 DPI 縮放後得到實際像素。

use windows::Win32::Foundation::RECT;

/// 膠囊頂端與螢幕上緣的距離。
const TOP_GAP: f32 = 8.0;
const COLLAPSED_W: f32 = 188.0;
const COLLAPSED_H: f32 = 34.0;
const EXPANDED_W: f32 = 460.0;
const EXPANDED_H: f32 = 168.0;
const EXPANDED_RADIUS: f32 = 26.0;
/// 展開回彈時會超出目標尺寸，左右和下方預留空間，避免回彈被切掉。
const OVERSHOOT_PAD: f32 = 16.0;

/// 膠囊形狀，座標相對於 visual（像素）。上緣固定為 0。
#[derive(Clone, Copy, Debug)]
pub struct Shape {
    pub left: f32,
    pub right: f32,
    pub bottom: f32,
    pub radius: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub scale: f32,
    /// 視窗在螢幕上的位置與大小（像素）。
    pub win_x: i32,
    pub win_y: i32,
    pub win_w: i32,
    pub win_h: i32,
    /// visual 相對於視窗上緣的位移（像素）。
    pub top_gap: f32,
    pub surf_w: u32,
    pub surf_h: u32,
    pub collapsed: Shape,
    pub expanded: Shape,
}

impl Layout {
    /// `monitor`：膠囊所在螢幕的範圍（像素）；`dpi`：該螢幕的 DPI。
    pub fn compute(monitor: RECT, dpi: u32) -> Self {
        let s = dpi as f32 / 96.0;
        let px = |v: f32| (v * s).round();

        let surf_w = px(EXPANDED_W + 2.0 * OVERSHOOT_PAD);
        let surf_h = px(EXPANDED_H + OVERSHOOT_PAD);
        let top_gap = px(TOP_GAP);
        let win_w = surf_w as i32;
        let win_h = (top_gap + surf_h) as i32;
        let mon_w = monitor.right - monitor.left;

        let cx = surf_w / 2.0;
        let cw = px(COLLAPSED_W);
        let ch = px(COLLAPSED_H);
        let pad = px(OVERSHOOT_PAD);

        Layout {
            scale: s,
            win_x: monitor.left + (mon_w - win_w) / 2,
            win_y: monitor.top,
            win_w,
            win_h,
            top_gap,
            surf_w: surf_w as u32,
            surf_h: surf_h as u32,
            collapsed: Shape { left: cx - cw / 2.0, right: cx + cw / 2.0, bottom: ch, radius: ch / 2.0 },
            expanded: Shape { left: pad, right: surf_w - pad, bottom: px(EXPANDED_H), radius: px(EXPANDED_RADIUS) },
        }
    }

    /// 收合時可點擊的範圍（視窗座標）。往上延伸到螢幕邊緣：滑鼠直接甩到最上面也能觸發。
    pub fn collapsed_hit_rect(&self) -> RECT {
        let c = &self.collapsed;
        RECT {
            left: c.left.floor() as i32,
            top: 0,
            right: c.right.ceil() as i32,
            bottom: (self.top_gap + c.bottom).ceil() as i32,
        }
    }

    /// 展開時可點擊的範圍：整個視窗（包含回彈邊距，否則回彈會被視窗區域切掉）。
    pub fn expanded_hit_rect(&self) -> RECT {
        RECT { left: 0, top: 0, right: self.win_w, bottom: self.win_h }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centered_on_monitor_at_any_dpi() {
        let mon = RECT { left: 1920, top: 0, right: 1920 + 2560, bottom: 1440 };
        for dpi in [96, 120, 144, 192] {
            let l = Layout::compute(mon, dpi);
            let center = l.win_x + l.win_w / 2;
            assert!((center - (1920 + 1280)).abs() <= 1, "dpi {dpi}");
            assert!(l.collapsed.left > l.expanded.left && l.collapsed.right < l.expanded.right);
            assert!(l.expanded.bottom <= l.surf_h as f32);
        }
    }
}
