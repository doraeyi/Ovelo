//! 設定視窗的鍵盤操作：不用滑鼠也能做到每一件事。
//!
//! - Tab／Shift+Tab 在控制項之間移動。同一組（左邊的頁面、模式卡片、色票、主題、模組清單、一個鬧鐘的按鈕）
//!   只停一次，組裡面用方向鍵移動，不必按十幾次 Tab 才能通過。
//! - Enter／空白鍵等於用滑鼠點一下，直接走原本的點擊程式，所以兩種操作的結果一定相同。
//! - ← → 調整數值與選項。模式頁原本要拖曳的事：在模組清單按 Enter 加入或移出，
//!   在小膠囊上 Ctrl+← → 排序、Delete 移除。
//! - 用滑鼠點一下，焦點框就收起來；沒在用鍵盤的人看不到它。

use super::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Tab,
    BackTab,
    Left,
    Right,
    Up,
    Down,
    /// Enter 或空白鍵。
    Press,
    Delete,
    /// Ctrl+←／Ctrl+→。
    MoveLeft,
    MoveRight,
}

/// 按鍵之後主程式要做什麼。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Did {
    /// 沒有用到這個鍵（主程式可以拿去捲動）。
    Nothing,
    /// 焦點移動了：重畫、更新輸入框位置。
    Moved,
    /// 焦點移到輸入框：讓 Windows 的輸入框取得鍵盤。
    Edit,
    /// 設定或頁面變了，和點擊之後一樣處理。
    Changed,
}

/// 焦點可以停的東西。用「是什麼」而不是編號記住焦點，排版改變後才不會跳到別的地方。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Stop {
    Nav(usize),
    Card(usize),
    Chip(usize),
    Add,
    Name,
    Delete,
    Swatch(usize),
    Pool(usize),
    Tab(usize),
    /// 卡片頁的控制項：第幾張卡片、第幾列、那一列的第幾個按鈕。
    Row(usize, usize, usize),
    OpenConfig,
    Autostart,
}

/// ← → 在這個控制項上做什麼。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Arrows {
    /// 在同一組裡移動。
    Move,
    /// 按左半邊／右半邊（−／＋、上一個／下一個）。
    Adjust,
}

pub(super) struct Spot {
    stop: Stop,
    rect: Rect,
    radius: f32,
    /// 同一組只停一次 Tab；0 = 自己一組。
    group: usize,
    /// 這一組目前選取的那個：Tab 進來時停在它上面。
    current: bool,
    /// ↑↓ 一次移動幾個；0 = 不移動（拿去捲動頁面）。
    cols: usize,
    arrows: Arrows,
}

impl Spot {
    fn new(stop: Stop, rect: Rect, radius: f32) -> Self {
        Spot { stop, rect, radius, group: 0, current: false, cols: 0, arrows: Arrows::Move }
    }

    fn group(self, group: usize, current: bool, cols: usize) -> Self {
        Spot { group, current, cols, ..self }
    }
}

const NAV: usize = 1;
const CARDS: usize = 2;
const CHIPS: usize = 3;
const SWATCHES: usize = 4;
const POOL: usize = 5;
const TABS: usize = 6;
/// 卡片頁的每一列各自一組：這個數字加上列的流水號。
const ROWS: usize = 100;

