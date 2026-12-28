//! 設定視窗的畫面：左側導覽（模式／瀏海／關於）與右側內容。
//!
//! 這是獨立程式、只在打開時執行，畫面也只在使用者操作或視窗大小改變時重畫，
//! 所以這裡可以直接組字串、建 brush，不必像面板的繪製路徑那樣零配置。
//!
//! 「模式」頁：
//! - 左邊是模式卡片，卡片裡的小膠囊是放在那個模式的模組，可以拖曳排序、拖到別的模式、拖出卡片移除。
//! - 右邊是支援的模組，點一下加入選取的模式（已經在裡面就移出），也可以拖進卡片。
//! - 點卡片選取，下方可以改名稱、選顏色、刪除；「新增模式」最多 4 個。
//! - 每次修改都把所有 `[page.*]` 區段重新寫一次（`p1`、`p2`…，顯示名稱放在 `name`），
//!   其他設定與註解不動。

mod focus;

pub use focus::{Did, Key};

use ovelo_api::{Align, Canvas, Color, Rect, Size, TextStyle, Theme};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, w};

use crate::config::{self, CAPSULE_MONITOR, CAPSULE_TOP, CAPSULE_WIDTH, Config, DASHBOARD_MONITOR, MAX_MODULES, MAX_PAGES};
use crate::edit;
use crate::modules;

const SIDEBAR: f32 = 220.0;
const PAD: f32 = 32.0;
/// 內容最寬多少。視窗最大化時再寬下去，選項的文字和右邊的開關離太遠，會對不上是哪一列。
const MAX_CONTENT: f32 = 960.0;
const NAV_TOP: f32 = 76.0;
const NAV_H: f32 = 40.0;
/// 模式頁：右邊模組清單的寬度、卡片與小膠囊的大小。
const POOL_W: f32 = 280.0;
/// 右邊模組清單每一格的高度與間距。
const POOL_H: f32 = 40.0;
const POOL_GAP: f32 = 8.0;
/// 模組很多時每列最少佔多高（格子加間距）。
const POOL_MIN_PITCH: f32 = 26.0;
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page {
    Modes,
    Preview,
    Options,
    Capsule,
    About,
}

const PAGES: [(Page, &str, &str); 5] = [
    // Segoe Fluent Icons：BulletedList、View、Equalizer、TVMonitor、Info
    (Page::Modes, "模式", "\u{E8FD}"),
    (Page::Preview, "預覽", "\u{E890}"),
    (Page::Options, "模組選項", "\u{E9E9}"),
    (Page::Capsule, "瀏海", "\u{E7F4}"),
    (Page::About, "關於", "\u{E946}"),
];

/// 全域快捷鍵的選項：（設定檔的值, 顯示文字）。設定檔填了別的組合時照樣顯示，切換時從第一個開始。
const HOTKEYS: [(&str, &str); 5] = [
    ("Ctrl+Alt+O", "Ctrl+Alt+O"),
    ("Ctrl+Alt+Space", "Ctrl+Alt+Space"),
    ("Win+Alt+O", "Win+Alt+O"),
    ("Alt+`", "Alt+`"),
    ("", "不使用"),
];

/// 一個模組選項的種類與預設值（要和 config.rs 的預設設定檔、模組自己的預設一致）。
#[derive(Clone, Copy)]
enum Opt {
    Bool(bool),
    /// 預設、最小、最大、每次加減。
    Int(u32, u32, u32, u32),
    /// 鬧鐘的時間清單（`times = ["07:30", …]`）：每個鬧鐘一列，最後多一列「新增」。
    Alarms,
}

/// 鬧鐘控制項分成 7 格：時 −、時、時 ＋、分 −、分、分 ＋、刪除。
const ALARM_W: f32 = 7.0 * 28.0 + 2.0 * ALARM_GAP;
/// 小時、分鐘、刪除之間的空隙：不留的話，小時的「＋」和分鐘的「−」會黏成一塊。
const ALARM_GAP: f32 = 8.0;
const ALARM_LABELS: [&str; ovelo_alarm::logic::MAX_ALARMS] = ["鬧鐘 1", "鬧鐘 2", "鬧鐘 3", "鬧鐘 4"];
/// 每按一下分鐘 ± 多少。
const ALARM_MINUTE_STEP: u16 = 5;

/// 「模組選項」頁：各模組可以調的選項（key, 顯示名稱, 種類）。完整說明取自預設設定檔的註解，顯示在提示裡。
/// 一個模組的選項：（模組 id, [（key, 顯示名稱, 種類）]）。
type ModuleOptions = (&'static str, &'static [(&'static str, &'static str, Opt)]);

const MODULE_OPTIONS: &[ModuleOptions] = &[
    ("clock", &[("hour12", "12 小時制", Opt::Bool(false)), ("show_date", "顯示日期與星期", Opt::Bool(true))]),
    ("media", &[("announce", "換歌時顯示即時活動", Opt::Bool(true)), ("show_volume", "顯示音量條", Opt::Bool(true))]),
    ("lyrics", &[("show_next", "顯示下一行歌詞", Opt::Bool(true)), ("video", "影片背景（擷取播放器畫面）", Opt::Bool(false))]),
    (
        "notifications",
        &[
            ("rows", "至少顯示幾則", Opt::Int(4, 1, 6, 1)),
            ("announce", "外部程式的通知顯示即時活動", Opt::Bool(true)),
            ("line", "LINE 新訊息提示", Opt::Bool(true)),
        ],
    ),
    ("memo", &[("rows", "至少顯示幾項", Opt::Int(4, 2, 8, 1))]),
    ("clipboard", &[("rows", "至少顯示幾則", Opt::Int(5, 2, 8, 1)), ("persist", "加密存到磁碟", Opt::Bool(false))]),
    ("shelf", &[("rows", "至少顯示幾個", Opt::Int(4, 2, 6, 1))]),
    ("resume", &[("cue", "通話結束、解鎖後提醒", Opt::Bool(true)), ("rows", "至少顯示幾個", Opt::Int(4, 2, 6, 1))]),
    ("outlook", &[("rows", "至少顯示幾個會議", Opt::Int(3, 1, 5, 1))]),
    (
        "bluetooth",
        &[
            ("notify", "連線／中斷／低電量提示", Opt::Bool(true)),
            ("low_battery", "低電量提醒（%）", Opt::Int(20, 0, 100, 5)),
            ("card", "AirPods 用卡片顯示電量", Opt::Bool(true)),
            ("airpods", "AirPods 左右耳與充電盒電量", Opt::Bool(true)),
            ("auto_connect", "打開充電盒就自動連線", Opt::Bool(true)),
            ("ear_detection", "入耳偵測（拿下自動暫停）", Opt::Bool(false)),
            ("low_latency", "低延遲（較耗電）", Opt::Bool(false)),
        ],
    ),
    (
        "claude",
        &[("alerts", "用量快滿時提醒", Opt::Bool(true)), ("probe", "主動查詢用量（會花少量額度）", Opt::Bool(false))],
    ),
    ("apps", &[("show_titles", "顯示視窗標題", Opt::Bool(true))]),
    ("ime", &[("badge", "顯示「中」「英」標記", Opt::Bool(true))]),
    ("timer", &[("announce", "時間到時提醒", Opt::Bool(true)), ("sound", "時間到時播放音效", Opt::Bool(true))]),
    ("alarm", &[("sound", "響的時候播放音效", Opt::Bool(true)), ("times", "", Opt::Alarms)]),
    ("privacy", &[("badge", "膠囊亮麥克風／鏡頭圖示", Opt::Bool(true)), ("announce", "開始使用時顯示是哪個程式", Opt::Bool(true))]),
];

/// 預覽頁上方的模式分頁。
const TAB_W: f32 = 140.0;
const TAB_H: f32 = 34.0;

