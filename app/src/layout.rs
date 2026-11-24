//! 版面計算：所有尺寸以 DIP（96 DPI 下的像素）定義，乘上 DPI 縮放後得到實際像素。
//!
//! 座標系統：
//! - 「visual 座標」：根 visual 的左上角為原點。根 visual 位於視窗上緣往下 `top_gap` 的位置，
//!   包含左右與下方的回彈邊距。
//! - 模組與面板的矩形以 DIP 記錄（`slots`、`footer`），膠囊形狀以像素記錄（給 clip 動畫用）。

use ovelo_api::{Rect, Size};
use windows::Win32::Foundation::RECT;

/// 膠囊頂端與螢幕上緣的距離。
const TOP_GAP: f32 = 8.0;
const COLLAPSED_W: f32 = 188.0;
const COLLAPSED_H: f32 = 34.0;
/// 即時活動時膠囊拉長後的寬度（高度與收合時相同）。
const ACTIVITY_W: f32 = 340.0;
/// 膠囊外圈邊框寬度。
const BORDER: f32 = 1.0;
const EXPANDED_MIN_W: f32 = 420.0;
const EXPANDED_RADIUS: f32 = 26.0;
/// 展開後上方保留給品牌列的高度（含收合膠囊的位置）。
const HEADER_H: f32 = 46.0;
const SIDE_PAD: f32 = 20.0;
const BOTTOM_PAD: f32 = 18.0;
/// 模組之間的間距。
const GAP: f32 = 12.0;
/// 設定檔錯誤訊息列的高度。
const FOOTER_H: f32 = 24.0;
/// 沒有任何模組時，內容區的高度（放提示文字）。
const EMPTY_H: f32 = 44.0;
/// 展開回彈時會超出目標尺寸，左右和下方預留空間，避免回彈被切掉。
const OVERSHOOT_PAD: f32 = 16.0;
/// 子母畫面：影片四周的深色邊。DWM 縮圖裁不出圓角，所以影片內縮放在圓角底裡面，像一台小電視。
/// 圓角不能大於內縮的 3.4 倍，否則影片的直角會露出圓角外。
const PIP_INSET: f32 = 12.0;
const PIP_RADIUS: f32 = 22.0;
/// 子母畫面下方的控制列高度（重新框選、狀態、關閉）。
const PIP_BAR_H: f32 = 30.0;

/// 子母畫面的版面。只在偷懶模式時存在，此時視窗會放大到放得下它。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pip {
    pub shape: Shape,
    /// 整個長方形（visual 座標，DIP）。
    pub panel: Rect,
    /// 影片（visual 座標，DIP）。
    pub video: Rect,
    /// 影片在視窗中的位置（視窗座標，像素），給 DWM 縮圖用。
    pub video_px: RECT,
    /// 控制列（visual 座標，DIP）。
    pub bar: Rect,
}

/// 膠囊形狀，座標相對於根 visual（像素）。上緣固定為 0。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    pub left: f32,
    pub right: f32,
    pub bottom: f32,
    pub radius: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    /// 膠囊所在螢幕的範圍（像素）。全螢幕偵測用來判斷全螢幕程式是不是在這台螢幕上。
    pub monitor: RECT,
    pub scale: f32,
    pub dpi: u32,
    /// 視窗在螢幕上的位置與大小（像素）。
    pub win_x: i32,
    pub win_y: i32,
    pub win_w: i32,
    pub win_h: i32,
    /// 根 visual 相對於視窗上緣的位移（像素）。
    pub top_gap: f32,
    /// 根 visual 的 surface 大小（像素）。
    pub surf_w: u32,
    pub surf_h: u32,
    pub collapsed: Shape,
    pub activity: Shape,
    pub expanded: Shape,
    /// 邊框寬度（像素，至少 1）。內層裁切比外層內縮這麼多。
    pub border: f32,
    /// 每個模組的位置（visual 座標，DIP），順序與傳入的 sizes 相同。
    pub slots: Vec<Rect>,
    /// 內容區（visual 座標，DIP）。沒有模組時用來放提示文字。
    pub content: Rect,
    /// 錯誤訊息列（visual 座標，DIP）。
    pub footer: Option<Rect>,
    /// 子母畫面（只在偷懶模式時有）。
    pub pip: Option<Pip>,
}