impl View {
    /// 這一頁所有可以操作的東西，依 Tab 的順序。
    pub(super) fn spots(&self, size: Size) -> Vec<Spot> {
        let area = Self::area(size);
        let mut out: Vec<Spot> = PAGES
            .iter()
            .enumerate()
            .map(|(i, (page, _, _))| {
                let r = Rect::new(12.0, NAV_TOP + i as f32 * NAV_H, SIDEBAR - 24.0, NAV_H - 4.0);
                Spot::new(Stop::Nav(i), r, 8.0).group(NAV, *page == self.page, 1)
            })
            .collect();
        match self.page {
            Page::Modes => {
                let l = self.modes_layout(area);
                out.extend(l.cards.iter().enumerate().map(|(i, r)| Spot::new(Stop::Card(i), *r, 12.0).group(CARDS, i == self.selected, 1)));
                if let Some(chips) = l.chips.get(self.selected) {
                    out.extend(chips.iter().enumerate().map(|(k, r)| Spot::new(Stop::Chip(k), *r, r.h / 2.0).group(CHIPS, false, 0)));
                }
                out.extend(l.add.map(|r| Spot::new(Stop::Add, r, 8.0)));
                if self.selected < self.cfg.pages.len() {
                    out.push(Spot::new(Stop::Name, l.name, 6.0));
                    out.extend(l.delete.map(|r| Spot::new(Stop::Delete, r, 6.0)));
                    let now = self.color(self.selected);
                    out.extend(
                        l.swatches.iter().enumerate().map(|(k, r)| Spot::new(Stop::Swatch(k), *r, r.h / 2.0).group(SWATCHES, PALETTE[k] == now, 0)),
                    );
                }
                out.extend(l.pool.iter().enumerate().map(|(k, r)| Spot::new(Stop::Pool(k), *r, 10.0).group(POOL, false, 2)));
            }
            Page::Preview => {
                let tabs = self.tab_rects(area);
                out.extend(tabs.iter().enumerate().map(|(i, r)| Spot::new(Stop::Tab(i), *r, 8.0).group(TABS, i == self.selected, 0)));
            }
            Page::Capsule => self.card_spots(&self.capsule_layout(area), &mut out),
            Page::Options => self.card_spots(&self.options_layout(area), &mut out),
            Page::About => {
                out.push(Spot::new(Stop::OpenConfig, Self::open_button(area), 8.0));
                out.push(Spot::new(Stop::Autostart, Self::autostart_rect(area), 10.0));
            }
        }
        out
    }

    fn card_spots(&self, l: &CapsuleLayout, out: &mut Vec<Spot>) {
        let t = self.cfg.theme;
        let mut group = ROWS;
        for (s, (_, _, rows)) in l.sections.iter().enumerate() {
            for (n, (_, control, r)) in rows.iter().enumerate() {
                group += 1;
                let at = |k: usize| Stop::Row(s, n, k);
                match *control {
                    Control::Step { .. } | Control::Choice { .. } | Control::DashMode { .. } => {
                        out.push(Spot { arrows: Arrows::Adjust, ..Spot::new(at(0), *r, 6.0) });
                    }
                    Control::Toggle { .. } => out.push(Spot::new(at(0), *r, r.h / 2.0)),
                    Control::Text => out.push(Spot::new(Stop::Name, *r, 6.0)),
                    Control::ClaudeLink { .. } => out.push(Spot::new(at(0), *r, 8.0)),
                    Control::Themes => out.extend(Self::theme_rects(*r).iter().enumerate().map(|(k, b)| {
                        let c = THEMES[k].1;
                        Spot::new(at(k), *b, 8.0).group(group, c[0] == t.background && c[1] == t.surface, 2)
                    })),
                    Control::Accent => out.extend(PALETTE.iter().enumerate().map(|(k, c)| {
                        let b = Rect::new(r.x + k as f32 * 26.0, r.y, 20.0, 20.0);
                        Spot::new(at(k), b, 10.0).group(group, *c == t.accent, 0)
                    })),
                    Control::Alarm { slot, count, .. } if slot >= count => {
                        let x = alarm_cell(3);
                        out.push(Spot::new(at(0), Rect::new(r.x + x, r.y, r.w - x, 28.0), 6.0));
                    }
                    Control::Alarm { .. } => out.extend([0, 2, 3, 5, 6].into_iter().enumerate().map(|(k, cell)| {
                        Spot::new(at(k), Rect::new(r.x + alarm_cell(cell), r.y, 28.0, 28.0), 6.0).group(group, false, 0)
                    })),
                }
            }
        }
    }

    /// 焦點現在在第幾個。原本的東西不見了（例如刪掉了）就停在同一個位置的下一個。
    fn focus_index(&self, spots: &[Spot]) -> Option<usize> {
        let (stop, at) = self.focus?;
        spots.iter().position(|s| s.stop == stop).or_else(|| spots.len().checked_sub(1).map(|last| at.min(last)))
    }

    fn set_focus(&mut self, i: usize, size: Size) -> Did {
        let spots = self.spots(size);
        self.focus = Some((spots[i].stop, i));
        self.show_focus(size);
        if spots[i].stop == Stop::Name { Did::Edit } else { Did::Moved }
    }

    /// 使用者直接點進輸入框再按 Tab：從輸入框開始移動。
    pub fn focus_edit(&mut self) {
        self.focus = Some((Stop::Name, 0));
    }