/// 瀏海頁：主題（背景、卡片、文字、次要文字、邊框）；強調色另外選。
const THEMES: [(&str, [u32; 5]); 6] = [
    ("預設", [0x0E0E12, 0x1C1C22, 0xF4F4F6, 0x9A9AA6, 0x34343E]),
    ("純黑", [0x000000, 0x141416, 0xF4F4F6, 0x8E8E96, 0x2A2A2E]),
    ("石墨", [0x1A1B1E, 0x26282C, 0xEDEDF0, 0xA0A2A8, 0x3A3C42]),
    ("午夜藍", [0x0B1220, 0x16213A, 0xE8EEF8, 0x93A3BF, 0x2A3A5C]),
    ("亮白", [0xF0F0F3, 0xFFFFFF, 0x1C1C21, 0x5C5C68, 0xCFCFD6]),
    ("米白", [0xEFEAE0, 0xFBF8F2, 0x2B261F, 0x665D50, 0xD3CABA]),
];
const THEME_KEYS: [&str; 5] = ["background", "surface", "text", "text_dim", "border"];
/// 瀏海頁的卡片：標題列高度、每一列高度。
const SEC_TITLE: f32 = 48.0;
const ROW: f32 = 44.0;
/// 主題那一列：上面 30 是標題，下面兩欄三列的按鈕（每個 32 高、間隔 8），再留一點空隙。前四個深色、最後一列淺色。
const THEMES_H: f32 = 30.0 + 3.0 * 32.0 + 2.0 * 8.0 + 6.0;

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
    Themes,
    Accent,
    /// 「‹」「›」在幾個選項之間切換：區段、key、目前是第幾個（None = 設定檔填了清單外的值）、選項（值, 顯示文字）。
    Choice { section: &'static str, key: &'static str, index: Option<usize>, options: &'static [(&'static str, &'static str)] },
    /// 「‹」「›」選儀表板要顯示的模式（選項是目前的模式，所以不能用 Choice 的固定清單）。
    DashMode { index: usize },
    /// 「連接 Claude Code」按鈕（Claude 卡片的最後一列），說明文字是目前的狀態。
    ClaudeLink { status: crate::claude_link::Status },
    /// 第 `slot` 個鬧鐘：`times[..count]` 是設定檔裡全部的鬧鐘（一天中的第幾分鐘，照設定檔順序）；
    /// `slot == count` 是「新增」那一列。
    Alarm { slot: usize, times: [u16; ovelo_alarm::logic::MAX_ALARMS], count: usize },
}

/// 瀏海頁的版面：每張卡片的範圍、標題，以及每一列的（說明, 控制項, 控制項範圍）。
/// 一列：說明文字、控制項、控制項的範圍。
type Row = (&'static str, Control, Rect);
/// 排版前的一張卡片：標題與各列（說明, 控制項）。
type Card = (&'static str, Vec<(&'static str, Control)>);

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
    /// None 是沒有指定，跟著強調色：不可以把當時的強調色寫進去，不然之後換強調色就不會跟著變。
    color: Option<u32>,
    modules: Vec<String>,
    /// 副螢幕儀表板正在顯示這個模式。
    dashboard: bool,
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

/// 設定檔現在的內容；不存在當成空的。
fn read_source() -> Result<String, String> {
    config::read(&config::path()).map(Option::unwrap_or_default)
}

/// 存檔：先寫到旁邊再換過去。直接覆寫會先把檔案清空，這時當機就整份不見；
/// 本體剛好在那一瞬間讀到的話，也會以為設定全部是預設值。
fn save_source(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    // 設定檔可能是連結（例如放在同步資料夾）：換掉連結指到的檔案，不是連結本身
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    // 還沒開過 Ovelo 就先開設定視窗，或資料夾被刪掉
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, &path)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// 可不可以在 `now` 上面寫入。`seen` 是畫面顯示的那一份：不一樣就代表使用者在別的地方改過，
/// 照畫面寫回去會蓋掉他改的；語法有錯時畫面上的內容不是檔案裡的，也不能寫。
fn may_write(now: &str, seen: &str) -> Result<(), String> {
    if now != seen {
        return Err("設定檔剛在別的地方改過，已經重新讀取，請再操作一次".into());
    }
    match ovelo_api::config::parse(now) {
        Ok(_) => Ok(()),
        Err(e) => Err(format!("設定檔{e}。先用記事本修好，才能在這裡改")),
    }
}

pub struct View {
    /// 鍵盤焦點停在什麼上面、當時是第幾個；None = 正在用滑鼠，不畫焦點框（見 focus.rs）。
    focus: Option<(focus::Stop, usize)>,
    cfg: Config,
    /// 畫面上這份設定是從什麼內容讀來的。
    source: String,
    /// 因為別的地方改過而重新讀取了：輸入框裡還是舊的文字，要重設（見 `take_reloaded`）。
    reloaded: bool,
    /// 設定檔讀寫的問題（顯示在畫面最下面，不阻擋操作）。
    errors: Vec<String>,
    page: Page,
    selected: usize,
    drag: Option<Drag>,
    /// 接了幾個螢幕（「顯示在哪個螢幕」的上限）。
    monitors: u32,
    /// 「模組選項」頁往下捲了多少（DIP）。
    scroll: f32,
    /// 開機自動啟動（讀自登錄檔與啟動資料夾，不在設定檔裡）。
    autostart: bool,
    /// Claude Code 的 settings.json 有沒有接上 Ovelo（不在 Ovelo 設定檔裡）。
    claude: crate::claude_link::Status,
}

impl View {
    pub fn load() -> Self {
        let mut v = View { focus: None, cfg: Config::default(), source: String::new(), reloaded: false, errors: Vec::new(), page: Page::Modes, selected: 0, drag: None, monitors: 1, scroll: 0.0, autostart: crate::autostart::enabled(), claude: crate::claude_link::Status::NotConnected };
        v.reload();
        v
    }

    fn reload(&mut self) {
        self.monitors = crate::monitors::list().len().max(1) as u32;
        self.claude = crate::claude_link::status();
        self.source = read_source().unwrap_or_default();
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
        Rect::new(SIDEBAR + PAD, 28.0, Self::room(size).min(MAX_CONTENT), size.h - 56.0)
    }

    /// 側邊欄右邊可以用的寬度。
    fn room(size: Size) -> f32 {
        size.w - SIDEBAR - 2.0 * PAD
    }

    /// 右邊「支援的模組」清單：內建模組，再加上設定檔裡有寫 `[module.widget-*]` 的外掛區塊。
    fn pool_ids(&self) -> Vec<&'static str> {
        let mut ids: Vec<&'static str> = modules::INFO.iter().map(|(id, _, _)| *id).collect();
        let mut widgets: Vec<&str> = self.cfg.modules.keys().filter(|k| ovelo_widget::logic::valid_name(k)).collect();
        widgets.sort_unstable();
        ids.extend(widgets.into_iter().map(modules::intern));
        ids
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

    /// 畫在畫面上的模式顏色：和本體的點點一樣，淺色主題時調暗。
    fn shown_color(&self, i: usize) -> u32 {
        self.cfg.theme.readable(self.color(i))
    }