impl Layout {
    /// `monitor`：膠囊所在螢幕的範圍（像素）；`dpi`：該螢幕的 DPI；
    /// `sizes`：各模組想要的大小（DIP）；`footer`：是否要顯示錯誤訊息列；
    /// `pip`：偷懶模式時影片要顯示的大小（DIP），平常為 None。
    pub fn compute(monitor: RECT, dpi: u32, sizes: &[Size], footer: bool, pip: Option<Size>) -> Self {
        let s = dpi as f32 / 96.0;
        let px = |v: f32| (v * s).round();

        // ── 內容區大小（DIP）──
        let row_w = sizes.iter().map(|z| z.w).sum::<f32>() + GAP * sizes.len().saturating_sub(1) as f32;
        let row_h = sizes.iter().map(|z| z.h).fold(0.0, f32::max);
        let content_h = if sizes.is_empty() { EMPTY_H } else { row_h };
        let panel_w = (row_w + 2.0 * SIDE_PAD).max(EXPANDED_MIN_W);
        let footer_h = if footer { FOOTER_H } else { 0.0 };
        let panel_h = HEADER_H + content_h + footer_h + BOTTOM_PAD;

        // ── 根 visual 與視窗（像素）──
        // 偷懶模式時視窗要同時放得下面板與子母畫面（兩者之間有動畫）；平常只放得下面板，不多佔記憶體
        let pip_box = pip.map(|v| Size { w: v.w + 2.0 * PIP_INSET, h: PIP_INSET + v.h + PIP_BAR_H });
        let box_w = pip_box.map_or(panel_w, |p| p.w.max(panel_w));
        let box_h = pip_box.map_or(panel_h, |p| p.h.max(panel_h));
        let surf_w = px(box_w + 2.0 * OVERSHOOT_PAD);
        let surf_h = px(box_h + OVERSHOOT_PAD);
        let top_gap = px(TOP_GAP);
        let win_w = surf_w as i32;
        let win_h = (top_gap + surf_h) as i32;
        let mon_w = monitor.right - monitor.left;

        let cx = surf_w / 2.0;
        let cw = px(COLLAPSED_W);
        let ch = px(COLLAPSED_H);
        // 活動膠囊不能比面板寬，否則展開時反而變窄
        let aw = px(ACTIVITY_W).min(px(panel_w));
        let pw = px(panel_w);

        // ── 模組位置（DIP，visual 座標）：一列置中排列，垂直置中 ──
        let panel_left = (surf_w / s - panel_w) / 2.0;
        let mut x = panel_left + (panel_w - row_w) / 2.0;
        let slots = sizes
            .iter()
            .map(|z| {
                let r = Rect::new(x, HEADER_H + (row_h - z.h) / 2.0, z.w, z.h);
                x += z.w + GAP;
                r
            })
            .collect();
        let content = Rect::new(panel_left + SIDE_PAD, HEADER_H, panel_w - 2.0 * SIDE_PAD, content_h);
        let footer = footer.then(|| Rect::new(panel_left + SIDE_PAD, HEADER_H + content_h, panel_w - 2.0 * SIDE_PAD, FOOTER_H));
        let pip = pip.zip(pip_box).map(|(v, b)| {
            let panel = Rect::new((surf_w / s - b.w) / 2.0, 0.0, b.w, b.h);
            let video = Rect::new(panel.x + PIP_INSET, PIP_INSET, v.w, v.h);
            let bar = Rect::new(video.x, video.y + video.h, v.w, PIP_BAR_H);
            let (vw, vh) = (px(v.w), px(v.h));
            let vx = px(video.x);
            let vy = top_gap + px(video.y);
            Pip {
                shape: Shape { left: cx - px(b.w) / 2.0, right: cx + px(b.w) / 2.0, bottom: px(b.h), radius: px(PIP_RADIUS) },
                panel,
                video,
                video_px: RECT { left: vx as i32, top: vy as i32, right: (vx + vw) as i32, bottom: (vy + vh) as i32 },
                bar,
            }
        });

        Layout {
            monitor,
            scale: s,
            dpi,
            win_x: monitor.left + (mon_w - win_w) / 2,
            win_y: monitor.top,
            win_w,
            win_h,
            top_gap,
            surf_w: surf_w as u32,
            surf_h: surf_h as u32,
            collapsed: Shape { left: cx - cw / 2.0, right: cx + cw / 2.0, bottom: ch, radius: ch / 2.0 },
            activity: Shape { left: cx - aw / 2.0, right: cx + aw / 2.0, bottom: ch, radius: ch / 2.0 },
            expanded: Shape { left: cx - pw / 2.0, right: cx + pw / 2.0, bottom: px(panel_h), radius: px(EXPANDED_RADIUS) },
            border: px(BORDER).max(1.0),
            slots,
            content,
            footer,
            pip,
        }
    }

    /// DIP 矩形 → 像素（位置四捨五入、大小無條件進位，確保文字落在整數像素上不糊）。
    pub fn to_px(&self, r: Rect) -> (f32, f32, u32, u32) {
        let s = self.scale;
        ((r.x * s).round(), (r.y * s).round(), (r.w * s).ceil().max(1.0) as u32, (r.h * s).ceil().max(1.0) as u32)
    }

    /// 收合時的膠囊範圍（visual 座標，DIP）。
    pub fn collapsed_dip(&self) -> Rect {
        self.shape_dip(&self.collapsed)
    }

    /// 即時活動時的膠囊範圍（visual 座標，DIP）。
    pub fn activity_dip(&self) -> Rect {
        self.shape_dip(&self.activity)
    }

    fn shape_dip(&self, c: &Shape) -> Rect {
        let s = self.scale;
        Rect::new(c.left / s, 0.0, (c.right - c.left) / s, c.bottom / s)
    }

    /// 視窗座標（像素）→ visual 座標（DIP）。
    pub fn client_to_dip(&self, x: i32, y: i32) -> (f32, f32) {
        (x as f32 / self.scale, (y as f32 - self.top_gap) / self.scale)
    }

