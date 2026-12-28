//! 版面計算：所有尺寸以 DIP（96 DPI 下的像素）定義，乘上 DPI 縮放後得到實際像素。
//!
//! 座標系統：
//! - 「visual 座標」：根 visual 的左上角為原點。根 visual 位於視窗上緣往下 `top_gap` 的位置，
//!   包含左右與下方的回彈邊距。
//! - 模組與面板的矩形以 DIP 記錄（`slots`、`footer`），膠囊形狀以像素記錄（給 clip 動畫用）。

use ovelo_api::{RICH_ACTIVITY, Rect, Size};
use windows::Win32::Foundation::RECT;

/// 收合膠囊的寬度與離螢幕上緣的距離（DIP），來自設定檔 `[capsule]`。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    pub width: f32,
    pub top: f32,
}

impl Default for Geometry {
    fn default() -> Self {
        Geometry { width: 188.0, top: 8.0 }
    }
}

const COLLAPSED_H: f32 = 34.0;
/// 即時活動時膠囊拉長後的寬度（高度與收合時相同）。
const ACTIVITY_W: f32 = 340.0;
/// 收合膠囊右側標記的寬度與右邊距。平常放得下兩個中文字；文字較長時加寬到放得下（見 [`badge_width`]）。
const BADGE_W: f32 = 36.0;
const BADGE_MAX_W: f32 = 72.0;
const BADGE_RIGHT: f32 = 10.0;
/// 膠囊外圈邊框寬度。
const BORDER: f32 = 1.0;
/// 面板展開時，活動標籤（彩色外框）離活動範圍左右邊緣的距離。
pub const NOTICE_PAD: f32 = 6.0;
const EXPANDED_MIN_W: f32 = 420.0;
pub const EXPANDED_RADIUS: f32 = 26.0;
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
/// 頁面點點：第一個點的左邊距、直徑、點與點的中心距離。第一個點就是原本的綠點。
const DOT_LEFT: f32 = 16.0;
pub const DOT: f32 = 7.0;
const DOT_STEP: f32 = 14.0;
/// 模組卡片的圓角（和各模組自己畫的卡片底相同）。
pub const CARD_RADIUS: f32 = 14.0;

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
    /// 大型即時活動（卡片）的形狀：大小固定為 [`RICH_ACTIVITY`]，置中、上緣與膠囊相同。
    pub rich: Shape,
    pub expanded: Shape,
    /// 邊框寬度（像素，至少 1）。內層裁切比外層內縮這麼多。
    pub border: f32,
    /// 每個模組的位置（visual 座標，DIP），順序與傳入的 sizes 相同。
    pub slots: Vec<Rect>,
    /// 每個模組底下的卡片（和 `slots` 同寬、同一列最高的高度）。核心畫在背景上，
    /// 模組垂直置中放在裡面：一列卡片等高，矮的模組不會參差地浮在中間。
    pub cards: Vec<Rect>,
    /// 內容區（visual 座標，DIP）。沒有模組時用來放提示文字。
    pub content: Rect,
    /// 錯誤訊息列（visual 座標，DIP）。
    pub footer: Option<Rect>,
}