    /// 選取外框的顏色，和 `Color::Accent` 畫出來的一樣。
    fn accent(&self) -> u32 {
        self.cfg.theme.readable(self.cfg.theme.accent)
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
        // 模式滿了就沒有「新增模式」，下面的往上補，視窗縮到最小時色票才放得下
        let editor_top = if add.is_some() { y + 48.0 } else { y + 6.0 };
        let name = Rect::new(area.x, editor_top + 22.0, 220.0, 32.0);
        let swatches = std::array::from_fn(|k| Rect::new(area.x + k as f32 * (SWATCH + 10.0), editor_top + 66.0, SWATCH, SWATCH));
        // 視窗縮小時輸入框讓出寬度，刪除按鈕才不會超出左邊這一欄
        let name = Rect { w: name.w.min(left_w - 132.0), ..name };
        let delete = (self.cfg.pages.len() > 1).then(|| Rect::new(name.x + name.w + 12.0, name.y, 120.0, 32.0));
        let px = area.x + area.w - POOL_W;
        // 兩欄、只放名稱（說明在提示裡）：模組加上外掛區塊也放得下
        let pw = (POOL_W - POOL_GAP) / 2.0;
        // 外掛區塊很多時每列縮矮一點，全部都要看得到、拖得到（這一頁不能捲動）
        let count = self.pool_ids().len();
        let top = area.y + 98.0;
        let pitch = ((area.y + area.h - top) / count.div_ceil(2) as f32).clamp(POOL_MIN_PITCH, POOL_H + POOL_GAP);
        let h = (pitch - POOL_GAP).max(pitch * 0.8);
        let pool = (0..count).map(|k| Rect::new(px + (k % 2) as f32 * (pw + POOL_GAP), top + (k / 2) as f32 * pitch, pw, h)).collect();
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
                // 捲到標題底下就藏起來（輸入框是子視窗，不受 Direct2D 的裁切影響）
                if r.y < area.y + 60.0 {
                    return None;
                }
                Some((r, self.cfg.capsule.label.clone(), EditKey::CapsuleLabel))
            }
            _ => None,
        }
    }

    /// 輸入框的底色：要和 draw 畫在它後面的方框一樣。
    pub fn edit_background(&self, key: EditKey) -> u32 {
        match key {
            EditKey::ModeName(_) => self.cfg.theme.surface,
            EditKey::CapsuleLabel => self.cfg.theme.background,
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
            Page::Preview => self.draw_preview_frame(c, area),
            Page::Options => self.draw_options(c, area),
            Page::Capsule => self.draw_capsule(c, area),
            Page::About => self.draw_about(c, area),
        }
        let bottom = Rect::new(area.x, h - 28.0, area.w, 20.0);
        if let Some(e) = self.errors.first() {
            c.text(e, bottom, TextStyle::Small, Color::Danger, Align::Leading);
        } else if let Some(hint) = self.key_hint() {
            c.text(hint, bottom, TextStyle::Small, Color::TextDim, Align::Leading);
        }
        self.draw_focus(c);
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
        Self::header(c, area, "模式", "點卡片選取，再點右邊的模組加入（最多 4 個），也可以拖進去；拖動小膠囊可以排序、換模式，拖出卡片就移除。");
        let l = self.modes_layout(area);
        let dragging = self.drag.as_ref().filter(|d| d.moved);
        let target = dragging.and_then(|d| l.cards.iter().position(|r| r.contains(d.at.0, d.at.1)));

        for (i, card) in l.cards.iter().enumerate() {
            c.fill(*card, Color::Surface, 12.0);
            if i == self.selected || target == Some(i) {
                stroke_rgb(c, *card, self.accent(), 12.0, if target == Some(i) { 2.0 } else { 1.0 });
            }
            fill_rgb(c, Rect::new(card.x + 18.0, card.y + 17.0, 12.0, 12.0), self.shown_color(i), 6.0);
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
                swatch(c, *r, PALETTE[k], self.cfg.theme.background, self.cfg.theme.border);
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
        for (k, id) in self.pool_ids().into_iter().enumerate() {
            let card = l.pool[k];
            c.fill(card, Color::Surface, 10.0);
            let used = self.cfg.enabled.iter().any(|e| e == id);
            // 使用中：左邊一個強調色小點
            if used {
                c.fill(Rect::new(card.x + 10.0, card.y + card.h / 2.0 - 3.0, 6.0, 6.0), Color::Accent, 3.0);
            }
            let color = if id.starts_with("widget-") { Color::TextDim } else { Color::Text };
            c.text(display_name(id), Rect::new(card.x + 22.0, card.y, card.w - 30.0, card.h), TextStyle::Label, color, Align::Leading);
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
        let left = [
            (
                "收合時顯示什麼",
                vec![
                    ("中間的文字", Control::Text),
                    ("模式點點", Control::Toggle { section: "capsule", key: "dots", value: cfg.capsule.dots }),
                    (
                        "顯示正在播放的歌名（需要音樂模組）",
                        Control::Toggle { section: "capsule", key: "now_playing", value: cfg.capsule.now_playing },
                    ),
                    ("顯示時間（取代中間的文字）", Control::Toggle { section: "capsule", key: "clock", value: cfg.capsule.clock }),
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
                    (
                        "顯示在哪個螢幕",
                        Control::Step {
                            section: "capsule",
                            key: "monitor",
                            // 選的螢幕沒接上時膠囊會在主螢幕（見 monitors::pick），照實顯示
                            value: if cfg.capsule.monitor > self.monitors { 0 } else { cfg.capsule.monitor },
                            step: 1,
                            lo: 0,
                            hi: self.monitors.min(CAPSULE_MONITOR.1),
                        },
                    ),
                ],
            ),
            (
                "副螢幕儀表板",
                vec![
                    ("把一個模式放大鋪滿另一個螢幕", Control::Toggle { section: "dashboard", key: "enabled", value: cfg.dashboard.enabled }),
                    (
                        "放在哪個螢幕",
                        Control::Step {
                            section: "dashboard",
                            key: "monitor",
                            // 可能比 hi 大：螢幕沒接上，儀表板不會出現
                            value: cfg.dashboard.monitor,
                            step: 1,
                            lo: DASHBOARD_MONITOR.0,
                            hi: self.monitors.clamp(DASHBOARD_MONITOR.0, DASHBOARD_MONITOR.1),
                        },
                    ),
                    (
                        "顯示哪個模式",
                        Control::DashMode {
                            index: cfg.pages.iter().position(|p| p.name.as_deref() == Some(cfg.dashboard.mode.as_str())).unwrap_or(0),
                        },
                    ),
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
                    (
                        "全域快捷鍵",
                        Control::Choice {
                            section: "general",
                            key: "hotkey",
                            index: HOTKEYS.iter().position(|(v, _)| v.eq_ignore_ascii_case(&cfg.hotkey)),
                            options: &HOTKEYS,
                        },
                    ),
                ],
            ),
            ("顏色與主題", vec![("主題", Control::Themes), ("強調色", Control::Accent)]),
        ];
        Self::place_cards(area, area.y + 68.0 - self.scroll, [&left[..], &right[..]])
    }

    /// 把卡片排成兩欄：`columns[0]` 在左、`[1]` 在右，從 `top` 開始往下排。
    fn place_cards(area: Rect, top: f32, columns: [&[Card]; 2]) -> CapsuleLayout {
        let col_w = (area.w - 24.0) / 2.0;
        let mut sections = Vec::new();
        for (col, list) in [(0.0, columns[0]), (col_w + 24.0, columns[1])] {
            let mut y = top;
            for (title, rows) in list {
                let mut out = Vec::new();
                let mut ry = y + SEC_TITLE;
                for (label, control) in rows {
                    let h = if matches!(control, Control::Themes) { THEMES_H } else { ROW };
                    let x = area.x + col;
                    let r = match control {
                        Control::Step { .. } => Rect::new(x + col_w - 20.0 - 132.0, ry + 8.0, 132.0, 28.0),
                        Control::Choice { .. } | Control::DashMode { .. } => Rect::new(x + col_w - 20.0 - 172.0, ry + 8.0, 172.0, 28.0),
                        Control::Toggle { .. } => Rect::new(x + col_w - 20.0 - 40.0, ry + 12.0, 40.0, 20.0),
                        Control::ClaudeLink { .. } => Rect::new(x + col_w - 20.0 - 96.0, ry + 8.0, 96.0, 28.0),
                        Control::Alarm { .. } => Rect::new(x + col_w - 20.0 - ALARM_W, ry + 8.0, ALARM_W, 28.0),
                        Control::Text => Rect::new(x + col_w - 20.0 - 170.0, ry + 6.0, 170.0, 32.0),
                        Control::Themes => Rect::new(x + 20.0, ry + 30.0, col_w - 40.0, h - 36.0),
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

    /// 主題按鈕（兩欄三列）。
    fn theme_rects(r: Rect) -> [Rect; 6] {
        let w = (r.w - 10.0) / 2.0;
        std::array::from_fn(|k| Rect::new(r.x + (k % 2) as f32 * (w + 10.0), r.y + (k / 2) as f32 * 40.0, w, 32.0))
    }

    fn draw_capsule(&self, c: &mut Canvas, area: Rect) {
        Self::header(c, area, "瀏海", "膠囊收合與展開時的樣子、副螢幕儀表板。每改一項就存檔，Ovelo 會自動套用；用滾輪捲動。");
        let l = self.capsule_layout(area);
        let clip = D2D_RECT_F { left: area.x - 4.0, top: area.y + 60.0, right: area.x + area.w + 4.0, bottom: area.y + area.h };
        unsafe {
            c.d2d().PushAxisAlignedClip(&clip, windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_ALIASED);
        }
        self.draw_cards(c, &l);
        unsafe { c.d2d().PopAxisAlignedClip() };
    }

    fn draw_cards(&self, c: &mut Canvas, l: &CapsuleLayout) {
        let t = self.cfg.theme;
        for (card, title, rows) in &l.sections {
            c.fill(*card, Color::Surface, 12.0);
            c.text(title, Rect::new(card.x + 20.0, card.y + 14.0, card.w - 40.0, 22.0), TextStyle::Label, Color::Text, Align::Leading);
            for (label, control, r) in rows {
                let row_y = match control {
                    Control::Step { .. }
                    | Control::Choice { .. }
                    | Control::DashMode { .. }
                    | Control::ClaudeLink { .. }
                    | Control::Alarm { .. } => r.y - 8.0,
                    Control::Toggle { .. } | Control::Accent => r.y - 12.0,
                    Control::Text => r.y - 6.0,
                    Control::Themes => r.y - 30.0,
                };
                let label_h = if matches!(control, Control::Themes) { 30.0 } else { ROW };
                c.text(label, Rect::new(card.x + 20.0, row_y, card.w - 40.0, label_h), TextStyle::Body, Color::Text, Align::Leading);
                match *control {
                    Control::Step { value, key, hi, .. } => {
                        let minus = Rect::new(r.x, r.y, 28.0, 28.0);
                        let plus = Rect::new(r.x + r.w - 28.0, r.y, 28.0, 28.0);
                        c.fill(minus, Color::Background, 6.0);
                        c.fill(plus, Color::Background, 6.0);
                        c.text("−", minus, TextStyle::Body, Color::Text, Align::Center);
                        c.text("＋", plus, TextStyle::Body, Color::Text, Align::Center);
                        let text = match key {
                            "monitor" if value == 0 => "主螢幕".to_owned(),
                            "monitor" if value > hi => "未接上".to_owned(),
                            "monitor" => format!("螢幕 {value}"),
                            k if k.ends_with("_ms") => format!("{value} ms"),
                            _ => value.to_string(),
                        };
                        c.text(&text, Rect::new(r.x + 28.0, r.y, r.w - 56.0, r.h), TextStyle::Body, Color::Text, Align::Center);
                    }
                    Control::Toggle { value, .. } => {
                        c.fill(*r, if value { Color::Accent } else { Color::Background }, r.h / 2.0);
                        let knob = r.h - 6.0;
                        let kx = if value { r.x + r.w - 3.0 - knob } else { r.x + 3.0 };
                        c.fill(Rect::new(kx, r.y + 3.0, knob, knob), if value { Color::Background } else { Color::TextDim }, knob / 2.0);
                    }
                    Control::Text => c.fill(*r, Color::Background, 6.0),
                    Control::Alarm { slot, times, count } => {
                        let cell = |k: usize| Rect::new(r.x + alarm_cell(k), r.y, 28.0, 28.0);
                        if slot >= count {
                            let b = Rect::new(r.x + alarm_cell(3), r.y, r.w - alarm_cell(3), 28.0);
                            c.fill(b, Color::Background, 6.0);
                            c.text("＋ 新增", b, TextStyle::Body, Color::Text, Align::Center);
                        } else {
                            let m = times[slot];
                            // 最後一格是 Segoe Fluent Icons 的 Cancel（刪除）
                            for (k, text) in [(0, "−"), (2, "＋"), (3, "−"), (5, "＋"), (6, "\u{E711}")] {
                                c.fill(cell(k), Color::Background, 6.0);
                                let (style, color) = if k == 6 { (TextStyle::Icon, Color::TextDim) } else { (TextStyle::Body, Color::Text) };
                                c.text(text, cell(k), style, color, Align::Center);
                            }
                            c.text(&format!("{:02}", m / 60), cell(1), TextStyle::Label, Color::Text, Align::Center);
                            c.text(&format!("{:02}", m % 60), cell(4), TextStyle::Label, Color::Text, Align::Center);
                        }
                    }
                    Control::ClaudeLink { status } => {
                        // 還沒連接：強調色的主要按鈕；已連接：低調的次要按鈕
                        let primary = status == crate::claude_link::Status::NotConnected;
                        c.fill(*r, if primary { Color::Accent } else { Color::Background }, 8.0);
                        c.text(status.button(), *r, TextStyle::Label, if primary { Color::Background } else { Color::Text }, Align::Center);
                    }
                    Control::Choice { index, options, key, .. } => {
                        let prev = Rect::new(r.x, r.y, 28.0, 28.0);
                        let next = Rect::new(r.x + r.w - 28.0, r.y, 28.0, 28.0);
                        c.fill(prev, Color::Background, 6.0);
                        c.fill(next, Color::Background, 6.0);
                        c.text("‹", prev, TextStyle::Body, Color::Text, Align::Center);
                        c.text("›", next, TextStyle::Body, Color::Text, Align::Center);
                        let custom = if key == "hotkey" { self.cfg.hotkey.as_str() } else { "" };
                        let text = index.map_or(custom, |i| options[i].1);
                        c.text(text, Rect::new(r.x + 34.0, r.y, r.w - 68.0, r.h), TextStyle::Body, Color::Text, Align::Center);
                    }
                    Control::DashMode { index } => {
                        let prev = Rect::new(r.x, r.y, 28.0, 28.0);
                        let next = Rect::new(r.x + r.w - 28.0, r.y, 28.0, 28.0);
                        c.fill(prev, Color::Background, 6.0);
                        c.fill(next, Color::Background, 6.0);
                        c.text("‹", prev, TextStyle::Body, Color::Text, Align::Center);
                        c.text("›", next, TextStyle::Body, Color::Text, Align::Center);
                        let name = if index < self.cfg.pages.len() { self.label(index) } else { String::new() };
                        c.text(&name, Rect::new(r.x + 34.0, r.y, r.w - 68.0, r.h), TextStyle::Body, Color::Text, Align::Center);
                    }
                    Control::Themes => {
                        for (k, b) in Self::theme_rects(*r).iter().enumerate() {
                            let (name, colors) = THEMES[k];
                            fill_rgb(c, *b, colors[0], 8.0);
                            let selected = colors[0] == t.background && colors[1] == t.surface;
                            stroke_rgb(c, *b, if selected { self.accent() } else { colors[4] }, 8.0, if selected { 2.0 } else { 1.0 });
                            // 用主題自己的卡片色、文字色畫兩個小圓點，看得出整體感覺
                            fill_rgb(c, Rect::new(b.x + 12.0, b.y + 10.0, 12.0, 12.0), colors[1], 6.0);
                            fill_rgb(c, Rect::new(b.x + 28.0, b.y + 10.0, 12.0, 12.0), colors[2], 6.0);
                            c.text(name, Rect::new(b.x + 48.0, b.y, b.w - 56.0, b.h), TextStyle::Small, readable_on(colors[0], t.text, t.background), Align::Leading);
                        }
                    }
                    Control::Accent => {
                        for (k, color) in PALETTE.iter().enumerate() {
                            let s = Rect::new(r.x + k as f32 * 26.0, r.y, 20.0, 20.0);
                            swatch(c, s, *color, t.surface, t.border);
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
        self.click_cards(x, y, &l)
    }

    fn click_cards(&mut self, x: f32, y: f32, l: &CapsuleLayout) -> bool {
        let hit = l.sections.iter().flat_map(|(_, _, rows)| rows).find(|(_, _, r)| r.contains(x, y)).map(|(_, c, r)| (*c, *r));
        let Some((control, r)) = hit else { return false };
        match control {
            Control::Step { section, key, value, step, lo, hi } => {
                let next = if x < r.x + r.w / 2.0 { value.saturating_sub(step) } else { value + step }.clamp(lo, hi);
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
            Control::Text => return false,
            Control::Alarm { slot, mut times, mut count } => {
                if slot >= count {
                    if !alarm_add_hit(x - r.x) {
                        return false;
                    }
                    times[count] = 7 * 60;
                    count += 1;
                } else {
                    let Some(k) = alarm_hit(x - r.x) else { return false };
                    let Some(m) = alarm_step(times[slot], k) else {
                        if k != 6 {
                            return false;
                        }
                        times.copy_within(slot + 1..count, slot);
                        count -= 1;
                        self.write_alarms(&times[..count]);
                        return true;
                    };
                    times[slot] = m;
                }
                self.write_alarms(&times[..count]);
            }
            Control::ClaudeLink { status } => {
                use crate::claude_link::Status;
                let result = match status {
                    Status::Connected | Status::HooksOnly => crate::claude_link::set(false),
                    Status::NotConnected => crate::claude_link::set(true),
                    _ => Ok(crate::claude_link::status()),
                };
                match result {
                    Ok(s) => self.claude = s,
                    Err(e) => {
                        self.claude = crate::claude_link::status();
                        self.errors.push(e);
                    }
                }
            }
            Control::DashMode { index } => {
                let n = self.cfg.pages.len();
                if n < 2 {
                    return false;
                }
                let next = if x < r.x + r.w / 2.0 { (index + n - 1) % n } else { (index + 1) % n };
                let name = self.cfg.pages[next].name.clone().unwrap_or_default();
                self.set_values(&[("dashboard", "mode", edit::quote(&name))]);
            }
            Control::Choice { section, key, index, options } => {
                let n = options.len();
                let next = match index {
                    None => 0,
                    Some(i) if x < r.x + r.w / 2.0 => (i + n - 1) % n,
                    Some(i) => (i + 1) % n,
                };
                self.set_values(&[(section, key, edit::quote(options[next].0))]);
            }
        }
        true
    }

    // ── 模組選項頁 ────────────────────────────────────────

    /// 「模組選項」頁的卡片：每個有選項的模組一張，輪流放進比較短的那一欄。`scroll` 往上移。
    fn options_layout(&self, area: Rect) -> CapsuleLayout {
        let mut cols: [Vec<Card>; 2] = [Vec::new(), Vec::new()];
        let mut heights = [0.0f32; 2];
        for (id, opts) in MODULE_OPTIONS {
            let Some((_, name, _)) = modules::INFO.iter().find(|(i, _, _)| i == id) else { continue };
            let table = self.cfg.module_table(id);
            let section = SECTIONS.iter().find(|s| s[7..] == **id).copied().unwrap_or("module");
            let mut rows: Vec<(&'static str, Control)> = Vec::new();
            for &(key, label, opt) in *opts {
                let control = match opt {
                    Opt::Bool(d) => Control::Toggle { section, key, value: table.bool(key).ok().flatten().unwrap_or(d) },
                    Opt::Int(d, lo, hi, step) => {
                        let v = table.int(key).ok().flatten().map_or(d, |v| v.clamp(i64::from(lo), i64::from(hi)) as u32);
                        Control::Step { section, key, value: v, step, lo, hi }
                    }
                    Opt::Alarms => {
                        // 看不懂的值略過（Ovelo 本體會顯示錯誤）；調整後會被寫成合法的清單
                        let mut times = [0u16; ovelo_alarm::logic::MAX_ALARMS];
                        let mut count = 0;
                        for t in table.str_array(key).ok().flatten().unwrap_or_default() {
                            if let Some(m) = ovelo_alarm::logic::parse_time(t)
                                && count < times.len()
                            {
                                times[count] = m;
                                count += 1;
                            }
                        }
                        let slots = (count + 1).min(times.len());
                        for (slot, label) in ALARM_LABELS.iter().enumerate().take(slots) {
                            rows.push((label, Control::Alarm { slot, times, count }));
                        }
                        continue;
                    }
                };
                rows.push((label, control));
            }
            if *id == "claude" {
                rows.push((self.claude.label(), Control::ClaudeLink { status: self.claude }));
            }
            let k = if heights[0] <= heights[1] { 0 } else { 1 };
            heights[k] += SEC_TITLE + ROW * rows.len() as f32 + 24.0;
            cols[k].push((name, rows));
        }
        Self::place_cards(area, area.y + 68.0 - self.scroll, [&cols[0][..], &cols[1][..]])
    }

    fn draw_options(&self, c: &mut Canvas, area: Rect) {
        Self::header(c, area, "模組選項", "各模組的細節設定。每改一項就存檔，Ovelo 會自動套用。滑鼠停在選項上可以看完整說明；用滾輪捲動。");
        let l = self.options_layout(area);
        let clip = D2D_RECT_F { left: area.x - 4.0, top: area.y + 60.0, right: area.x + area.w + 4.0, bottom: area.y + area.h };
        unsafe {
            c.d2d().PushAxisAlignedClip(&clip, windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_ALIASED);
        }
        self.draw_cards(c, &l);
        unsafe { c.d2d().PopAxisAlignedClip() };
    }

    /// 滾輪：「模組選項」與「瀏海」頁會捲。回傳是否要重畫。
    pub fn wheel(&mut self, notches: f32, size: Size) -> bool {
        if !matches!(self.page, Page::Options | Page::Capsule) {
            return false;
        }
        let area = Self::area(size);
        let old = self.scroll;
        self.scroll = 0.0;
        let l = if self.page == Page::Options { self.options_layout(area) } else { self.capsule_layout(area) };
        let bottom = l.sections.iter().map(|(r, _, _)| r.y + r.h).fold(0.0, f32::max);
        let max = (bottom - (area.y + area.h) + 16.0).max(0.0);
        self.scroll = (old - notches * 60.0).clamp(0.0, max);
        self.scroll != old
    }

    /// 會捲動的頁面看得到的上下範圍；捲到外面的東西不畫也不接受點擊。
    fn scroll_range(area: Rect) -> (f32, f32) {
        (area.y + 60.0, area.y + area.h)
    }

    fn tab_rects(&self, area: Rect) -> Vec<Rect> {
        (0..self.cfg.pages.len()).map(|i| Rect::new(area.x + i as f32 * (TAB_W + 8.0), area.y + 64.0, TAB_W, TAB_H)).collect()
    }

    /// 預覽頁的標題與模式分頁；面板本身由主程式用 `preview.rs` 畫在 [`View::preview_area`]。
    fn draw_preview_frame(&self, c: &mut Canvas, area: Rect) {
        Self::header(c, area, "預覽", "展開面板的真實樣子（模組的實際內容）。點上面的模式切換；要改內容請到「模式」頁。");
        for (i, r) in self.tab_rects(area).into_iter().enumerate() {
            let selected = i == self.selected;
            c.fill(r, if selected { Color::Surface } else { Color::Background }, 8.0);
            if selected {
                stroke_rgb(c, r, self.accent(), 8.0, 1.0);
            }
            fill_rgb(c, Rect::new(r.x + 14.0, r.y + (r.h - 10.0) / 2.0, 10.0, 10.0), self.shown_color(i), 5.0);
            let label = self.label(i);
            let color = if selected { Color::Text } else { Color::TextDim };
            c.text(&label, Rect::new(r.x + 32.0, r.y, r.w - 40.0, r.h), TextStyle::Body, color, Align::Leading);
        }
    }

    /// 預覽頁時，要畫哪個模式、畫在哪裡。
    pub fn preview_area(&self, size: Size) -> Option<(usize, Rect)> {
        if self.page != Page::Preview || self.cfg.pages.is_empty() {
            return None;
        }
        let area = Self::area(size);
        let top = area.y + 64.0 + TAB_H + 24.0;
        // 預覽用整個寬度：視窗大，看到的面板也大
        Some((self.selected, Rect::new(area.x, top, Self::room(size), area.y + area.h - top - 24.0)))
    }

    pub fn config(&self) -> &Config {
        &self.cfg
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
        let r = Self::autostart_rect(area);
        c.text("開機時自動啟動 Ovelo", Rect::new(area.x, r.y - 12.0, 240.0, 44.0), TextStyle::Body, Color::Text, Align::Leading);
        c.fill(r, if self.autostart { Color::Accent } else { Color::Surface }, r.h / 2.0);
        let knob = r.h - 6.0;
        let kx = if self.autostart { r.x + r.w - 3.0 - knob } else { r.x + 3.0 };
        c.fill(Rect::new(kx, r.y + 3.0, knob, knob), if self.autostart { Color::Background } else { Color::TextDim }, knob / 2.0);
    }

    fn autostart_rect(area: Rect) -> Rect {
        Rect::new(area.x + 250.0, area.y + 68.0 + 64.0 + 58.0, 40.0, 20.0)
    }

    fn open_button(area: Rect) -> Rect {
        Rect::new(area.x, area.y + 68.0 + 64.0, 180.0, 34.0)
    }

    // ── 滑鼠 ──────────────────────────────────────────────

    /// 滑鼠停在 `(x, y)` 時的按鈕提示（CLAUDE.md 第 7 節：所有按鈕都要有 tooltip）。拖曳中不顯示。
    pub fn tooltip(&self, x: f32, y: f32, size: Size) -> Option<String> {
        if self.drag.as_ref().is_some_and(|d| d.moved) {
            return None;
        }
        let area = Self::area(size);
        match self.page {
            Page::Modes => {
                let l = self.modes_layout(area);
                if let Some(k) = l.pool.iter().position(|r| r.contains(x, y)) {
                    let id = self.pool_ids()[k];
                    let used = if self.cfg.enabled.iter().any(|e| e == id) { "（使用中）" } else { "" };
                    let inside = self.cfg.pages.get(self.selected).is_some_and(|p| p.modules.iter().any(|m| m == id));
                    let how = if inside { "點一下從選取的模式移除" } else { "點一下加入選取的模式，或拖進左邊的模式" };
                    return Some(match modules::INFO.iter().find(|(i, _, _)| *i == id) {
                        Some((_, name, desc)) => format!("{name}{used}：{desc}\n{how}"),
                        None => format!("外掛區塊 {id}{used}（設定檔的 [module.{id}]，見 docs/plugins.md）\n{how}"),
                    });
                }
                for (page, row) in l.chips.iter().enumerate() {
                    if let Some(k) = row.iter().position(|r| r.contains(x, y)) {
                        let id = &self.cfg.pages[page].modules[k];
                        let desc = modules::INFO.iter().find(|(i, _, _)| i == id).map_or("", |m| m.2);
                        return Some(format!("{desc}
拖動可以排序、換模式；拖出卡片就移除"));
                    }
                }
                if l.add.is_some_and(|r| r.contains(x, y)) {
                    return Some(format!("新增一個模式（最多 {MAX_PAGES} 個）"));
                }
                if l.delete.is_some_and(|r| r.contains(x, y)) {
                    return Some("刪除選取的模式（裡面的模組不會被刪掉）".into());
                }
                if l.swatches.iter().any(|r| r.contains(x, y)) {
                    return Some("模式點點的顏色".into());
                }
                l.cards.iter().any(|r| r.contains(x, y)).then(|| "點一下選取，在下面改名稱與顏色".into())
            }
            Page::Capsule => self.card_tip(&self.capsule_layout(area), x, y),
            Page::Options => {
                if y < area.y + 60.0 {
                    return None;
                }
                let l = self.options_layout(area);
                // 停在選項那一列（說明文字或控制項）上：顯示預設設定檔裡的完整說明
                for (card, _, rows) in &l.sections {
                    for (_, control, r) in rows {
                        if let Control::ClaudeLink { status } = control {
                            let row = Rect::new(card.x, r.y + r.h / 2.0 - ROW / 2.0, card.w, ROW);
                            if row.contains(x, y) {
                                return Some(status.tooltip().into());
                            }
                            continue;
                        }
                        if let Control::Alarm { slot, count, .. } = *control {
                            if !r.contains(x, y) {
                                continue;
                            }
                            if slot >= count {
                                return alarm_add_hit(x - r.x).then(|| "新增一個鬧鐘（每天 07:00，再調整時間）".into());
                            }
                            let tip = match alarm_hit(x - r.x)? {
                                0 => "早一小時",
                                2 => "晚一小時",
                                3 => "早 5 分鐘",
                                5 => "晚 5 分鐘",
                                6 => "刪除這個鬧鐘",
                                _ => "每天這個時間響；用兩側的 −／＋ 調整",
                            };
                            return Some(tip.into());
                        }
                        let (Control::Toggle { section, key, .. } | Control::Step { section, key, .. }) = control else { continue };
                        let row = Rect::new(card.x, r.y + r.h / 2.0 - ROW / 2.0, card.w, ROW);
                        if row.contains(x, y) {
                            return option_comment(section, key);
                        }
                    }
                }
                None
            }
            Page::About => {
                if Self::autostart_rect(area).contains(x, y) {
                    return Some(if self.autostart { "點一下取消開機自動啟動" } else { "點一下設定開機自動啟動" }.into());
                }
                Self::open_button(area).contains(x, y).then(|| "用記事本開啟 config.toml".into())
            }
            Page::Preview => self.tab_rects(area).iter().any(|r| r.contains(x, y)).then(|| "切換要預覽的模式".into()),
        }
    }

    fn card_tip(&self, l: &CapsuleLayout, x: f32, y: f32) -> Option<String> {
        let (_, control, r) = l.sections.iter().flat_map(|(_, _, rows)| rows).find(|(_, _, r)| r.contains(x, y))?;
        match control {
            Control::Step { .. } if x < r.x + 28.0 => Some("減少".into()),
            Control::Step { .. } if x > r.x + r.w - 28.0 => Some("增加".into()),
            Control::Toggle { value, .. } => Some(if *value { "點一下關閉" } else { "點一下開啟" }.into()),
            Control::Themes => {
                let k = Self::theme_rects(*r).iter().position(|b| b.contains(x, y))?;
                Some(format!("套用「{}」主題", THEMES[k].0))
            }
            Control::Accent => PALETTE.get(((x - r.x) / 26.0).floor() as usize).map(|c| format!("強調色 #{c:06X}")),
            Control::Choice { .. } | Control::DashMode { .. } if x < r.x + 28.0 => Some("上一個".into()),
            Control::Choice { .. } | Control::DashMode { .. } if x > r.x + r.w - 28.0 => Some("下一個".into()),
            Control::DashMode { .. } => Some("儀表板顯示這個模式的模組（在「模式」頁編輯）".into()),
            _ => None,
        }
    }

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
            .map(|k| Item::Pool(self.pool_ids()[k]))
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
                    if self.page != page {
                        self.scroll = 0.0;
                    }
                    self.page = page;
                    return true;
                }
            }
            return false;
        }
        let area = Self::area(size);
        let (top, bottom) = Self::scroll_range(area);
        if matches!(self.page, Page::Capsule | Page::Options) && !(top..bottom).contains(&y) {
            return false;
        }
        match self.page {
            Page::About => {
                if Self::autostart_rect(area).contains(x, y) {
                    match crate::autostart::set(!self.autostart) {
                        Ok(()) => self.errors.clear(),
                        Err(e) => self.errors = vec![e],
                    }
                    self.autostart = crate::autostart::enabled();
                    return true;
                }
                if Self::open_button(area).contains(x, y) {
                    let path = HSTRING::from(config::path().as_os_str());
                    unsafe {
                        ShellExecuteW(None, w!("open"), w!("notepad.exe"), &path, PCWSTR::null(), SW_SHOWNORMAL);
                    }
                }
                false
            }
            Page::Capsule => self.click_capsule(x, y, area),
            Page::Options => {
                let l = self.options_layout(area);
                self.click_cards(x, y, &l)
            }
            Page::Modes => self.click_modes(x, y, area),
            Page::Preview => match self.tab_rects(area).iter().position(|r| r.contains(x, y)) {
                Some(i) if i != self.selected => {
                    self.selected = i;
                    true
                }
                _ => false,
            },
        }
    }

    fn click_modes(&mut self, x: f32, y: f32, area: Rect) -> bool {
        let l = self.modes_layout(area);
        if let Some(k) = l.pool.iter().position(|r| r.contains(x, y)) {
            return self.toggle_module(k) == focus::Did::Changed;
        }
        if let Some(i) = l.cards.iter().position(|r| r.contains(x, y)) {
            let changed = i != self.selected;
            self.selected = i;
            return changed;
        }
        if l.add.is_some_and(|r| r.contains(x, y)) {
            let mut drafts = self.drafts();
            let n = drafts.len();
            drafts.push(Draft { label: format!("模式 {}", n + 1), color: Some(PALETTE[n % PALETTE.len()]), modules: Vec::new(), dashboard: false });
            self.selected = n;
            self.write_pages(&drafts);
            return true;
        }
        if let Some(k) = l.swatches.iter().position(|r| r.contains(x, y)) {
            let mut drafts = self.drafts();
            drafts[self.selected].color = Some(PALETTE[k]);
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

    fn full_message(&self, page: usize) -> String {
        format!("「{}」已經有 {MAX_MODULES} 個模組，先移除一個再加入", self.label(page))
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
                self.errors = vec![self.full_message(t)];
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

    /// 回到設定視窗時呼叫：設定檔在別的地方改過（例如記事本）就重新讀取。回傳是否重讀了。
    pub fn refresh_if_changed(&mut self) -> bool {
        let changed = read_source().is_ok_and(|now| now != self.source);
        if changed {
            self.drag = None;
            self.reload();
            self.reloaded = true;
        }
        changed
    }

    pub fn take_reloaded(&mut self) -> bool {
        std::mem::take(&mut self.reloaded)
    }

    /// 要修改的設定檔內容。不能寫的時候把原因放進 `errors`，回傳 None。
    fn source_to_edit(&mut self) -> Option<String> {
        self.errors.clear();
        let checked = read_source().and_then(|now| may_write(&now, &self.source).map(|()| now));
        match checked {
            Ok(now) => Some(now),
            Err(e) => {
                self.refresh_if_changed();
                // 呼叫端可能已經選了還沒寫進去的新模式
                self.selected = self.selected.min(self.cfg.pages.len().saturating_sub(1));
                self.errors = vec![e];
                None
            }
        }
    }

    fn drafts(&self) -> Vec<Draft> {
        (0..self.cfg.pages.len())
            .map(|i| Draft {
                label: self.label(i),
                color: self.cfg.pages[i].color,
                modules: self.cfg.pages[i].modules.clone(),
                dashboard: self.cfg.pages[i].name.as_deref() == Some(self.cfg.dashboard.mode.as_str()),
            })
            .collect()
    }

    /// 寫幾個單一值：(區段, key, 已寫好的 TOML 值)。只換掉那幾個值的文字，其他內容原樣保留。
    /// 鬧鐘清單照目前順序寫回 `[module.alarm] times`。
    fn write_alarms(&mut self, times: &[u16]) {
        let values: Vec<String> = times.iter().map(|m| format!("{:02}:{:02}", m / 60, m % 60)).collect();
        self.set_values(&[("module.alarm", "times", edit::array_text(&values))]);
    }

    fn set_values(&mut self, values: &[(&str, &str, String)]) {
        let Some(mut src) = self.source_to_edit() else { return };
        for (section, key, text) in values {
            src = edit::set_raw(&src, section, key, text);
        }
        if let Err(e) = save_source(&config::path(), &src) {
            self.errors = vec![format!("存不了設定檔：{}", config::why(&e))];
            return;
        }
        self.reload();
    }

    /// 把所有模式重新寫成 `[page.p1]`、`[page.p2]`…：先刪掉現有的 `[page.*]` 區段，再依序加在檔案最後。
    /// 其他設定與註解不動。寫完重新讀取，Ovelo 本體會靠檔案變更事件自己套用。
    fn write_pages(&mut self, drafts: &[Draft]) {
        let Some(mut src) = self.source_to_edit() else { return };
        for p in &self.cfg.pages {
            if let Some(name) = &p.name {
                src = edit::remove_section(&src, &format!("page.{name}"));
            }
        }
        if let Some(mode) = dashboard_mode(&self.cfg, drafts) {
            src = edit::set_raw(&src, "dashboard", "mode", &edit::quote(&mode));
        }
        for (i, d) in drafts.iter().enumerate() {
            src = edit::add_section(&src, &format!("page.p{}", i + 1), &page_entries(d));
        }
        if let Err(e) = save_source(&config::path(), &src) {
            self.errors = vec![format!("存不了設定檔：{}", config::why(&e))];
            return;
        }
        self.reload();
    }
}

/// 一個模式在設定檔裡的內容。
fn page_entries(d: &Draft) -> Vec<(&'static str, String)> {
    let mut entries = vec![("name", edit::quote(&d.label))];
    if let Some(color) = d.color {
        entries.push(("color", edit::quote(&format!("#{color:06X}"))));
    }
    entries.push(("modules", edit::array_text(&d.modules)));
    entries
}

/// 模式重新編號（`p1`、`p2`…）之後，`[dashboard] mode` 要改成什麼；None 是不用改。
/// 儀表板用編號記住顯示哪個模式，不跟著改的話，刪掉前面的模式後會換成別的模式。
fn dashboard_mode(cfg: &Config, drafts: &[Draft]) -> Option<String> {
    let old = cfg.dashboard.mode.as_str();
    // 沒指定，或指定的模式本來就不存在：照舊
    if old.is_empty() || !cfg.pages.iter().any(|p| p.name.as_deref() == Some(old)) {
        return None;
    }
    // 儀表板的模式被刪掉了：空字串是第一個模式
    let new = drafts.iter().position(|d| d.dashboard).map_or(String::new(), |i| format!("p{}", i + 1));
    (new != old).then_some(new)
}

/// 模組的顯示名稱（外掛區塊顯示 `widget-` 後面的名稱；設定檔裡打錯、不認得的 id 原樣顯示）。
fn display_name(id: &str) -> &str {
    if let Some(name) = id.strip_prefix("widget-") {
        return name;
    }
    modules::INFO.iter().find(|(i, _, _)| *i == id).map_or(id, |(_, name, _)| name)
}

fn rounded(c: &Canvas, r: Rect, radius: f32) -> D2D1_ROUNDED_RECT {
    let (ox, oy) = c.origin();
    let rect = D2D_RECT_F { left: ox + r.x, top: oy + r.y, right: ox + r.x + r.w, bottom: oy + r.y + r.h };
    D2D1_ROUNDED_RECT { rect, radiusX: radius, radiusY: radius }
}

/// 在 `under` 這個底色上，主題的文字色和背景色哪個比較清楚。
/// 主題按鈕的底色是固定的深色，淺色配色時文字色也是深色，會看不到。
fn readable_on(under: u32, text: u32, background: u32) -> Color {
    let luma = |c: u32| ((c >> 16 & 0xFF) * 299 + (c >> 8 & 0xFF) * 587 + (c & 0xFF) * 114) as i32;
    let distance = |c: u32| (luma(c) - luma(under)).abs();
    if distance(text) >= distance(background) { Color::Text } else { Color::Background }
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

/// 圓形色票。顏色和底色太接近（淺灰放在白底上）時加一圈細框，才看得到。
fn swatch(c: &mut Canvas, r: Rect, rgb: u32, under: u32, border: u32) {
    fill_rgb(c, r, rgb, r.w / 2.0);
    if ovelo_api::contrast(rgb, under) < 1.3 {
        stroke_rgb(c, r, border, r.w / 2.0, 1.0);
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

/// 模組選項寫回的區段名稱（要 &'static str 才放得進 Control）。
const SECTIONS: &[&str] = &[
    "module.clock",
    "module.media",
    "module.lyrics",
    "module.notifications",
    "module.memo",
    "module.clipboard",
    "module.shelf", "module.resume",
    "module.outlook",
    "module.bluetooth",
    "module.claude",
    "module.apps",
    "module.ime",
    "module.privacy",
    "module.timer",
    "module.alarm",
];

/// 鬧鐘控制項第 `k` 格的左緣：「− 時 ＋」「− 分 ＋」「刪除」三組，中間留空隙。
fn alarm_cell(k: usize) -> f32 {
    k as f32 * 28.0 + (k / 3) as f32 * ALARM_GAP
}

/// 離控制項左緣 `dx` 的位置在第幾格；空隙裡是 None。
fn alarm_hit(dx: f32) -> Option<usize> {
    (0..7).find(|&k| (alarm_cell(k)..alarm_cell(k) + 28.0).contains(&dx))
}

/// 「＋ 新增」是一整塊按鈕，蓋住「− 分 ＋」和「刪除」的位置，中間的空隙也要點得到。
fn alarm_add_hit(dx: f32) -> bool {
    (alarm_cell(3)..ALARM_W).contains(&dx)
}

/// 鬧鐘控制項第 `k` 格按下後的新時間（一天中的第幾分鐘）；不是 ± 格就回傳 None。
/// 小時循環（23 → 0），分鐘以 5 分鐘為一格循環、不進位到小時。
fn alarm_step(m: u16, k: usize) -> Option<u16> {
    let (h, mi) = (m / 60, m % 60);
    let s = ALARM_MINUTE_STEP;
    Some(match k {
        0 => (h + 23) % 24 * 60 + mi,
        2 => (h + 1) % 24 * 60 + mi,
        3 => h * 60 + if mi == 0 { 60 - s } else { (mi - 1) / s * s },
        5 => h * 60 + (mi / s + 1) * s % 60,
        _ => return None,
    })
}

/// 預設設定檔裡 `[section]` 底下那個 key 的說明：同一行 `# 說明`，沒有的話用上面緊接著的註解行。
fn option_comment(section: &str, key: &str) -> Option<String> {
    let text = config::DEFAULT_CONFIG;
    let start = text.find(&format!("[{section}]"))?;
    let lines: Vec<&str> = text[start..].lines().collect();
    let at = lines.iter().position(|l| !l.trim_start().starts_with('#') && l.split('=').next().is_some_and(|k| k.trim() == key))?;
    if let Some((_, c)) = lines[at].split_once('#') {
        return Some(c.trim().to_owned());
    }
    let above: Vec<&str> =
        lines[..at].iter().rev().take_while(|l| l.trim_start().starts_with('#')).map(|l| l.trim_start_matches('#').trim()).collect();
    (!above.is_empty()).then(|| above.into_iter().rev().collect::<Vec<_>>().join("
"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delete_button_stays_inside_the_mode_column() {
        let mut v = View::load();
        v.cfg = Config::default();
        v.cfg.pages = vec![v.cfg.pages[0].clone(); 2];
        for w in [crate::MIN_WIDTH - 16.0, 960.0, 1000.0, 1600.0] {
            let m = v.modes_layout(View::area(Size { w, h: 680.0 }));
            let (card, delete) = (m.cards[0], m.delete.unwrap());
            assert!(delete.x + delete.w <= card.x + card.w + 0.01, "寬度 {w}：超出模式卡片的右緣");
            assert!(m.name.w >= 180.0 && m.name.x + m.name.w < delete.x);
        }
    }

    /// 「瀏海」與「模組選項」頁：同一欄裡，控制項不可以疊到下一個（主題按鈕曾經蓋到強調色）。
    #[test]
    fn content_stops_growing_in_a_wide_window() {
        assert_eq!(View::area(Size { w: 1000.0, h: 680.0 }).w, 1000.0 - SIDEBAR - 2.0 * PAD);
        assert_eq!(View::area(Size { w: 1920.0, h: 1040.0 }).w, MAX_CONTENT);
        assert_eq!(View::area(Size { w: 3840.0, h: 2100.0 }).w, MAX_CONTENT);
    }

    #[test]
    fn controls_do_not_overlap() {
        let mut v = View::load();
        // 不受這台電腦的設定檔影響
        v.cfg = Config::default();
        v.scroll = 0.0;
        for size in [Size { w: 1000.0, h: 680.0 }, Size { w: crate::MIN_WIDTH - 16.0, h: crate::MIN_HEIGHT - 40.0 }] {
            let area = View::area(size);
            for l in [v.capsule_layout(area), v.options_layout(area)] {
                for (card, title, rows) in &l.sections {
                    for (i, (label, control, r)) in rows.iter().enumerate() {
                        assert!(r.x >= card.x && r.x + r.w <= card.x + card.w, "{title}／{label} 超出卡片");
                        let bottom = match control {
                            Control::Themes => View::theme_rects(*r).iter().map(|b| b.y + b.h).fold(0.0, f32::max),
                            _ => r.y + r.h,
                        };
                        let next = rows.get(i + 1).map_or(card.y + card.h, |(_, c, r)| if matches!(c, Control::Themes) { r.y - 30.0 } else { r.y });
                        assert!(bottom + 4.0 <= next, "{title}／{label} 疊到下一列");
                    }
                }
            }
            v.cfg.pages = vec![v.cfg.pages[0].clone(); MAX_PAGES];
            let full = v.modes_layout(area);
            assert!(full.swatches[7].y + full.swatches[7].h + 4.0 <= size.h, "模式滿了時色票超出視窗：{}", size.h);
            v.cfg = Config::default();
            let m = v.modes_layout(area);
            assert!(m.swatches[7].x + m.swatches[7].w < m.pool[0].x, "色票疊到模組清單");
            assert!(m.delete.is_none_or(|d| d.x + d.w < m.pool[0].x), "刪除按鈕疊到模組清單");
            let widgets: String = (0..12).map(|i| format!("[module.widget-p{i}]\n")).collect();
            v.cfg = config::from_table(&ovelo_api::config::parse(&widgets).unwrap()).0;
            let pool = v.modes_layout(area).pool;
            assert_eq!(pool.len(), modules::INFO.len() + 12);
            assert!(pool.iter().all(|r| r.y + r.h <= size.h && r.h >= 20.0), "外掛很多時清單超出視窗：{}", size.h);
            assert!(pool.windows(3).all(|r| r[0].y + r[0].h < r[2].y), "清單上下重疊");
            v.cfg = Config::default();
        }
    }

    /// 「模組選項」頁的預設值、範圍、說明都要和預設設定檔一致，否則畫面上看到的跟實際不同。
    #[test]
    fn module_options_match_default_config() {
        let root = ovelo_api::config::parse(config::DEFAULT_CONFIG).unwrap();
        let (cfg, errors) = config::from_table(&root);
        assert!(errors.is_empty(), "{errors:?}");
        for (id, opts) in MODULE_OPTIONS {
            assert!(SECTIONS.contains(&format!("module.{id}").as_str()), "SECTIONS 少了 module.{id}");
            assert!(modules::INFO.iter().any(|(i, _, _)| i == id), "{id} 不是模組");
            let table = cfg.module_table(id);
            for (key, _, opt) in *opts {
                assert!(option_comment(&format!("module.{id}"), key).is_some(), "預設設定檔沒有 [module.{id}] {key} 的說明");
                match *opt {
                    Opt::Alarms => assert_eq!(table.str_array(key).unwrap(), Some(vec![]), "[module.{id}] {key}"),
                    Opt::Bool(d) => assert_eq!(table.bool(key).unwrap(), Some(d), "[module.{id}] {key}"),
                    Opt::Int(d, lo, hi, _) => {
                        assert_eq!(table.int(key).unwrap(), Some(i64::from(d)), "[module.{id}] {key}");
                        assert!(lo <= d && d <= hi);
                    }
                }
            }
        }
    }

    /// 沒指定顏色的模式跟著強調色：重寫模式時不可以多寫一個 color。
    #[test]
    fn modes_without_a_color_keep_following_the_accent() {
        let mut v = View::load();
        v.cfg = Config::default();
        let page = |color| config::Page { name: Some("a".into()), label: Some("甲".into()), color, modules: vec!["clock".into()] };
        v.cfg.pages = vec![page(None), page(Some(0x60A5FA))];
        let keys = |d: &Draft| page_entries(d).iter().map(|(k, _)| *k).collect::<Vec<_>>();
        let drafts = v.drafts();
        assert_eq!(keys(&drafts[0]), ["name", "modules"]);
        assert_eq!(page_entries(&drafts[1])[1], ("color", "\"#60A5FA\"".to_owned()));
    }

    #[test]
    fn saving_replaces_the_file_in_one_step() {
        let dir = std::env::temp_dir().join(format!("ovelo-save-{}", std::process::id()));
        let p = dir.join("config.toml");
        save_source(&p, "a = 1\n").unwrap(); // 還沒有資料夾，也沒有檔案
        save_source(&p, "a = 2\n").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a = 2\n");
        {
            // 換不過去（別的程式不讓人取代）：舊的內容完整留著，也不留下暫存檔
            use std::os::windows::fs::OpenOptionsExt as _;
            let _held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&p).unwrap();
            let e = save_source(&p, "a = 3\n").unwrap_err();
            assert!(config::why(&e).contains("正被別的程式使用"), "{e}");
        }
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a = 2\n");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn never_writes_over_changes_made_elsewhere() {
        let seen = "[page.p1]\nname = \"工作\"\n";
        assert!(may_write(seen, seen).is_ok());
        assert!(may_write("", "").is_ok(), "還沒有設定檔");
        assert!(may_write("[page.p1]\nname = \"改過\"\n", seen).is_err());
        let broken = "[page.p1\n";
        let msg = may_write(broken, broken).unwrap_err();
        assert!(msg.starts_with("設定檔第 ") && msg.contains("先用記事本修好"), "{msg}");
    }

    #[test]
    fn alarm_steps_wrap() {
        for k in 0..7 {
            assert_eq!(alarm_hit(alarm_cell(k) + 14.0), Some(k));
        }
        assert_eq!(alarm_cell(6) + 28.0, ALARM_W);
        assert_eq!(alarm_hit(3.0 * 28.0 + ALARM_GAP / 2.0), None, "小時和分鐘中間的空隙");
        assert_eq!((alarm_hit(-1.0), alarm_hit(ALARM_W)), (None, None));
        // 「＋ 新增」整塊都點得到，包含刪除鈕左邊的空隙
        assert!(alarm_add_hit(alarm_cell(3)) && alarm_add_hit(alarm_cell(6) - ALARM_GAP / 2.0) && alarm_add_hit(ALARM_W - 1.0));
        assert!(!alarm_add_hit(alarm_cell(3) - 1.0) && !alarm_add_hit(ALARM_W));
        assert_eq!(alarm_step(7 * 60 + 30, 0), Some(6 * 60 + 30));
        assert_eq!(alarm_step(30, 0), Some(23 * 60 + 30), "0 點往前是 23 點");
        assert_eq!(alarm_step(23 * 60, 2), Some(0));
        assert_eq!(alarm_step(7 * 60 + 55, 5), Some(7 * 60), "分鐘循環、不進位");
        assert_eq!(alarm_step(7 * 60, 3), Some(7 * 60 + 55));
        assert_eq!(alarm_step(7 * 60 + 7, 3), Some(7 * 60 + 5), "不是 5 的倍數時先對齊");
        assert_eq!(alarm_step(7 * 60 + 7, 5), Some(7 * 60 + 10));
        assert_eq!(alarm_step(7 * 60, 1), None);
    }

    /// 存模式時會重新編號，儀表板要繼續顯示同一個模式。
    #[test]
    fn dashboard_follows_its_mode() {
        let view = |mode: &str, names: [&str; 3]| {
            let mut v = View::load();
            v.cfg = Config::default();
            v.cfg.dashboard.mode = mode.to_owned();
            v.cfg.pages = names
                .map(|n| config::Page { name: Some(n.to_owned()), label: None, color: None, modules: Vec::new() })
                .into();
            v
        };
        let after = |v: &View, remove: Option<usize>| {
            let mut d = v.drafts();
            if let Some(i) = remove {
                d.remove(i);
            }
            dashboard_mode(&v.cfg, &d)
        };
        let v = view("p2", ["p1", "p2", "p3"]);
        assert_eq!(after(&v, None), None);
        assert_eq!(after(&v, Some(0)).as_deref(), Some("p1"), "刪掉前面的模式");
        assert_eq!(after(&v, Some(1)).as_deref(), Some(""), "刪掉儀表板的模式：改用第一個");
        assert_eq!(after(&v, Some(2)), None, "刪掉後面的模式");
        let v = view("work", ["home", "work", "music"]);
        assert_eq!(after(&v, None).as_deref(), Some("p2"), "手寫的名稱");
        assert_eq!(after(&view("", ["p1", "p2", "p3"]), Some(0)), None);
        assert_eq!(after(&view("nosuch", ["p1", "p2", "p3"]), Some(0)), None);
    }

    #[test]
    fn theme_names_stay_readable() {
        for (name, colors) in THEMES {
            for (own_name, own) in THEMES {
                let picked = if readable_on(colors[0], own[2], own[0]) == Color::Text { own[2] } else { own[0] };
                assert!(ovelo_api::contrast(picked, colors[0]) >= 4.5, "目前是「{own_name}」時，看不清楚「{name}」");
            }
        }
    }

    #[test]
    fn every_theme_is_readable_with_every_accent() {
        for (name, [background, surface, text, text_dim, border]) in THEMES {
            let t = Theme { background, surface, text, text_dim, border, ..Theme::default() };
            let least = |c: u32| ovelo_api::contrast(c, background).min(ovelo_api::contrast(c, surface));
            assert!(least(text) >= 7.0 && least(text_dim) >= 4.5, "{name}：文字");
            for c in PALETTE.into_iter().chain([t.danger]) {
                assert!(least(t.readable(c)) >= 4.5, "{name}：{c:06X} 變成 {:06X}", t.readable(c));
                if !t.is_light() {
                    assert_eq!(t.readable(c), c, "{name}：深色主題不改顏色");
                }
            }
        }
    }

    #[test]
    fn hotkey_choices_are_valid() {
        for (v, _) in HOTKEYS {
            assert!(crate::hotkey::parse(v).is_ok(), "{v}");
        }
    }

    /// 設定裡的螢幕沒接上：膠囊其實在主螢幕、儀表板不會出現，不可以顯示成最後一個螢幕。
    #[test]
    fn missing_monitors_are_not_shown_as_the_last_one() {
        let mut v = View::load();
        v.cfg = Config::default();
        v.monitors = 2;
        let mut shown = |capsule, dashboard| {
            v.cfg.capsule.monitor = capsule;
            v.cfg.dashboard.monitor = dashboard;
            let l = v.capsule_layout(View::area(Size { w: 1000.0, h: 680.0 }));
            let mut found = l.sections.iter().flat_map(|(_, _, rows)| rows).filter_map(|(_, c, _)| match *c {
                Control::Step { key: "monitor", value, hi, .. } => Some((value, hi)),
                _ => None,
            });
            (found.next().unwrap(), found.next().unwrap())
        };
        assert_eq!(shown(2, 2), ((2, 2), (2, 2)));
        let (capsule, (value, hi)) = shown(5, 6);
        assert_eq!(capsule, (0, 2));
        assert!(value > hi, "畫成「未接上」");
    }
}
