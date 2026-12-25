//! 清單模組共用的列數與捲動位置。

/// 可以捲動的清單：放得下幾列、從第幾列開始看。
///
/// 設定檔的列數決定模組自己的高度；同一列有比較高的模組時，卡片會更高，這時多顯示幾列，不讓下面空著又要捲動。
/// 同一個模組可能同時在面板和副螢幕儀表板上，兩邊高度不同，所以捲動位置只存一份、用的時候才依當下的高度收進範圍，
/// 畫比較高的那一邊不會改到另一邊的位置。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ListView {
    rows: usize,
    shown: usize,
    first: usize,
    /// 觸控板會送小數格，累積到一整格才捲一列。
    wheel: f32,
}

impl ListView {
    pub fn new(rows: usize) -> Self {
        ListView { rows, shown: rows, first: 0, wheel: 0.0 }
    }

    /// 設定檔的列數（[`crate::Module::size`] 用這個算高度）。
    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn set_rows(&mut self, rows: usize) {
        self.rows = rows;
        self.shown = rows;
    }

    /// 在 [`crate::Module::set_height`] 裡呼叫：`space` 是放得下列的高度（扣掉標題與下緣），`row` 是一列的高度。
    pub fn fit(&mut self, space: f32, row: f32) {
        // 高度經過像素換算可能差一點點，少 0.5 DIP 以內仍算放得下
        self.shown = self.rows.max(((space + 0.5) / row).max(0.0) as usize);
    }

    /// 目前放得下幾列。
    pub fn capacity(&self) -> usize {
        self.shown
    }

    /// 第一列是清單的第幾項。
    pub fn first(&self, len: usize) -> usize {
        self.first.min(self.max_first(len))
    }

    /// 最多能捲到第幾項；0 就是全部放得下，不用捲軸。
    pub fn max_first(&self, len: usize) -> usize {
        len.saturating_sub(self.shown)
    }

    /// 目前畫出來幾列。
    pub fn visible(&self, len: usize) -> usize {
        len.min(self.shown)
    }

    /// 回到最上面。原本就在最上面時回傳 false。
    pub fn reset(&mut self) -> bool {
        self.wheel = 0.0;
        std::mem::take(&mut self.first) != 0
    }

    /// 清單變短後呼叫，免得之後又變長時跳到中間。
    pub fn clamp(&mut self, len: usize) {
        self.first = self.first.min(len.saturating_sub(self.rows));
    }

    /// 滾輪往下（`notches` < 0）看後面的，一格一列。位置有改變時回傳 true。
    pub fn wheel(&mut self, notches: f32, len: usize) -> bool {
        self.wheel += notches;
        let steps = self.wheel.trunc();
        self.wheel -= steps;
        let now = self.first(len);
        let next = (now as i64 - steps as i64).clamp(0, self.max_first(len) as i64) as usize;
        if steps != 0.0 {
            self.first = next;
        }
        next != now
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taller_card_shows_more_rows_but_never_fewer_than_configured() {
        let mut v = ListView::new(4);
        v.fit(4.0 * 30.0, 30.0);
        assert_eq!(v.capacity(), 4, "剛好是自己的高度");
        v.fit(4.0 * 30.0 - 0.3, 30.0);
        assert_eq!(v.capacity(), 4, "像素換算的誤差不少一列");
        v.fit(6.9 * 30.0, 30.0);
        assert_eq!(v.capacity(), 6, "放不下完整一列就不畫");
        v.fit(10.0, 30.0);
        assert_eq!(v.capacity(), 4);
        assert_eq!(v.rows(), 4, "模組自己的高度不變");
        assert_eq!((v.visible(3), v.max_first(3)), (3, 0));
    }

    #[test]
    fn wheel_moves_by_whole_notches_within_bounds() {
        let mut v = ListView::new(4);
        assert!(!v.wheel(-0.5, 10));
        assert!(v.wheel(-0.5, 10));
        assert_eq!(v.first(10), 1);
        assert!(v.wheel(-20.0, 10));
        assert_eq!(v.first(10), 6);
        assert!(!v.wheel(-1.0, 10), "到底了");
        assert!(v.reset() && !v.reset());
    }

    #[test]
    fn drawing_a_taller_copy_keeps_the_position_of_the_shorter_one() {
        // 儀表板 4 列、面板 8 列，同一個模組輪流畫
        let mut v = ListView::new(4);
        v.wheel(-6.0, 10);
        v.fit(8.0 * 30.0, 30.0);
        assert_eq!(v.first(10), 2, "比較高的一邊捲到底也不留空白");
        v.fit(4.0 * 30.0, 30.0);
        assert_eq!(v.first(10), 6);
        v.clamp(5);
        assert_eq!(v.first(10), 1);
    }
}