    /// 改用滑鼠：收起焦點框。回傳是否需要重畫。
    pub fn clear_focus(&mut self) -> bool {
        self.focus.take().is_some()
    }

    /// 會捲動的頁面：把焦點捲進看得到的範圍。
    fn show_focus(&mut self, size: Size) {
        if !matches!(self.page, Page::Options | Page::Capsule) {
            return;
        }
        let spots = self.spots(size);
        let Some(i) = self.focus_index(&spots) else { return };
        if matches!(spots[i].stop, Stop::Nav(_)) {
            return;
        }
        let (r, (top, bottom)) = (spots[i].rect, Self::scroll_range(Self::area(size)));
        // 多留一點，看得到那一列的說明
        let (over, under) = (top + 40.0 - r.y, r.y + r.h + 24.0 - bottom);
        if over > 0.0 {
            self.wheel(over / 60.0, size);
        } else if under > 0.0 {
            self.wheel(-under / 60.0, size);
        }
    }

    pub fn key(&mut self, key: Key, size: Size) -> Did {
        let spots = self.spots(size);
        if spots.is_empty() || self.drag.is_some() {
            return Did::Nothing;
        }
        let Some(i) = self.focus_index(&spots) else {
            return match key {
                Key::Tab => self.set_focus(enter(&spots, 0), size),
                Key::BackTab => self.set_focus(enter(&spots, spots.len() - 1), size),
                _ => Did::Nothing,
            };
        };
        let s = &spots[i];
        match key {
            Key::Tab | Key::BackTab => self.set_focus(next_group(&spots, i, key == Key::Tab), size),
            Key::Left | Key::Right if s.arrows == Arrows::Adjust => {
                let x = if key == Key::Left { s.rect.x + 2.0 } else { s.rect.x + s.rect.w - 2.0 };
                self.press(i, x, size)
            }
            Key::Left => self.step(&spots, i, -1, size),
            Key::Right => self.step(&spots, i, 1, size),
            Key::Up | Key::Down if s.cols > 0 => self.step(&spots, i, if key == Key::Up { -(s.cols as isize) } else { s.cols as isize }, size),
            Key::Up | Key::Down => Did::Nothing,
            Key::Press => match s.stop {
                Stop::Name => Did::Edit,
                Stop::Pool(k) => self.toggle_module(k),
                Stop::Chip(_) => Did::Nothing,
                // 數值只用 ← → 調整：Enter 沒有明確的方向
                _ if s.arrows == Arrows::Adjust => Did::Nothing,
                _ => self.press(i, s.rect.x + s.rect.w / 2.0, size),
            },
            Key::Delete => match s.stop {
                Stop::Chip(k) => self.edit_chips(|list| {
                    list.remove(k);
                }),
                _ => Did::Nothing,
            },
            Key::MoveLeft | Key::MoveRight => {
                let Stop::Chip(k) = s.stop else { return Did::Nothing };
                let count = spots.iter().filter(|s| matches!(s.stop, Stop::Chip(_))).count();
                let to = if key == Key::MoveLeft { k.checked_sub(1) } else { Some(k + 1).filter(|t| *t < count) };
                let Some(to) = to else { return Did::Moved };
                self.focus = Some((Stop::Chip(to), if to > k { i + 1 } else { i - 1 }));
                self.edit_chips(|list| list.swap(k, to))
            }
        }
    }

    /// 在同一組裡移動；到頭就停住。
    fn step(&mut self, spots: &[Spot], i: usize, by: isize, size: Size) -> Did {
        let g = spots[i].group;
        match i.checked_add_signed(by) {
            Some(j) if g != 0 && spots.get(j).is_some_and(|s| s.group == g) => self.set_focus(j, size),
            _ => Did::Moved,
        }
    }

    /// 等於用滑鼠點焦點上的東西。先確定它捲進畫面裡：看不到的地方不接受點擊。
    fn press(&mut self, i: usize, x: f32, size: Size) -> Did {
        self.show_focus(size);
        let r = self.spots(size)[i].rect;
        // 沒有東西要改（例如已經是最小值）也算用到了這個鍵，不要拿去捲動
        if self.click(x, r.y + r.h / 2.0, size) { Did::Changed } else { Did::Moved }
    }

