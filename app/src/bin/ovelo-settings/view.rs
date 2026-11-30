//! 設定視窗的畫面：左側導覽（模式／瀏海／關於）與右側內容。
//!
//! 這是獨立程式、只在打開時執行，畫面也只在使用者操作或視窗大小改變時重畫，
//! 所以這裡可以直接組字串、建 brush，不必像面板的繪製路徑那樣零配置。
//!
//! 「模式」頁：
//! - 左邊是模式卡片，卡片裡的小膠囊是放在那個模式的模組，可以拖曳排序、拖到別的模式、拖出卡片移除。
//! - 右邊是支援的模組，拖進卡片就加入。
//! - 點卡片選取，下方可以改名稱、選顏色、刪除；「新增模式」最多 4 個。
//! - 每次修改都把所有 `[page.*]` 區段重新寫一次（`p1`、`p2`…，顯示名稱放在 `name`），
//!   其他設定與註解不動。

use ovelo_api::{Align, Canvas, Color, Rect, Size, TextStyle, Theme};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, w};

use crate::config::{self, CAPSULE_TOP, CAPSULE_WIDTH, Config, MAX_MODULES, MAX_PAGES};
use crate::edit;
use crate::modules;

const SIDEBAR: f32 = 220.0;
const PAD: f32 = 32.0;
const NAV_TOP: f32 = 76.0;
const NAV_H: f32 = 40.0;
/// 模式頁：右邊模組清單的寬度、卡片與小膠囊的大小。
const POOL_W: f32 = 280.0;
const CARD_H: f32 = 84.0;
const CARD_GAP: f32 = 10.0;
/// 小膠囊最寬多少；卡片太窄時依上限平均分配，4 個一定放得下。
const CHIP_W: f32 = 100.0;
const CHIP_H: f32 = 28.0;
const CHIP_GAP: f32 = 8.0;
const SWATCH: f32 = 24.0;
/// 移動超過這個距離（DIP）才算拖曳。
const DRAG_SLOP: f32 = 4.0;

/// 新模式依序使用的顏色。
const PALETTE: [u32; 8] = [0x34D399, 0x60A5FA, 0xF472B6, 0xFBBF24, 0xA78BFA, 0xF87171, 0x2DD4BF, 0xE5E7EB];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Modes,
    Capsule,
    About,
}

const PAGES: [(Page, &str, &str); 3] = [
    // Segoe Fluent Icons：BulletedList、TVMonitor、Info
    (Page::Modes, "模式", "\u{E8FD}"),
    (Page::Capsule, "瀏海", "\u{E7F4}"),
    (Page::About, "關於", "\u{E946}"),
];

/// 瀏海頁：主題（背景、卡片、文字、次要文字、邊框）；強調色另外選。
const THEMES: [(&str, [u32; 5]); 4] = [
    ("預設", [0x0E0E12, 0x1C1C22, 0xF4F4F6, 0x9A9AA6, 0x34343E]),
    ("純黑", [0x000000, 0x141416, 0xF4F4F6, 0x8E8E96, 0x2A2A2E]),
    ("石墨", [0x1A1B1E, 0x26282C, 0xEDEDF0, 0xA0A2A8, 0x3A3C42]),
    ("午夜藍", [0x0B1220, 0x16213A, 0xE8EEF8, 0x93A3BF, 0x2A3A5C]),
];
const THEME_KEYS: [&str; 5] = ["background", "surface", "text", "text_dim", "border"];
/// 瀏海頁的卡片：標題列高度、每一列高度。
const SEC_TITLE: f32 = 48.0;
const ROW: f32 = 44.0;

/// 輸入框正在編輯的東西。主程式用它判斷要不要重設輸入框的內容。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EditKey {
    /// 第幾個模式的名稱。
    ModeName(usize),
    /// 膠囊中間的文字。
    CapsuleLabel,
}

