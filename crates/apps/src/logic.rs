//! 純邏輯：視窗順序合併、分頁、點擊位置判斷。不碰 Windows API，可以直接寫單元測試。

/// 一頁幾欄、幾列。
pub const COLS: usize = 4;
pub const ROWS: usize = 2;
pub const PER_PAGE: usize = COLS * ROWS;

pub const PAD: f32 = 8.0;
pub const TILE_W: f32 = 64.0;
pub const TILE_H: f32 = 56.0;
pub const GAP: f32 = 4.0;
/// 右側分頁欄寬度。
pub const PAGER_W: f32 = 24.0;

pub const GRID_W: f32 = COLS as f32 * TILE_W + (COLS as f32 - 1.0) * GAP;
pub const GRID_H: f32 = ROWS as f32 * TILE_H + (ROWS as f32 - 1.0) * GAP;
pub const WIDTH: f32 = PAD + GRID_W + GAP + PAGER_W + PAD;
pub const HEIGHT: f32 = PAD + GRID_H + PAD;

/// 依「上次的順序」合併這次列舉到的視窗，像工作列一樣：舊的保持原位、關掉的移除、新開的接在最後。
/// `old` 會被就地改成新順序；回傳順序或內容是否有改變。
pub fn merge_order<T, K: PartialEq + Copy>(
    old: &mut Vec<T>,
    found: &[K],
    key: impl Fn(&T) -> K,
    make: impl Fn(K) -> T,
) -> bool {
    let before = old.len();
    old.retain(|e| found.contains(&key(e)));
    let mut changed = old.len() != before;
    for &k in found {
        if !old.iter().any(|e| key(e) == k) {
            old.push(make(k));
            changed = true;
        }
    }
    changed
}

pub fn page_count(n: usize) -> usize {
    n.div_ceil(PER_PAGE).max(1)
}

/// 滾輪滾了 `notches` 格（往上為正）之後該在第幾頁，到頭就停。不到一格的先存在 `acc`。
pub fn wheel_page(acc: &mut f32, notches: f32, page: usize, pages: usize) -> usize {
    // 換方向時丟掉之前剩下的，反應才會跟手
    if *acc * notches < 0.0 {
        *acc = 0.0;
    }
    *acc += notches;
    let steps = acc.trunc();
    *acc -= steps;
    (page as i64 - steps as i64).clamp(0, pages as i64 - 1) as usize
}

/// 第 `i` 格（頁內）的位置。
pub fn tile_rect(i: usize) -> (f32, f32) {
    let (col, row) = (i % COLS, i / COLS);
    (PAD + col as f32 * (TILE_W + GAP), PAD + row as f32 * (TILE_H + GAP))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Tile(usize),
    PrevPage,
    NextPage,
    None,
}

/// 點擊位置對應到哪個東西。`Tile` 是頁內索引，呼叫端自己檢查有沒有超出實際數量。
pub fn hit(x: f32, y: f32, paged: bool) -> Hit {
    let pager_x = PAD + GRID_W + GAP;
    if paged && (pager_x..pager_x + PAGER_W).contains(&x) && (PAD..PAD + GRID_H).contains(&y) {
        return if y < PAD + GRID_H / 2.0 { Hit::PrevPage } else { Hit::NextPage };
    }
    for i in 0..PER_PAGE {
        let (tx, ty) = tile_rect(i);
        if x >= tx && x < tx + TILE_W && y >= ty && y < ty + TILE_H {
            return Hit::Tile(i);
        }
    }
    Hit::None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_turns_pages_and_stops_at_the_ends() {
        let mut acc = 0.0;
        assert_eq!(wheel_page(&mut acc, -1.0, 0, 3), 1, "往下是下一頁");
        assert_eq!(wheel_page(&mut acc, -1.0, 2, 3), 2, "最後一頁就停");
        assert_eq!(wheel_page(&mut acc, 1.0, 0, 3), 0, "第一頁就停");
        assert_eq!(wheel_page(&mut acc, -1.0, 0, 1), 0, "只有一頁");
        // 觸控板：累積到一格才翻
        assert_eq!(wheel_page(&mut acc, -0.5, 0, 3), 0);
        assert_eq!(wheel_page(&mut acc, -0.5, 0, 3), 1);
        // 滾一點又往回：不會因為之前剩下的而晚反應
        assert_eq!(wheel_page(&mut acc, -0.75, 1, 3), 1);
        assert_eq!(wheel_page(&mut acc, 1.0, 1, 3), 0);
    }

    fn merge(old: &mut Vec<u32>, found: &[u32]) -> bool {
        merge_order(old, found, |e| *e, |k| k)
    }

    #[test]
    fn merge_keeps_old_order_and_appends_new() {
        let mut v = vec![3, 1, 2];
        // 列舉順序是 Z 順序，會一直變；結果仍維持原本的順序
        assert!(!merge(&mut v, &[2, 3, 1]));
        assert_eq!(v, [3, 1, 2]);
        assert!(merge(&mut v, &[5, 2, 3]));
        assert_eq!(v, [3, 2, 5]);
        assert!(merge(&mut v, &[]));
        assert!(v.is_empty());
    }

    #[test]
    fn pages() {
        assert_eq!(page_count(0), 1);
        assert_eq!(page_count(8), 1);
        assert_eq!(page_count(9), 2);
        assert_eq!(page_count(17), 3);
    }

    #[test]
    fn hit_testing() {
        assert_eq!(hit(PAD + 1.0, PAD + 1.0, false), Hit::Tile(0));
        let (x, y) = tile_rect(5);
        assert_eq!(hit(x + 10.0, y + 10.0, false), Hit::Tile(5));
        // 格子之間的縫不算
        assert_eq!(hit(PAD + TILE_W + 1.0, PAD + 1.0, false), Hit::None);
        let px = PAD + GRID_W + GAP + 4.0;
        assert_eq!(hit(px, PAD + 2.0, true), Hit::PrevPage);
        assert_eq!(hit(px, PAD + GRID_H - 2.0, true), Hit::NextPage);
        assert_eq!(hit(px, PAD + 2.0, false), Hit::None);
    }
}