    /// 模組清單上按 Enter 或點一下：不在選取的模式裡就加到最後，已經在裡面就移出。
    pub(super) fn toggle_module(&mut self, k: usize) -> Did {
        let Some(id) = self.pool_ids().get(k).copied() else { return Did::Nothing };
        let Some(page) = self.cfg.pages.get(self.selected) else { return Did::Nothing };
        let inside = page.modules.iter().any(|m| m == id);
        if !inside && page.modules.len() >= MAX_MODULES {
            self.errors = vec![self.full_message(self.selected)];
            return Did::Changed;
        }
        self.edit_chips(|list| if inside { list.retain(|m| m != id) } else { list.push(id.to_owned()) })
    }

    /// 改選取的模式裡有哪些模組，然後存檔。
    fn edit_chips(&mut self, change: impl FnOnce(&mut Vec<String>)) -> Did {
        let mut drafts = self.drafts();
        change(&mut drafts[self.selected].modules);
        self.write_pages(&drafts);
        Did::Changed
    }

    /// 焦點在只有鍵盤才有的操作上時，畫面最下面的一行說明。
    pub(super) fn key_hint(&self) -> Option<&'static str> {
        match self.focus?.0 {
            Stop::Pool(_) => Some("Enter：加入選取的模式，已經在裡面就移出"),
            Stop::Chip(_) => Some("Delete：移除　Ctrl+← →：調整順序"),
            _ => None,
        }
    }

    pub(super) fn draw_focus(&self, c: &mut Canvas) {
        if self.focus.is_none() {
            return;
        }
        let size = c.size();
        let spots = self.spots(size);
        let Some(i) = self.focus_index(&spots) else { return };
        let s = &spots[i];
        let area = Self::area(size);
        let (top, bottom) = Self::scroll_range(area);
        let clipped = matches!(s.stop, Stop::Row(..)) || (self.page == Page::Capsule && s.stop == Stop::Name);
        let clip = if clipped { D2D_RECT_F { left: area.x - 8.0, top, right: area.x + area.w + 8.0, bottom } } else { D2D_RECT_F { left: 0.0, top: 0.0, right: size.w, bottom: size.h } };
        // 色票選取時已經有一圈，焦點框畫在它外面才分得出來
        let swatch = matches!(s.stop, Stop::Swatch(_)) || (s.radius == 10.0 && s.rect.w == 20.0);
        let gap = if swatch { 5.0 } else { 4.0 };
        let r = Rect::new(s.rect.x - gap, s.rect.y - gap, s.rect.w + 2.0 * gap, s.rect.h + 2.0 * gap);
        unsafe { c.d2d().PushAxisAlignedClip(&clip, windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_ALIASED) };
        stroke_rgb(c, r, self.cfg.theme.text, s.radius + gap, 2.0);
        unsafe { c.d2d().PopAxisAlignedClip() };
    }
}

/// 從別的地方進到 `i` 所在的那一組：停在選取的那個，沒有選取的就停在第一個。
fn enter(spots: &[Spot], i: usize) -> usize {
    let g = spots[i].group;
    if g == 0 {
        return i;
    }
    let same = |s: &Spot| s.group == g;
    spots.iter().position(|s| same(s) && s.current).or_else(|| spots.iter().position(same)).unwrap_or(i)
}