/// 瀏海頁上的一個控制項。
#[derive(Clone, Copy)]
enum Control {
    /// 「−」「＋」調整整數：區段、key、目前值、每次加減多少、範圍。
    Step { section: &'static str, key: &'static str, value: u32, step: u32, lo: u32, hi: u32 },
    Toggle { section: &'static str, key: &'static str, value: bool },
    /// 文字輸入框（由主程式擺 Windows 的輸入框）。
    Text,
    /// 只顯示文字說明。
    Note(&'static str),
    Themes,
    Accent,
}

/// 瀏海頁的版面：每張卡片的範圍、標題，以及每一列的（說明, 控制項, 控制項範圍）。
/// 一列：說明文字、控制項、控制項的範圍。
type Row = (&'static str, Control, Rect);

struct CapsuleLayout {
    /// 每張卡片：範圍、標題、各列。
    sections: Vec<(Rect, &'static str, Vec<Row>)>,
}

/// 拖曳的東西。
#[derive(Clone, Copy)]
enum Item {
    /// 從右邊「支援的模組」拖出來的。
    Pool(&'static str),
    /// 某個模式裡的第 `index` 個模組。
    Chip { page: usize, index: usize },
}

struct Drag {
    item: Item,
    from: (f32, f32),
    at: (f32, f32),
    moved: bool,
}

/// 寫回設定檔前的模式內容。
#[derive(Clone)]
struct Draft {
    label: String,
    color: u32,
    modules: Vec<String>,
}

/// 模式頁上每樣東西的位置（繪製與點擊共用同一份計算）。
struct ModesLayout {
    cards: Vec<Rect>,
    chips: Vec<Vec<Rect>>,
    add: Option<Rect>,
    pool: Vec<Rect>,
    /// 選取模式的編輯區：名稱輸入框、色票、刪除按鈕。
    name: Rect,
    swatches: [Rect; 8],
    delete: Option<Rect>,
    editor_top: f32,
}

pub struct View {
    cfg: Config,
    /// 設定檔讀寫的問題（顯示在畫面最下面，不阻擋操作）。
    errors: Vec<String>,
    page: Page,
    selected: usize,
    drag: Option<Drag>,
}

impl View {
    pub fn load() -> Self {
        let mut v = View { cfg: Config::default(), errors: Vec::new(), page: Page::Modes, selected: 0, drag: None };
        v.reload();
        v
    }

    fn reload(&mut self) {
        match config::load(&config::path()) {
            Ok((cfg, errors)) => {
                self.cfg = cfg;
                self.errors = errors;
            }
            Err(e) => self.errors = vec![e],
        }
        self.selected = self.selected.min(self.cfg.pages.len().saturating_sub(1));
    }

    pub fn theme(&self) -> Theme {
        self.cfg.theme
    }

    fn area(size: Size) -> Rect {
        Rect::new(SIDEBAR + PAD, 28.0, size.w - SIDEBAR - 2.0 * PAD, size.h - 56.0)
    }

    fn label(&self, i: usize) -> String {
        let p = &self.cfg.pages[i];
        match (&p.label, &p.name) {
            (Some(l), _) => l.clone(),
            (None, Some(n)) => n.clone(),
            (None, None) => "預設模式".to_owned(),
        }
    }

    fn color(&self, i: usize) -> u32 {
        self.cfg.pages[i].color.unwrap_or(self.cfg.theme.accent)
    }

    // ── 版面 ──────────────────────────────────────────────

    fn modes_layout(&self, area: Rect) -> ModesLayout {
        let left_w = area.w - POOL_W - 24.0;
        let mut y = area.y + 68.0;
        let mut cards = Vec::new();
        let mut chips = Vec::new();
        for page in &self.cfg.pages {
            let card = Rect::new(area.x, y, left_w, CARD_H);
            let n = MAX_MODULES as f32;
            let chip_w = ((card.w - 32.0 - CHIP_GAP * (n - 1.0)) / n).min(CHIP_W);
            let row: Vec<Rect> = (0..page.modules.len().min(MAX_MODULES))
                .map(|k| Rect::new(card.x + 16.0 + k as f32 * (chip_w + CHIP_GAP), card.y + 44.0, chip_w, CHIP_H))
                .collect();
            cards.push(card);
            chips.push(row);
            y += CARD_H + CARD_GAP;
        }
        let add = (self.cfg.pages.len() < MAX_PAGES).then(|| Rect::new(area.x, y, 132.0, 32.0));
        let editor_top = y + 48.0;
        let name = Rect::new(area.x, editor_top + 22.0, 220.0, 32.0);
        let swatches = std::array::from_fn(|k| Rect::new(area.x + k as f32 * (SWATCH + 10.0), editor_top + 66.0, SWATCH, SWATCH));
        let delete = (self.cfg.pages.len() > 1).then(|| Rect::new(area.x + 232.0, editor_top + 22.0, 120.0, 32.0));
        let px = area.x + area.w - POOL_W;
        let pool = (0..modules::INFO.len()).map(|k| Rect::new(px, area.y + 98.0 + k as f32 * 62.0, POOL_W, 54.0)).collect();
        ModesLayout { cards, chips, add, pool, name, swatches, delete, editor_top }
    }

    /// 輸入框的位置（DIP）、目前的內容與它在編輯什麼；這一頁沒有輸入框時是 None。
    /// 主程式用它擺 Windows 的輸入框。
    pub fn edit_box(&self, size: Size) -> Option<(Rect, String, EditKey)> {
        let area = Self::area(size);
        match self.page {
            Page::Modes if !self.cfg.pages.is_empty() => {
                let l = self.modes_layout(area);
                Some((l.name, self.label(self.selected), EditKey::ModeName(self.selected)))
            }
            Page::Capsule => {
                let l = self.capsule_layout(area);
                let r = l.sections.iter().flat_map(|(_, _, rows)| rows).find(|(_, c, _)| matches!(c, Control::Text))?.2;
                Some((r, self.cfg.capsule.label.clone(), EditKey::CapsuleLabel))
            }
            _ => None,
        }
    }

    /// 輸入框失去焦點或按 Enter：存下內容。回傳是否有改。
    pub fn commit_text(&mut self, key: EditKey, text: &str) -> bool {
        match key {
            EditKey::ModeName(page) => self.rename(page, text),
            EditKey::CapsuleLabel => {
                let text: String = text.trim().chars().take(20).collect();
                if text == self.cfg.capsule.label {
                    return false;
                }
                self.set_values(&[("capsule", "label", edit::quote(&text))]);
                true
            }
        }
    }

    // ── 繪製 ──────────────────────────────────────────────

    pub fn draw(&self, c: &mut Canvas) {
        let Size { w, h } = c.size();
        c.fill(Rect::new(0.0, 0.0, w, h), Color::Background, 0.0);
        self.draw_sidebar(c, h);
        let area = Self::area(c.size());
        match self.page {
            Page::Modes => self.draw_modes(c, area),
            Page::Capsule => self.draw_capsule(c, area),
            Page::About => self.draw_about(c, area),
        }
        if let Some(e) = self.errors.first() {
            c.text(e, Rect::new(area.x, h - 28.0, area.w, 20.0), TextStyle::Small, Color::Danger, Align::Leading);
        }
    }

    fn draw_sidebar(&self, c: &mut Canvas, h: f32) {
        c.fill(Rect::new(0.0, 0.0, SIDEBAR, h), Color::Surface, 0.0);
        c.text("Ovelo 設定", Rect::new(24.0, 26.0, SIDEBAR - 48.0, 28.0), TextStyle::Title, Color::Text, Align::Leading);
        for (i, (page, name, icon)) in PAGES.iter().enumerate() {
            let y = NAV_TOP + i as f32 * NAV_H;
            let selected = *page == self.page;
            if selected {
                c.fill(Rect::new(12.0, y, SIDEBAR - 24.0, NAV_H - 4.0), Color::Background, 8.0);
                c.fill(Rect::new(12.0, y + 10.0, 3.0, NAV_H - 24.0), Color::Accent, 1.5);
            }
            let color = if selected { Color::Text } else { Color::TextDim };
            c.text(icon, Rect::new(26.0, y, 24.0, NAV_H - 4.0), TextStyle::Icon, color, Align::Center);
            c.text(name, Rect::new(60.0, y, SIDEBAR - 80.0, NAV_H - 4.0), TextStyle::Body, color, Align::Leading);
        }
    }

    fn header(c: &mut Canvas, area: Rect, title: &str, desc: &str) {
        c.text(title, Rect::new(area.x, area.y, area.w, 28.0), TextStyle::Title, Color::Text, Align::Leading);
        c.text(desc, Rect::new(area.x, area.y + 32.0, area.w, 20.0), TextStyle::Small, Color::TextDim, Align::Leading);
    }

    fn draw_modes(&self, c: &mut Canvas, area: Rect) {
        Self::header(c, area, "模式", "點卡片選取並編輯。把右邊的模組拖進模式（每個模式最多 4 個）；拖動小膠囊可以排序、換模式，拖出卡片就移除。");
        let l = self.modes_layout(area);
        let dragging = self.drag.as_ref().filter(|d| d.moved);
        let target = dragging.and_then(|d| l.cards.iter().position(|r| r.contains(d.at.0, d.at.1)));

        for (i, card) in l.cards.iter().enumerate() {
            c.fill(*card, Color::Surface, 12.0);
            if i == self.selected || target == Some(i) {
                stroke_rgb(c, *card, self.cfg.theme.accent, 12.0, if target == Some(i) { 2.0 } else { 1.0 });
            }
            fill_rgb(c, Rect::new(card.x + 18.0, card.y + 17.0, 12.0, 12.0), self.color(i), 6.0);
            let label = self.label(i);
            c.text(&label, Rect::new(card.x + 40.0, card.y + 10.0, card.w - 110.0, 24.0), TextStyle::Label, Color::Text, Align::Leading);
            let modules = &self.cfg.pages[i].modules;
            let count = format!("{} / {MAX_MODULES}", modules.len());
            let full = modules.len() >= MAX_MODULES;
            c.text(&count, Rect::new(card.x + card.w - 76.0, card.y + 12.0, 60.0, 20.0), TextStyle::Small, if full { Color::Accent } else { Color::TextDim }, Align::Trailing);
            if modules.is_empty() {
                c.text("把模組拖到這裡", Rect::new(card.x + 18.0, card.y + 44.0, card.w - 36.0, CHIP_H), TextStyle::Small, Color::TextDim, Align::Leading);
            }
            for (k, id) in modules.iter().enumerate().take(MAX_MODULES) {
                let hidden = matches!(dragging.map(|d| d.item), Some(Item::Chip { page, index }) if page == i && index == k);
                if !hidden {
                    Self::chip(c, l.chips[i][k], display_name(id), Color::Background);
                }
            }
        }
        if let Some(add) = l.add {
            c.fill(add, Color::Surface, 8.0);
            c.text("＋ 新增模式", add, TextStyle::Body, Color::Text, Align::Center);
        }

        // 選取模式的編輯區（名稱輸入框是 Windows 的輸入框，由主程式擺在 l.name 的位置）
        if self.selected < self.cfg.pages.len() {
            let x = area.x;
            c.text("名稱與顏色", Rect::new(x, l.editor_top, 300.0, 20.0), TextStyle::Small, Color::TextDim, Align::Leading);
            c.fill(l.name, Color::Surface, 6.0);
            let current = self.color(self.selected);
            for (k, r) in l.swatches.iter().enumerate() {
                fill_rgb(c, *r, PALETTE[k], SWATCH / 2.0);
                if PALETTE[k] == current {
                    stroke_rgb(c, Rect::new(r.x - 3.0, r.y - 3.0, r.w + 6.0, r.h + 6.0), self.cfg.theme.text, (SWATCH + 6.0) / 2.0, 1.5);
                }
            }
            if let Some(d) = l.delete {
                c.fill(d, Color::Surface, 6.0);
                c.text("刪除這個模式", d, TextStyle::Body, Color::Danger, Align::Center);
            }
        }

        // 右邊：支援的模組
        let px = area.x + area.w - POOL_W;
        c.text("支援的模組", Rect::new(px, area.y + 68.0, POOL_W, 22.0), TextStyle::Label, Color::Text, Align::Leading);
        for (k, &(id, name, desc)) in modules::INFO.iter().enumerate() {
            let card = l.pool[k];
            c.fill(card, Color::Surface, 10.0);
            c.text(name, Rect::new(card.x + 16.0, card.y + 8.0, card.w - 90.0, 20.0), TextStyle::Label, Color::Text, Align::Leading);
            c.text(desc, Rect::new(card.x + 16.0, card.y + 29.0, card.w - 32.0, 18.0), TextStyle::Small, Color::TextDim, Align::Leading);
            if self.cfg.enabled.iter().any(|e| e == id) {
                c.text("使用中", Rect::new(card.x + card.w - 76.0, card.y + 8.0, 60.0, 20.0), TextStyle::Small, Color::Accent, Align::Trailing);
            }
        }

        // 拖曳中的東西跟著游標
        if let Some(d) = dragging {
            let id = match d.item {
                Item::Pool(id) => id,
                Item::Chip { page, index } => self.cfg.pages.get(page).and_then(|p| p.modules.get(index)).map_or("", |s| s.as_str()),
            };
            let r = Rect::new(d.at.0 - CHIP_W / 2.0, d.at.1 - CHIP_H / 2.0, CHIP_W, CHIP_H);
            Self::chip(c, r, display_name(id), Color::Accent);
        }
    }

    fn chip(c: &mut Canvas, r: Rect, name: &str, bg: Color) {
        c.fill(r, bg, CHIP_H / 2.0);
        let fg = if bg == Color::Accent { Color::Background } else { Color::Text };
        c.text(name, r, TextStyle::Small, fg, Align::Center);
    }

    fn capsule_layout(&self, area: Rect) -> CapsuleLayout {
        let cfg = &self.cfg;
        let col_w = (area.w - 24.0) / 2.0;
        let left = [
            (
                "收合時顯示什麼",
                vec![
                    ("中間的文字（留空就只有點點）", Control::Text),
                    ("模式點點", Control::Toggle { section: "capsule", key: "dots", value: cfg.capsule.dots }),
                ],
            ),
            (
                "大小與位置",
                vec![
                    (
                        "收合時的寬度",
                        Control::Step { section: "capsule", key: "width", value: cfg.capsule.width, step: 4, lo: CAPSULE_WIDTH.0, hi: CAPSULE_WIDTH.1 },
                    ),
                    (
                        "離螢幕上緣",
                        Control::Step { section: "capsule", key: "top", value: cfg.capsule.top, step: 2, lo: CAPSULE_TOP.0, hi: CAPSULE_TOP.1 },
                    ),
                    ("位置", Control::Note("主螢幕上緣置中")),
                ],
            ),
        ];
        let right = [
            (
                "展開／收合的時機",
                vec![
                    (
                        "滑鼠停留多久展開",
                        Control::Step { section: "general", key: "hover_delay_ms", value: cfg.hover_delay_ms, step: 20, lo: 0, hi: 2000 },
                    ),
                    (
                        "離開多久收合",
                        Control::Step { section: "general", key: "leave_delay_ms", value: cfg.leave_delay_ms, step: 20, lo: 0, hi: 2000 },
                    ),
                    ("有程式全螢幕時隱藏", Control::Toggle { section: "general", key: "hide_in_fullscreen", value: cfg.hide_in_fullscreen }),
                ],
            ),
            ("顏色與主題", vec![("主題", Control::Themes), ("強調色", Control::Accent)]),
        ];
        let mut sections = Vec::new();
        for (col, list) in [(0.0, &left[..]), (col_w + 24.0, &right[..])] {
            let mut y = area.y + 68.0;
            for (title, rows) in list {
                let mut out = Vec::new();
                let mut ry = y + SEC_TITLE;
                for (label, control) in rows {
                    // 主題要兩列（2×2 的主題按鈕）
                    let h = if matches!(control, Control::Themes) { 2.0 * ROW } else { ROW };
                    let x = area.x + col;
                    let r = match control {
                        Control::Step { .. } => Rect::new(x + col_w - 20.0 - 132.0, ry + 8.0, 132.0, 28.0),
                        Control::Toggle { .. } => Rect::new(x + col_w - 20.0 - 40.0, ry + 12.0, 40.0, 20.0),
                        Control::Text => Rect::new(x + col_w - 20.0 - 170.0, ry + 6.0, 170.0, 32.0),
                        Control::Note(_) => Rect::new(x + col_w - 20.0 - 170.0, ry, 170.0, ROW),
                        Control::Themes => Rect::new(x + 20.0, ry + 30.0, col_w - 40.0, h - 30.0),
                        Control::Accent => Rect::new(x + col_w - 20.0 - 8.0 * 26.0, ry + 12.0, 8.0 * 26.0, 20.0),
                    };
                    out.push((*label, *control, r));
                    ry += h;
                }
                let card = Rect::new(area.x + col, y, col_w, ry - y + 8.0);
                sections.push((card, *title, out));
                y = card.y + card.h + 16.0;
            }
        }
        CapsuleLayout { sections }
    }

    /// 主題按鈕（2×2）。
    fn theme_rects(r: Rect) -> [Rect; 4] {
        let w = (r.w - 10.0) / 2.0;
        std::array::from_fn(|k| Rect::new(r.x + (k % 2) as f32 * (w + 10.0), r.y + (k / 2) as f32 * 40.0, w, 32.0))
    }

    fn draw_capsule(&self, c: &mut Canvas, area: Rect) {
        Self::header(c, area, "瀏海", "膠囊收合與展開時的樣子。每改一項就存檔，Ovelo 會自動套用。");
        let l = self.capsule_layout(area);
        let t = self.cfg.theme;
        for (card, title, rows) in &l.sections {
            c.fill(*card, Color::Surface, 12.0);
            c.text(title, Rect::new(card.x + 20.0, card.y + 14.0, card.w - 40.0, 22.0), TextStyle::Label, Color::Text, Align::Leading);
            for (label, control, r) in rows {
                let row_y = match control {
                    Control::Step { .. } => r.y - 8.0,
                    Control::Toggle { .. } | Control::Accent => r.y - 12.0,
                    Control::Text => r.y - 6.0,
                    Control::Note(_) => r.y,
                    Control::Themes => r.y - 30.0,
                };
                let label_h = if matches!(control, Control::Themes) { 30.0 } else { ROW };
                c.text(label, Rect::new(card.x + 20.0, row_y, card.w - 40.0, label_h), TextStyle::Body, Color::Text, Align::Leading);
                match *control {
                    Control::Step { value, key, .. } => {
                        let minus = Rect::new(r.x, r.y, 28.0, 28.0);
                        let plus = Rect::new(r.x + r.w - 28.0, r.y, 28.0, 28.0);
                        c.fill(minus, Color::Background, 6.0);
                        c.fill(plus, Color::Background, 6.0);
                        c.text("−", minus, TextStyle::Body, Color::Text, Align::Center);
                        c.text("＋", plus, TextStyle::Body, Color::Text, Align::Center);
                        let unit = if key.ends_with("_ms") { " ms" } else { "" };
                        let text = format!("{value}{unit}");
                        c.text(&text, Rect::new(r.x + 28.0, r.y, r.w - 56.0, r.h), TextStyle::Body, Color::Text, Align::Center);
                    }
                    Control::Toggle { value, .. } => {
                        c.fill(*r, if value { Color::Accent } else { Color::Background }, r.h / 2.0);
                        let knob = r.h - 6.0;
                        let kx = if value { r.x + r.w - 3.0 - knob } else { r.x + 3.0 };
                        c.fill(Rect::new(kx, r.y + 3.0, knob, knob), if value { Color::Background } else { Color::TextDim }, knob / 2.0);
                    }
                    Control::Text => c.fill(*r, Color::Background, 6.0),
                    Control::Note(text) => c.text(text, *r, TextStyle::Small, Color::TextDim, Align::Trailing),
                    Control::Themes => {
                        for (k, b) in Self::theme_rects(*r).iter().enumerate() {
                            let (name, colors) = THEMES[k];
                            fill_rgb(c, *b, colors[0], 8.0);
                            let selected = colors[0] == t.background && colors[1] == t.surface;
                            stroke_rgb(c, *b, if selected { t.accent } else { colors[4] }, 8.0, if selected { 2.0 } else { 1.0 });
                            // 用主題自己的卡片色、文字色畫兩個小圓點，看得出整體感覺
                            fill_rgb(c, Rect::new(b.x + 12.0, b.y + 10.0, 12.0, 12.0), colors[1], 6.0);
                            fill_rgb(c, Rect::new(b.x + 28.0, b.y + 10.0, 12.0, 12.0), colors[2], 6.0);
                            c.text(name, Rect::new(b.x + 48.0, b.y, b.w - 56.0, b.h), TextStyle::Small, Color::Text, Align::Leading);
                        }
                    }
                    Control::Accent => {
                        for (k, color) in PALETTE.iter().enumerate() {
                            let s = Rect::new(r.x + k as f32 * 26.0, r.y, 20.0, 20.0);
                            fill_rgb(c, s, *color, 10.0);
                            if *color == t.accent {
                                stroke_rgb(c, Rect::new(s.x - 3.0, s.y - 3.0, 26.0, 26.0), t.text, 13.0, 1.5);
                            }
                        }
                    }
                }
            }
        }
    }

    fn click_capsule(&mut self, x: f32, y: f32, area: Rect) -> bool {
        let l = self.capsule_layout(area);
        let hit = l.sections.iter().flat_map(|(_, _, rows)| rows).find(|(_, _, r)| r.contains(x, y)).map(|(_, c, r)| (*c, *r));
        let Some((control, r)) = hit else { return false };
        match control {
            Control::Step { section, key, value, step, lo, hi } => {
                let next = if x < r.x + r.w / 2.0 { value.saturating_sub(step).max(lo) } else { (value + step).min(hi) };
                if next == value {
                    return false;
                }
                self.set_values(&[(section, key, next.to_string())]);
            }
            Control::Toggle { section, key, value } => {
                self.set_values(&[(section, key, (!value).to_string())]);
            }
            Control::Themes => {
                let Some(k) = Self::theme_rects(r).iter().position(|b| b.contains(x, y)) else { return false };
                let values: Vec<(&str, &str, String)> =
                    THEME_KEYS.iter().zip(THEMES[k].1).map(|(key, c)| ("appearance", *key, edit::quote(&format!("#{c:06X}")))).collect();
                self.set_values(&values);
            }
            Control::Accent => {
                let k = ((x - r.x) / 26.0).floor() as usize;
                let Some(color) = PALETTE.get(k) else { return false };
                self.set_values(&[("appearance", "accent", edit::quote(&format!("#{color:06X}")))]);
            }
            Control::Text | Control::Note(_) => return false,
        }
        true
    }

    fn draw_about(&self, c: &mut Canvas, area: Rect) {
        Self::header(c, area, "關於", "Ovelo：Windows 頂端的動態膠囊。");
        let y = area.y + 68.0;
        let version = concat!("版本 ", env!("CARGO_PKG_VERSION"));
        c.text(version, Rect::new(area.x, y, area.w, 20.0), TextStyle::Body, Color::Text, Align::Leading);
        let path = format!("設定檔：{}", config::path().display());
        c.text(&path, Rect::new(area.x, y + 28.0, area.w, 20.0), TextStyle::Small, Color::TextDim, Align::Leading);
        let b = Self::open_button(area);
        c.fill(b, Color::Surface, 8.0);
        c.text("用記事本開啟設定檔", b, TextStyle::Body, Color::Text, Align::Center);
    }

    fn open_button(area: Rect) -> Rect {
        Rect::new(area.x, area.y + 68.0 + 64.0, 180.0, 34.0)
    }

    // ── 滑鼠 ──────────────────────────────────────────────

    /// 按下：在模組（右邊清單或卡片裡的小膠囊）上就準備拖曳。回傳是否開始追蹤（主程式要 SetCapture）。
    pub fn mouse_down(&mut self, x: f32, y: f32, size: Size) -> bool {
        if self.page != Page::Modes {
            return false;
        }
        let l = self.modes_layout(Self::area(size));
        let item = l
            .pool
            .iter()
            .position(|r| r.contains(x, y))
            .map(|k| Item::Pool(modules::INFO[k].0))
            .or_else(|| {
                l.chips.iter().enumerate().find_map(|(page, row)| {
                    row.iter().position(|r| r.contains(x, y)).map(|index| Item::Chip { page, index })
                })
            });
        match item {
            Some(item) => {
                self.drag = Some(Drag { item, from: (x, y), at: (x, y), moved: false });
                true
            }
            None => false,
        }
    }

    /// 移動：拖曳中就更新位置。回傳是否需要重畫。
    pub fn mouse_move(&mut self, x: f32, y: f32) -> bool {
        let Some(d) = self.drag.as_mut() else { return false };
        if !d.moved && (x - d.from.0).abs() < DRAG_SLOP && (y - d.from.1).abs() < DRAG_SLOP {
            return false;
        }
        d.moved = true;
        d.at = (x, y);
        true
    }

    /// 放開：拖曳就放下，沒拖就當成點擊。回傳是否需要重畫。
    pub fn mouse_up(&mut self, x: f32, y: f32, size: Size) -> bool {
        match self.drag.take() {
            Some(d) if d.moved => {
                self.drop_item(d.item, x, y, size);
                true
            }
            _ => self.click(x, y, size),
        }
    }

    fn click(&mut self, x: f32, y: f32, size: Size) -> bool {
        if x < SIDEBAR {
            let i = ((y - NAV_TOP) / NAV_H).floor();
            if i >= 0.0 && (i as usize) < PAGES.len() {
                let page = PAGES[i as usize].0;
                if page != self.page {
                    self.page = page;
                    return true;
                }
            }
            return false;
        }
        let area = Self::area(size);
        match self.page {
            Page::About => {
                if Self::open_button(area).contains(x, y) {
                    let path = HSTRING::from(config::path().as_os_str());
                    unsafe {
                        ShellExecuteW(None, w!("open"), w!("notepad.exe"), &path, PCWSTR::null(), SW_SHOWNORMAL);
                    }
                }
                false
            }
            Page::Capsule => self.click_capsule(x, y, area),
            Page::Modes => self.click_modes(x, y, area),
        }
    }

    fn click_modes(&mut self, x: f32, y: f32, area: Rect) -> bool {
        let l = self.modes_layout(area);
        if let Some(i) = l.cards.iter().position(|r| r.contains(x, y)) {
            let changed = i != self.selected;
            self.selected = i;
            return changed;
        }
        if l.add.is_some_and(|r| r.contains(x, y)) {
            let mut drafts = self.drafts();
            let n = drafts.len();
            drafts.push(Draft { label: format!("模式 {}", n + 1), color: PALETTE[n % PALETTE.len()], modules: Vec::new() });
            self.selected = n;
            self.write_pages(&drafts);
            return true;
        }
        if let Some(k) = l.swatches.iter().position(|r| r.contains(x, y)) {
            let mut drafts = self.drafts();
            drafts[self.selected].color = PALETTE[k];
            self.write_pages(&drafts);
            return true;
        }
        if l.delete.is_some_and(|r| r.contains(x, y)) {
            let mut drafts = self.drafts();
            drafts.remove(self.selected);
            self.selected = self.selected.saturating_sub(1);
            self.write_pages(&drafts);
            return true;
        }
        false
    }

    /// 改模式名稱。空白或沒變就不寫。
    fn rename(&mut self, page: usize, text: &str) -> bool {
        let text = text.trim();
        if text.is_empty() || page >= self.cfg.pages.len() || text == self.label(page) {
            return false;
        }
        let mut drafts = self.drafts();
        drafts[page].label = text.to_owned();
        self.write_pages(&drafts);
        true
    }

    fn drop_item(&mut self, item: Item, x: f32, y: f32, size: Size) {
        let l = self.modes_layout(Self::area(size));
        let target = l.cards.iter().position(|r| r.contains(x, y));
        let mut drafts = self.drafts();
        let id: String = match item {
            Item::Pool(id) => id.to_owned(),
            Item::Chip { page, index } => {
                // 先從原本的模式拿掉；放到卡片外面就是移除
                let Some(id) = drafts.get_mut(page).filter(|d| index < d.modules.len()).map(|d| d.modules.remove(index)) else {
                    return;
                };
                id
            }
        };
        if let Some(t) = target {
            let list = &mut drafts[t].modules;
            list.retain(|m| *m != id);
            if list.len() >= MAX_MODULES {
                // 已經滿了：不加入（從別的模式拖來的也放回原處，不寫檔）
                self.errors = vec![format!("「{}」已經有 {MAX_MODULES} 個模組，先移除一個再加入", self.label(t))];
                return;
            }
            // 依游標位置插入：數有幾個小膠囊的中心在游標左邊
            let at = l.chips[t]
                .iter()
                .zip(&self.cfg.pages[t].modules)
                .filter(|(r, m)| **m != id && r.x + r.w / 2.0 < x)
                .count()
                .min(list.len());
            list.insert(at, id);
            self.selected = t;
        }
        self.write_pages(&drafts);
    }

    // ── 寫回設定檔 ────────────────────────────────────────

    fn drafts(&self) -> Vec<Draft> {
        (0..self.cfg.pages.len())
            .map(|i| Draft { label: self.label(i), color: self.color(i), modules: self.cfg.pages[i].modules.clone() })
            .collect()
    }

    /// 寫幾個單一值：(區段, key, 已寫好的 TOML 值)。只換掉那幾個值的文字，其他內容原樣保留。
    fn set_values(&mut self, values: &[(&str, &str, String)]) {
        self.errors.clear();
        let path = config::path();
        let mut src = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => {
                self.errors = vec![format!("讀不到設定檔：{e}")];
                return;
            }
        };
        for (section, key, text) in values {
            src = edit::set_raw(&src, section, key, text);
        }
        if let Err(e) = std::fs::write(&path, src) {
            self.errors = vec![format!("存不了設定檔：{e}")];
            return;
        }
        self.reload();
    }

    /// 把所有模式重新寫成 `[page.p1]`、`[page.p2]`…：先刪掉現有的 `[page.*]` 區段，再依序加在檔案最後。
    /// 其他設定與註解不動。寫完重新讀取，Ovelo 本體會靠檔案變更事件自己套用。
    fn write_pages(&mut self, drafts: &[Draft]) {
        self.errors.clear();
        let path = config::path();
        let mut src = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => {
                self.errors = vec![format!("讀不到設定檔：{e}")];
                return;
            }
        };
        for p in &self.cfg.pages {
            if let Some(name) = &p.name {
                src = edit::remove_section(&src, &format!("page.{name}"));
            }
        }
        for (i, d) in drafts.iter().enumerate() {
            let entries = [
                ("name", edit::quote(&d.label)),
                ("color", edit::quote(&format!("#{:06X}", d.color))),
                ("modules", edit::array_text(&d.modules)),
            ];
            src = edit::add_section(&src, &format!("page.p{}", i + 1), &entries);
        }
        if let Err(e) = std::fs::write(&path, src) {
            self.errors = vec![format!("存不了設定檔：{e}")];
            return;
        }
        self.reload();
    }
}

/// 模組的顯示名稱（設定檔裡打錯、不認得的 id 原樣顯示）。
fn display_name(id: &str) -> &str {
    modules::INFO.iter().find(|(i, _, _)| *i == id).map_or(id, |(_, name, _)| name)
}

fn rounded(c: &Canvas, r: Rect, radius: f32) -> D2D1_ROUNDED_RECT {
    let (ox, oy) = c.origin();
    let rect = D2D_RECT_F { left: ox + r.x, top: oy + r.y, right: ox + r.x + r.w, bottom: oy + r.y + r.h };
    D2D1_ROUNDED_RECT { rect, radiusX: radius, radiusY: radius }
}

/// 用任意顏色（0xRRGGBB）填圓角矩形。Canvas 只提供語意色，模式顏色與色票要自己建 brush。
fn fill_rgb(c: &mut Canvas, r: Rect, rgb: u32, radius: f32) {
    let rr = rounded(c, r, radius);
    unsafe {
        if let Ok(brush) = c.d2d().CreateSolidColorBrush(&ovelo_api::rgb(rgb), None) {
            c.d2d().FillRoundedRectangle(&rr, &brush);
        }
    }
}

/// 圓角矩形外框。
fn stroke_rgb(c: &mut Canvas, r: Rect, rgb: u32, radius: f32, width: f32) {
    let rr = rounded(c, Rect::new(r.x + width / 2.0, r.y + width / 2.0, r.w - width, r.h - width), radius);
    unsafe {
        if let Ok(brush) = c.d2d().CreateSolidColorBrush(&ovelo_api::rgb(rgb), None) {
            c.d2d().DrawRoundedRectangle(&rr, &brush, width, None);
        }
    }
}