    /// 收合或即時活動時可點擊的範圍（視窗座標）。往上延伸到螢幕邊緣：滑鼠直接甩到最上面也能觸發。
    pub fn capsule_hit_rect(&self, c: &Shape) -> RECT {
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

    /// 子母畫面可點擊的範圍：只有長方形本身，旁邊的空白讓滑鼠穿透到下面的視窗。
    pub fn pip_hit_rect(&self) -> RECT {
        match &self.pip {
            Some(p) => self.capsule_hit_rect(&p.shape),
            None => self.expanded_hit_rect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MON: RECT = RECT { left: 1920, top: 0, right: 1920 + 2560, bottom: 1440 };

    #[test]
    fn centered_on_monitor_at_any_dpi() {
        for dpi in [96, 120, 144, 192] {
            let l = Layout::compute(MON, dpi, &[Size { w: 168.0, h: 84.0 }], false, None);
            let center = l.win_x + l.win_w / 2;
            assert!((center - (1920 + 1280)).abs() <= 1, "dpi {dpi}");
            assert!(l.collapsed.left > l.expanded.left && l.collapsed.right < l.expanded.right);
            assert!(l.expanded.bottom <= l.surf_h as f32);
            // 寬度：收合 < 活動 ≤ 展開，三者都置中
            assert!(l.activity.left < l.collapsed.left && l.activity.right > l.collapsed.right);
            assert!(l.activity.left >= l.expanded.left && l.activity.right <= l.expanded.right);
            assert!((l.activity.left + l.activity.right - l.collapsed.left - l.collapsed.right).abs() < 1.0);
            assert!(l.border >= 1.0);
        }
    }

    #[test]
    fn slots_are_inside_panel_and_do_not_overlap() {
        let sizes = [Size { w: 168.0, h: 84.0 }, Size { w: 200.0, h: 60.0 }, Size { w: 120.0, h: 84.0 }];
        for dpi in [96, 144] {
            let l = Layout::compute(MON, dpi, &sizes, true, None);
            let s = l.scale;
            let (left, right, bottom) = (l.expanded.left / s, l.expanded.right / s, l.expanded.bottom / s);
            for (i, r) in l.slots.iter().enumerate() {
                assert!(r.x >= left && r.x + r.w <= right, "slot {i} 超出左右");
                assert!(r.y >= 0.0 && r.y + r.h <= bottom, "slot {i} 超出上下");
                if let Some(next) = l.slots.get(i + 1) {
                    assert!(r.x + r.w <= next.x, "slot {i} 與下一個重疊");
                }
            }
            let f = l.footer.unwrap();
            assert!(f.y + f.h <= bottom);
        }
    }

    #[test]
    fn panel_grows_to_fit_wide_content() {
        let narrow = Layout::compute(MON, 96, &[Size { w: 100.0, h: 50.0 }], false, None);
        let wide = Layout::compute(MON, 96, &[Size { w: 400.0, h: 50.0 }, Size { w: 300.0, h: 50.0 }], false, None);
        assert!(wide.win_w > narrow.win_w);
        let footer = Layout::compute(MON, 96, &[Size { w: 100.0, h: 50.0 }], true, None);
        assert!(footer.win_h > narrow.win_h);
    }

    #[test]
    fn pip_grows_window_and_stays_centered() {
        let sizes = [Size { w: 168.0, h: 84.0 }];
        for dpi in [96, 144] {
            let normal = Layout::compute(MON, dpi, &sizes, false, None);
            let l = Layout::compute(MON, dpi, &sizes, false, Some(Size { w: 480.0, h: 270.0 }));
            let p = l.pip.expect("有子母畫面");
            assert!(l.win_w > normal.win_w && l.win_h > normal.win_h);
            // 視窗左右對稱放大：膠囊與面板在螢幕上的位置不變
            assert_eq!(l.win_x + l.win_w / 2, normal.win_x + normal.win_w / 2);
            let screen = |l: &Layout, v: f32| l.win_x as f32 + v;
            assert!((screen(&l, l.collapsed.left) - screen(&normal, normal.collapsed.left)).abs() <= 1.0);
            assert!((screen(&l, l.expanded.left) - screen(&normal, normal.expanded.left)).abs() <= 1.0);
            // 影片在長方形裡面，控制列在影片下方，長方形在視窗裡面
            assert!(p.shape.left >= 0.0 && p.shape.right <= l.surf_w as f32 && p.shape.bottom <= l.surf_h as f32);
            assert!(p.video.x > p.panel.x && p.video.x + p.video.w < p.panel.x + p.panel.w);
            assert!(p.bar.y >= p.video.y + p.video.h && p.bar.y + p.bar.h <= p.panel.h);
            assert!(p.video_px.left > 0 && p.video_px.right < l.win_w && p.video_px.bottom < l.win_h);
        }
    }

    #[test]
    fn empty_module_list_still_has_room_for_hint() {
        let l = Layout::compute(MON, 96, &[], false, None);
        assert!(l.slots.is_empty());
        assert!(l.content.h > 0.0);
    }
}