/// 往前或往後到下一組，到頭就繞回另一端。
fn next_group(spots: &[Spot], i: usize, forward: bool) -> usize {
    let (n, g) = (spots.len(), spots[i].group);
    let mut j = i;
    for _ in 0..n {
        j = if forward { (j + 1) % n } else { (j + n - 1) % n };
        if g == 0 || spots[j].group != g {
            return enter(spots, j);
        }
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 測試只移動焦點，不按 Enter／←→ 調整：那會寫進這台電腦真正的設定檔。
    fn view(page: Page) -> View {
        let mut v = View::load();
        let text = "[page.a]\nmodules = [\"clock\", \"timer\", \"memo\"]\n[page.b]\nmodules = [\"media\"]\n[module.alarm]\ntimes = [\"07:30\"]\n";
        v.cfg = config::from_table(&ovelo_api::config::parse(text).unwrap()).0;
        (v.page, v.selected, v.scroll) = (page, 0, 0.0);
        v
    }

    const PAGES_ALL: [Page; 5] = [Page::Modes, Page::Preview, Page::Options, Page::Capsule, Page::About];
    const SMALL: Size = Size { w: crate::MIN_WIDTH - 16.0, h: crate::MIN_HEIGHT - 40.0 };

    /// 用滿了的模式測：不會寫進這台電腦的設定檔。
    #[test]
    fn clicking_a_module_when_the_mode_is_full_says_why() {
        let size = Size { w: 1000.0, h: 680.0 };
        let mut v = view(Page::Modes);
        v.cfg.pages[0].modules = ["clock", "timer", "memo", "alarm"].map(Into::into).into();
        let k = v.pool_ids().iter().position(|id| *id == "media").unwrap();
        let r = v.modes_layout(View::area(size)).pool[k];
        let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        assert!(v.mouse_down(x, y, size), "按下時準備拖曳");
        assert!(v.mouse_up(x, y, size), "沒有拖就放開：當成點一下");
        assert_eq!(v.cfg.pages[0].modules.len(), 4);
        assert!(v.errors[0].contains("已經有 4 個模組"), "{:?}", v.errors);
    }

    #[test]
    fn keyboard_reaches_everything_and_keeps_it_on_screen() {
        for page in PAGES_ALL {
            for size in [Size { w: 1000.0, h: 680.0 }, SMALL] {
                let mut v = view(page);
                let all: Vec<Stop> = v.spots(size).iter().map(|s| s.stop).collect();
                let mut seen = Vec::new();
                v.key(Key::Tab, size);
                let first = v.focus.unwrap().0;
                for _ in 0..all.len() {
                    // 走到這一組的最前面，再一路往右（往下）
                    let spots = v.spots(size);
                    let i = v.focus_index(&spots).unwrap();
                    if let Some(first) = spots.iter().position(|s| s.group != 0 && s.group == spots[i].group) {
                        v.set_focus(first, size);
                    }
                    loop {
                        let (stop, i) = v.focus.unwrap();
                        seen.push(stop);
                        let spots = v.spots(size);
                        let (r, area) = (spots[i].rect, View::area(size));
                        if !matches!(stop, Stop::Nav(_)) && matches!(page, Page::Options | Page::Capsule) {
                            let (top, bottom) = View::scroll_range(area);
                            assert!(r.y >= top && r.y + r.h <= bottom, "{page:?} {stop:?} 在畫面外");
                        }
                        if spots[i].arrows == Arrows::Adjust || v.step(&spots, i, 1, size) == Did::Moved && v.focus.unwrap().0 == stop {
                            break;
                        }
                    }
                    v.key(Key::Tab, size);
                    if v.focus.unwrap().0 == first {
                        break;
                    }
                }
                for s in &all {
                    assert!(seen.contains(s), "{page:?}：鍵盤到不了 {s:?}");
                }
                let mut once = all.clone();
                once.dedup();
                assert_eq!(once.len(), all.len(), "{page:?}：有重複的焦點");
            }
        }
    }

    #[test]
    fn tab_and_shift_tab_are_opposites() {
        for page in PAGES_ALL {
            let mut v = view(page);
            v.key(Key::Tab, SMALL);
            for _ in 0..60 {
                let before = v.focus.unwrap().0;
                v.key(Key::Tab, SMALL);
                v.key(Key::BackTab, SMALL);
                assert_eq!(v.focus.unwrap().0, before, "{page:?}");
                v.key(Key::Tab, SMALL);
            }
        }
    }

    #[test]
    fn a_group_is_entered_at_the_selected_item() {
        let mut v = view(Page::Modes);
        v.selected = 1;
        v.key(Key::Tab, SMALL);
        assert_eq!(v.focus.unwrap().0, Stop::Nav(0), "目前的頁面");
        v.key(Key::Tab, SMALL);
        assert_eq!(v.focus.unwrap().0, Stop::Card(1), "選取的模式");
        assert!(v.clear_focus() && !v.clear_focus());
        assert_eq!(v.key(Key::Down, SMALL), Did::Nothing, "沒有焦點時方向鍵留給捲動");
    }

    #[test]
    fn focus_survives_a_removed_item() {
        let mut v = view(Page::Modes);
        let spots = v.spots(SMALL);
        let i = spots.iter().position(|s| s.stop == Stop::Chip(2)).unwrap();
        v.focus = Some((Stop::Chip(2), i));
        v.cfg.pages[0].modules.pop();
        let spots = v.spots(SMALL);
        assert!(v.focus_index(&spots).is_some_and(|k| spots[k].stop == Stop::Add), "停在後面那一個");
    }
}