impl Layout {
    /// `monitor`：膠囊所在螢幕的範圍（像素）；`dpi`：該螢幕的 DPI；
    /// `sizes`：各模組想要的大小（DIP）；`footer`：是否要顯示錯誤訊息列；
    /// `room`：視窗至少要放得下的面板大小（DIP）。有多個頁面時傳最大那頁的面板大小，
    /// 切換頁面就不必改視窗大小，只播 clip 動畫（CLAUDE.md 第 3 節）。
    pub fn compute(monitor: RECT, dpi: u32, sizes: &[Size], footer: bool, room: Size, geo: Geometry) -> Self {
        let s = dpi as f32 / 96.0;
        let px = |v: f32| (v * s).round();

        // ── 內容區大小（DIP）──
        let row_w = sizes.iter().map(|z| z.w).sum::<f32>() + GAP * sizes.len().saturating_sub(1) as f32;
        let row_h = sizes.iter().map(|z| z.h).fold(0.0, f32::max);
        let content_h = if sizes.is_empty() { EMPTY_H } else { row_h };
        let Size { w: panel_w, h: panel_h } = panel_size(sizes, footer);

        // ── 根 visual 與視窗（像素）──
        let surf_w = px(panel_w.max(room.w) + 2.0 * OVERSHOOT_PAD);
        // 卡片可能比面板高（模組都很矮時）：視窗取兩者較高的，卡片才不會被切掉。視窗大小只在排版時決定
        let surf_h = px(panel_h.max(room.h).max(RICH_ACTIVITY.h) + OVERSHOOT_PAD);
        let top_gap = px(geo.top);
        let win_w = surf_w as i32;
        let win_h = (top_gap + surf_h) as i32;
        let mon_w = monitor.right - monitor.left;

        let cx = surf_w / 2.0;
        let cw = px(geo.width);
        let ch = px(COLLAPSED_H);
        // 活動膠囊不能比面板寬，否則展開時反而變窄
        // 活動膠囊比收合寬一些（收合設得很寬時也一樣），但不能比面板寬，否則展開時反而變窄
        let aw = px(ACTIVITY_W.max(geo.width + 40.0)).min(px(panel_w));
        let pad = px(OVERSHOOT_PAD);
        // 卡片不能比視窗寬（面板最窄 420，卡片 340，實際上一定放得下）
        let rw = px(RICH_ACTIVITY.w).min(surf_w - 2.0 * pad);

        // ── 模組位置（DIP，visual 座標）：一列置中排列；卡片等高，模組在卡片裡垂直置中 ──
        let pad_dip = pad / s;
        let panel_left = (surf_w / s - panel_w) / 2.0;
        let mut x = panel_left + (panel_w - row_w) / 2.0;
        let mut cards = Vec::with_capacity(sizes.len());
        let slots = sizes
            .iter()
            .map(|z| {
                // 置中後取整數 DIP，模組的文字才不會落在半像素上變糊
                let r = Rect::new(x, HEADER_H + ((row_h - z.h) / 2.0).round(), z.w, z.h);
                cards.push(Rect::new(x, HEADER_H, z.w, row_h));
                x += z.w + GAP;
                r
            })
            .collect();
        let content = Rect::new(panel_left + SIDE_PAD, HEADER_H, panel_w - 2.0 * SIDE_PAD, content_h);
        let footer =
            footer.then(|| Rect::new(panel_left + SIDE_PAD, HEADER_H + content_h, panel_w - 2.0 * SIDE_PAD, FOOTER_H));
        debug_assert!(panel_left + 0.5 >= pad_dip);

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
            rich: Shape {
                left: cx - rw / 2.0,
                right: cx + rw / 2.0,
                bottom: px(RICH_ACTIVITY.h),
                radius: px(EXPANDED_RADIUS),
            },
            expanded: Shape {
                left: cx - px(panel_w) / 2.0,
                right: cx + px(panel_w) / 2.0,
                bottom: px(panel_h),
                radius: px(EXPANDED_RADIUS),
            },
            border: px(BORDER).max(1.0),
            slots,
            cards,
            content,
            footer,
        }
    }

    /// 讓第 `i` 個模組貼齊卡片上緣（[`ovelo_api::Module::anchor_top`]），而不是在卡片裡置中。
    pub fn anchor_top(&mut self, i: usize) {
        if let (Some(slot), Some(card)) = (self.slots.get_mut(i), self.cards.get(i)) {
            slot.y = card.y;
        }
    }

    /// 讓第 `i` 個模組撐滿整張卡片（[`ovelo_api::Module::fill_card`]）。
    pub fn fill_card(&mut self, i: usize) {
        if let (Some(slot), Some(card)) = (self.slots.get_mut(i), self.cards.get(i)) {
            *slot = *card;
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

    /// 大型即時活動（卡片）的範圍（visual 座標，DIP）。
    pub fn rich_dip(&self) -> Rect {
        self.shape_dip(&self.rich)
    }

    /// 收合膠囊右側標記可以用的範圍（visual 座標，DIP）。標記靠右對齊畫在裡面，寬度見 [`Layout::badge_w`]。
    pub fn badge_dip(&self) -> Rect {
        let cap = self.collapsed_dip();
        // 膠囊調得很窄時，至少留一半給左邊的點點與名稱
        let w = BADGE_MAX_W.min(cap.w / 2.0 - BADGE_RIGHT).max(BADGE_W);
        Rect::new(cap.x + cap.w - BADGE_RIGHT - w, 0.0, w, cap.h)
    }

    /// 標記顯示 `text` 時的寬度。
    pub fn badge_w(&self, text: &str) -> f32 {
        badge_width(text).min(self.badge_dip().w)
    }

    /// 即時活動顯示時標記的位置：膠囊往兩側拉長，標記跟著到最右邊，才不會浮在文字中間。
    pub fn badge_in_activity_dip(&self) -> Rect {
        let (a, b) = (self.activity_dip(), self.badge_dip());
        Rect { x: a.x + a.w - BADGE_RIGHT - b.w, ..b }
    }

    /// 面板展開時，活動標籤兩側各要縮多少（DIP）：只有一兩個小模組的面板比較窄，標籤不縮會蓋到圖釘。
    pub fn notice_inset(&self) -> f32 {
        let a = self.activity_dip();
        // 標籤右緣在活動範圍內縮 NOTICE_PAD，再和圖釘留 4
        (a.x + a.w - NOTICE_PAD + 4.0 - self.pin_dip().x).max(0.0).round()
    }

    /// 即時活動的文字右邊要留多少（DIP）：沒有標記時只留邊距，有的話停在標記左邊。
    pub fn activity_right(&self, badge: &str) -> f32 {
        if badge.is_empty() { 16.0 } else { BADGE_RIGHT + self.badge_w(badge) + 6.0 }
    }

    /// 膠囊上的文字 `text` 的範圍（visual 座標，DIP）。`left` 是點點佔掉的寬度，`badge` 是標記的文字。
    /// 名稱（`centered`）放得下就置中在整個膠囊；會碰到點點或標記時，改成置中在兩者中間剩下的空間，太長就用「…」結尾。
    /// 沒有標記時也留短標記的位置：「中」「英」出現或消失時名稱才不會跳動，也不用重畫。
    pub fn caption_dip(&self, left: f32, badge: &str, text: &str, centered: bool) -> Rect {
        let cap = self.collapsed_dip();
        let w = self.badge_w(badge);
        let right = if w > BADGE_W { BADGE_RIGHT + w + 6.0 } else { BADGE_RIGHT + BADGE_W };
        if centered && text_width(text) <= cap.w - 2.0 * left.max(right) {
            return cap;
        }
        Rect::new(cap.x + left, cap.y, (cap.w - left - right).max(0.0), cap.h)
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

    /// 展開時可點擊的範圍：面板加上回彈邊距（否則回彈會被視窗區域切掉）。
    /// 視窗可能是為比較大的頁面準備的，不能直接用整個視窗，旁邊空白處要讓滑鼠穿透。
    pub fn expanded_hit_rect(&self) -> RECT {
        let pad = (OVERSHOOT_PAD * self.scale).round();
        let e = &self.expanded;
        RECT {
            left: ((e.left - pad).floor() as i32).max(0),
            top: 0,
            right: ((e.right + pad).ceil() as i32).min(self.win_w),
            bottom: ((self.top_gap + e.bottom + pad).ceil() as i32).min(self.win_h),
        }
    }

    /// 品牌列最右邊的設定（齒輪）按鈕（visual 座標，DIP）。只有展開時看得到（在收合膠囊外面）。
    pub fn gear_dip(&self) -> Rect {
        let c = self.content;
        Rect::new(c.x + c.w - 24.0, (COLLAPSED_H - 24.0) / 2.0 + 4.0, 24.0, 24.0)
    }

    /// 圖釘：在齒輪左邊。
    pub fn pin_dip(&self) -> Rect {
        let g = self.gear_dip();
        Rect::new(g.x - 28.0, g.y, 24.0, 24.0)
    }

    /// 第 `i` 個頁面點點的範圍（visual 座標，DIP）：在收合膠囊左側，第一個就是原本的綠點。
    pub fn dot_dip(&self, i: usize) -> Rect {
        let cap = self.collapsed_dip();
        Rect::new(cap.x + DOT_LEFT + DOT_STEP * i as f32, (cap.h - DOT) / 2.0, DOT, DOT)
    }

    /// 點擊點點的判定範圍：比點本身大，整個膠囊高度、左右各到相鄰點的一半。
    pub fn dot_hit(&self, i: usize, x: f32, y: f32) -> bool {
        let d = self.dot_dip(i);
        let cx = d.x + DOT / 2.0;
        y >= 0.0 && y <= self.collapsed_dip().h && (x - cx).abs() <= DOT_STEP / 2.0
    }
}

/// 面板大小（DIP），不含回彈邊距。
pub fn panel_size(sizes: &[Size], footer: bool) -> Size {
    let row_w = sizes.iter().map(|z| z.w).sum::<f32>() + GAP * sizes.len().saturating_sub(1) as f32;
    let row_h = sizes.iter().map(|z| z.h).fold(0.0, f32::max);
    let content_h = if sizes.is_empty() { EMPTY_H } else { row_h };
    let footer_h = if footer { FOOTER_H } else { 0.0 };
    Size { w: (row_w + 2.0 * SIDE_PAD).max(EXPANDED_MIN_W), h: HEADER_H + content_h + footer_h + BOTTOM_PAD }
}

/// 標記文字加上左右留白的寬度，最小 [`BADGE_W`]。
pub fn badge_width(text: &str) -> f32 {
    (text_width(text) + 10.0).max(BADGE_W)
}

/// 膠囊上的文字（13 DIP 半粗體）的寬度。依字元種類估計、寧可寬一點：
/// 差幾個像素看不出來，不用為了一小段字去建立文字排版物件。
pub fn text_width(text: &str) -> f32 {
    text.chars()
        .map(|c| match c {
            ':' | '.' | ',' | '\'' | '|' | '!' | ' ' => 4.0,
            '%' | '@' | 'M' | 'W' | 'm' | 'w' => 12.0,
            'A'..='Z' => 9.0,
            '\0'..='\u{24F}' => 7.8,
            // 前一個字的變體選擇符，本身沒有寬度
            '\u{FE0E}' | '\u{FE0F}' => 0.0,
            // 中文、全形
            '\u{2E80}'..='\u{D7FF}' | '\u{F900}'..='\u{FFEF}' => 13.0,
            // 符號與表情符號
            _ => 18.0,
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MON: RECT = RECT { left: 1920, top: 0, right: 1920 + 2560, bottom: 1440 };

    #[test]
    fn centered_on_monitor_at_any_dpi() {
        for dpi in [96, 120, 144, 192] {
            let l = Layout::compute(MON, dpi, &[Size { w: 168.0, h: 84.0 }], false, Size::default(), Geometry::default());
            let center = l.win_x + l.win_w / 2;
            assert!((center - (1920 + 1280)).abs() <= 1, "dpi {dpi}");
            assert!(l.collapsed.left > l.expanded.left && l.collapsed.right < l.expanded.right);
            assert!(l.expanded.bottom <= l.surf_h as f32);
            // 寬度：收合 < 活動 ≤ 展開，三者都置中
            assert!(l.activity.left < l.collapsed.left && l.activity.right > l.collapsed.right);
            assert!(l.activity.left >= l.expanded.left && l.activity.right <= l.expanded.right);
            assert!((l.activity.left + l.activity.right - l.collapsed.left - l.collapsed.right).abs() < 1.0);
            assert!(l.border >= 1.0);
            // 標記在收合膠囊內、品牌名右側
            let (cap, b) = (l.collapsed_dip(), l.badge_dip());
            assert!(b.x + b.w - l.badge_w("中") > cap.x + cap.w / 2.0 + 25.0 && b.x + b.w < cap.x + cap.w - 8.0);
        }
    }

    #[test]
    fn activity_text_never_runs_under_the_badge() {
        for dpi in [96, 120, 144, 192] {
            for width in [120.0, 188.0, 320.0] {
                let l = Layout::compute(MON, dpi, &[], false, Size::default(), Geometry { width, top: 8.0 });
                let (a, b) = (l.activity_dip(), l.badge_in_activity_dip());
                assert!((b.x + b.w - (a.x + a.w - BADGE_RIGHT)).abs() < 0.01, "靠右");
                for text in ["中", "\u{E720}", "⏱15:30", "WWWWWWWWWWWW"] {
                    let text_right = a.x + a.w - l.activity_right(text);
                    assert!(text_right <= b.x + b.w - l.badge_w(text) - 5.0, "{text}");
                }
                assert_eq!(l.activity_right(""), 16.0, "沒有標記時文字用滿");
            }
        }
    }

    #[test]
    fn notice_in_the_panel_never_covers_the_pin() {
        for dpi in [96, 120, 144, 192] {
            for cap in [160.0, 188.0, 300.0] {
                for w in [160.0, 380.0, 410.0, 440.0, 480.0, 900.0] {
                    let l = Layout::compute(MON, dpi, &[Size { w, h: 84.0 }], false, Size::default(), Geometry { width: cap, top: 8.0 });
                    let (a, inset) = (l.activity_dip(), l.notice_inset());
                    let right = a.x + a.w - NOTICE_PAD - inset;
                    assert!(right <= l.pin_dip().x - 3.0, "dpi {dpi} 膠囊 {cap} 模組 {w}");
                    // 還放得下十幾個中文字；面板夠寬時不縮
                    assert!(a.w - 2.0 * (NOTICE_PAD + inset) >= 260.0);
                    assert_eq!(inset > 0.0, w < 440.0, "模組 {w}");
                }
            }
        }
    }

    #[test]
    fn badge_grows_and_caption_makes_room() {
        // 短標記、圖示維持原本的寬度
        for s in ["", "中", "英", "中文", "\u{E720}"] {
            assert_eq!(badge_width(s), BADGE_W, "{s}");
        }
        // 計時器的結束時刻、文件說的「最多 4 個中文字」都放得下
        assert!(badge_width("⏱15:30") > 51.0 && badge_width("建置完成") >= 62.0);
        // 預設寬度、最多四個模式：短名稱照樣置中在整個膠囊
        let l = Layout::compute(MON, 144, &[], false, Size::default(), Geometry::default());
        assert_eq!(l.caption_dip(66.0, "中", "Ovelo", true), l.collapsed_dip());
        // 設定檔允許的最窄、預設、最寬
        for width in [160.0, 188.0, 300.0] {
            let l = Layout::compute(MON, 144, &[], false, Size::default(), Geometry { width, top: 8.0 });
            let (cap, area) = (l.collapsed_dip(), l.badge_dip());
            assert!(area.x >= cap.x + cap.w / 2.0 - 0.01, "膠囊 {width}：標記超過一半");
            for text in ["", "中", "⏱15:30", "建置完成", "WWWWWWWWWWWW"] {
                let badge_left = area.x + area.w - l.badge_w(text);
                assert!(badge_left >= area.x - 0.01);
                for left in [31.0, 52.0, 66.0] {
                    for name in ["Ovelo", "工作站", "一二三四五六七八九十一二三四五六七八九十"] {
                        let c = l.caption_dip(left, text, name, true);
                        // 文字置中在範圍裡，超出範圍的部分會被切掉
                        let half = text_width(name).min(c.w) / 2.0;
                        let mid = c.x + c.w / 2.0;
                        assert!(mid - half >= cap.x + left - 0.01, "膠囊 {width}、標記 {text}：{name} 疊到點點");
                        assert!(mid + half <= badge_left + 0.01, "膠囊 {width}、標記 {text}：{name} 疊到標記");
                    }
                }
            }
            // 膠囊上的時間：最窄、四個模式、有短標記也放得下；預設寬度連計時器的標記也放得下
            for badge in if width == 160.0 { ["", "中"] } else { ["中", "⏱15:30"] } {
                assert!(text_width("12:59") <= l.caption_dip(66.0, badge, "12:59", true).w, "膠囊 {width}、標記 {badge}");
            }
            // 短標記出現或消失時，名稱不動
            for name in ["Ovelo", "一二三四五六七八九十"] {
                assert_eq!(l.caption_dip(31.0, "", name, true), l.caption_dip(31.0, "中", name, true));
            }
        }
    }

    #[test]
    fn slots_are_inside_panel_and_do_not_overlap() {
        let sizes = [Size { w: 168.0, h: 84.0 }, Size { w: 200.0, h: 60.0 }, Size { w: 120.0, h: 84.0 }];
        for dpi in [96, 144] {
            let l = Layout::compute(MON, dpi, &sizes, true, Size::default(), Geometry::default());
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
    fn cards_share_row_height_and_contain_their_module() {
        let sizes = [Size { w: 168.0, h: 84.0 }, Size { w: 380.0, h: 236.0 }, Size { w: 236.0, h: 92.0 }];
        let l = Layout::compute(MON, 96, &sizes, false, Size::default(), Geometry::default());
        assert_eq!(l.cards.len(), sizes.len());
        for (c, r) in l.cards.iter().zip(&l.slots) {
            assert_eq!(c.h, 236.0);
            assert_eq!(c.y, l.cards[0].y);
            assert_eq!((c.x, c.w), (r.x, r.w));
            assert!(r.y >= c.y && r.y + r.h <= c.y + c.h);
            assert_eq!(r.y, r.y.round());
        }
        let mut l = l;
        let others = (l.slots[1], l.slots[2]);
        l.fill_card(0);
        assert_eq!(l.slots[0], l.cards[0]);
        assert_eq!((l.slots[1], l.slots[2]), others);
    }

    #[test]
    fn panel_grows_to_fit_wide_content() {
        let narrow = Layout::compute(MON, 96, &[Size { w: 100.0, h: 50.0 }], false, Size::default(), Geometry::default());
        let wide = Layout::compute(MON, 96, &[Size { w: 400.0, h: 50.0 }, Size { w: 300.0, h: 50.0 }], false, Size::default(), Geometry::default());
        assert!(wide.win_w > narrow.win_w);
        let footer = Layout::compute(MON, 96, &[Size { w: 100.0, h: 50.0 }], true, Size::default(), Geometry::default());
        // 比較面板本身：模組很矮時視窗高度由卡片（RICH_ACTIVITY）決定，不一定變高
        assert!(footer.expanded.bottom > narrow.expanded.bottom);
    }

    #[test]
    fn rich_activity_always_fits_in_window() {
        // 模組很矮（或沒有模組）時，視窗也要放得下卡片，包含回彈邊距
        for sizes in [&[][..], &[Size { w: 100.0, h: 20.0 }][..], &[Size { w: 300.0, h: 200.0 }][..]] {
            for dpi in [96, 144, 192] {
                let l = Layout::compute(MON, dpi, sizes, false, Size::default(), Geometry::default());
                let r = l.rich_dip();
                assert!((r.w - RICH_ACTIVITY.w).abs() < 1.0 && (r.h - RICH_ACTIVITY.h).abs() < 1.0, "dpi {dpi}");
                assert!(l.rich.left >= 0.0 && l.rich.right <= l.surf_w as f32);
                assert!(l.rich.bottom <= l.surf_h as f32);
                assert!((l.rich.left + l.rich.right - l.collapsed.left - l.collapsed.right).abs() < 1.0, "置中");
            }
        }
    }

    #[test]
    fn room_keeps_window_size_but_panel_follows_page() {
        let big = [Size { w: 400.0, h: 120.0 }, Size { w: 300.0, h: 84.0 }];
        let small = [Size { w: 168.0, h: 84.0 }];
        let room = panel_size(&big, false);
        for dpi in [96, 144] {
            let a = Layout::compute(MON, dpi, &big, false, room, Geometry::default());
            let b = Layout::compute(MON, dpi, &small, false, room, Geometry::default());
            assert_eq!((a.win_w, a.win_h), (b.win_w, b.win_h), "切頁不改視窗大小");
            assert!(b.expanded.right - b.expanded.left < a.expanded.right - a.expanded.left);
            // 小頁面置中、在視窗內，可點擊範圍不超出面板太多
            assert!((b.expanded.left + b.expanded.right - a.expanded.left - a.expanded.right).abs() < 1.0);
            let hit = b.expanded_hit_rect();
            assert!(hit.right - hit.left < a.win_w);
            for (i, r) in b.slots.iter().enumerate() {
                assert!(r.x * b.scale >= b.expanded.left - 1.0 && (r.x + r.w) * b.scale <= b.expanded.right + 1.0, "slot {i}");
            }
        }
    }

    #[test]
    fn geometry_moves_and_resizes_capsule() {
        let wide = Geometry { width: 260.0, top: 0.0 };
        for dpi in [96, 144] {
            let d = Layout::compute(MON, dpi, &[], false, Size::default(), Geometry::default());
            let g = Layout::compute(MON, dpi, &[], false, Size::default(), wide);
            let s = g.scale;
            assert!(((g.collapsed.right - g.collapsed.left) / s - 260.0).abs() < 1.0);
            assert!(g.top_gap < d.top_gap);
            // 活動膠囊仍比收合寬
            assert!(g.activity.right - g.activity.left > g.collapsed.right - g.collapsed.left);
        }
    }

    #[test]
    fn dots_fit_left_of_brand() {
        let l = Layout::compute(MON, 96, &[], false, Size::default(), Geometry::default());
        let cap = l.collapsed_dip();
        let last = l.dot_dip(crate::config::MAX_PAGES - 1);
        // 品牌名約 40 DIP 寬、置中：最後一個點要在它左邊
        assert!(last.x + last.w < cap.x + cap.w / 2.0 - 22.0);
        assert!(l.dot_hit(1, l.dot_dip(1).x + 3.0, 10.0));
        assert!(!l.dot_hit(1, l.dot_dip(0).x + 3.0, 10.0));
    }

    #[test]
    fn empty_module_list_still_has_room_for_hint() {
        let l = Layout::compute(MON, 96, &[], false, Size::default(), Geometry::default());
        assert!(l.slots.is_empty());
        assert!(l.content.h > 0.0);
    }
}
