// 不開主控台視窗
#![windows_subsystem = "windows"]

mod clock;
mod config;
mod corner;
mod dashboard;
mod drag;
mod dragdrop;
mod fullscreen;
mod gfx;
mod hotkey;
mod ipc;
mod layout;
mod modules;
mod monitors;
mod spring;
mod tooltip;
mod trace;
mod tray;

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use ovelo_api::{Badge, Color, Context, Event, MAX_TIMERS, Module, Placement, RICH_ACTIVITY, Waker};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateRectRgnIndirect, ScreenToClient, SetWindowRgn,
};
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::DataExchange::{AddClipboardFormatListener, RemoveClipboardFormatListener};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::Ime::ImmDisableIME;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Error, Result, w};

use config::Config;
use gfx::{Gfx, SlotVisual};
use layout::{Geometry, Layout, Shape, panel_size};
use spring::{Spring, Track, motion_on};

// ── 互動參數 ─────────────────────────────────────────────
/// 展開時高度比寬度晚開始；收合時寬度比高度晚開始（CLAUDE.md 第 7 節）。
const OPEN_HEIGHT_LAG: f32 = 0.05;
const CLOSE_WIDTH_LAG: f32 = 0.04;
/// 設定檔變更後等多久才重新載入。編輯器存檔時常連續觸發好幾次，等它寫完。
const CONFIG_DEBOUNCE_MS: u32 = 120;
/// 設定檔套用成功／失敗時，即時活動顯示多久。
const CONFIG_OK_MS: u32 = 2200;
const CONFIG_ERROR_MS: u32 = 4000;

// ── 計時器 id ────────────────────────────────────────────
const TIMER_EXPAND: usize = 1;
const TIMER_COLLAPSE: usize = 2;
const TIMER_REGION: usize = 3;
const TIMER_CONFIG: usize = 4;
const TIMER_ACTIVITY: usize = 5;
/// 右下角卡片：顯示時間到（開始滑出）、滑出動畫播完（銷毀視窗）。都是一次性。
const TIMER_CORNER: usize = 6;
const TIMER_CORNER_DONE: usize = 7;
/// 按鈕提示：滑鼠停在同一個按鈕上一陣子才顯示。只在面板展開、滑鼠在按鈕上時計時。
const TIMER_TOOLTIP: usize = 8;
/// 面板收合一陣子後，把繪圖快取（字形等）佔的記憶體還給系統。一次性；這段時間內再展開就取消，連續開關時不會反覆重建快取。
const TIMER_TRIM: usize = 9;
/// 收合膠囊上的時間換分鐘（`[capsule] clock`；沒開就不存在）。
const TIMER_CLOCK: usize = 10;
const TRIM_DELAY_MS: u32 = 10_000;
/// 系統說「離開全螢幕」時視窗常常還沒縮好，隔一下再看一次。只在收到通知後跑，最多 `fullscreen::RECHECK_MS` 那幾次。
const TIMER_FULLSCREEN: usize = 11;
/// 模組計時器：BASE + 模組代號 × 16 + 模組自訂 id。
const TIMER_MODULE_BASE: usize = 0x1000;

// ── 自訂訊息 ─────────────────────────────────────────────
/// DPI 或螢幕改變時用 PostMessage 延後處理，避免在 SetWindowPos 期間重入。
const WM_APP_RELAYOUT: u32 = WM_APP + 1;
/// 模組的背景執行緒呼叫 Waker::wake。wParam 為模組代號。
const WM_APP_WAKE: u32 = WM_APP + 2;
/// 設定檔有變動。
const WM_APP_CONFIG: u32 = WM_APP + 3;
/// 繪製或提交失敗，重建整條繪製管線。
const WM_APP_RECOVER: u32 = WM_APP + 4;
/// AppBar 通知（全螢幕程式開啟／關閉）。
const WM_APP_APPBAR: u32 = WM_APP + 5;
/// 本機 API 收到請求（內容在 ipc::take_inbound）。
const WM_APP_NOTIFY: u32 = WM_APP + 6;
/// 右下角卡片被點了：收回。
const WM_APP_CORNER_CLICK: u32 = WM_APP + 7;
/// 系統匣圖示的滑鼠事件。
const WM_APP_TRAY: u32 = WM_APP + 8;
/// 儀表板視窗被點擊（lParam 是儀表板視窗內的像素座標）。
const WM_APP_DASH_CLICK: u32 = WM_APP + 9;
/// 儀表板視窗收到滾輪（wParam、lParam 同 WM_MOUSEWHEEL）。
const WM_APP_DASH_WHEEL: u32 = WM_APP + 10;
/// 滑鼠在儀表板視窗裡移動（wParam 1，lParam 是視窗內座標）或離開（wParam 0）。
const WM_APP_DASH_HOVER: u32 = dashboard::HOVER_MSG;
/// 檔案拖進來（wParam 是 dragdrop::ENTER／LEAVE／DROP）。用 SendMessage 送，回傳非 0 代表接受。
const WM_APP_DRAG: u32 = WM_APP + 20;
/// 檔案總管重新啟動時系統廣播的訊息 id（執行時才知道），收到要重新註冊 AppBar。
static WM_TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
/// 全螢幕期間累積的通知，離開後的摘要顯示多久。
const DEFERRED_SUMMARY_MS: u32 = 5000;
/// windows crate 把它放在 UI_Controls 模組；為了一個常數開啟整個 feature 不划算，直接定義。
const WM_MOUSELEAVE: u32 = 0x02A3;

/// 膠囊的三種狀態（CLAUDE.md 第 7 節）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    /// 小膠囊。
    Collapsed,
    /// 往兩側拉長顯示一行訊息，數秒後自動收回。
    Activity,
    /// 完整面板。
    Expanded,
}

/// 一個執行中的模組。
struct Slot {
    /// 模組代號：建立時遞增配發，終生不變。計時器 id 與 Waker 用它來找模組，
    /// 這樣設定檔重新排序模組時，進行中的計時器與背景執行緒不會送錯對象。
    token: usize,
    module: Box<dyn Module>,
    visual: SlotVisual,
    dirty: bool,
    /// 儀表板上的那一份要重畫（和面板分開記：面板收著時儀表板照樣畫，展開時面板還是要畫）。
    dash_dirty: bool,
    /// 目前有設定的計時器（第 n 位代表 id n）。
    timers: u16,
    /// 這個模組要的標記，和設定的先後（數字越大越新）。膠囊只有一個標記位置，由 [`App::pick_badge`] 決定顯示誰的。
    badge: Badge,
    badge_seq: u64,
}

fn module_timer_id(token: usize, id: u8) -> usize {
    TIMER_MODULE_BASE + token * MAX_TIMERS as usize + id as usize
}

/// 模組要求顯示的即時活動：文字、圓點顏色、顯示多久（0 = 停留到使用者展開面板看過為止）、
/// 點了要通知哪個模組代號（`Context::show_action`）。
type ActivityRequest = (String, Color, u32, Option<usize>);

/// 正在顯示的即時活動。
struct ActiveNotice {
    text: String,
    color: Color,
    /// 停留到使用者展開面板看過為止（例如「Claude 需要你回應」），沒有自動收回的時間。
    sticky: bool,
    /// 大型即時活動（卡片）：由這個模組代號的 `draw_activity` 畫，膠囊展開成 `layout.rich`。
    rich: Option<usize>,
    /// 點了要通知哪個模組代號；有的話，收合時滑鼠移上去不展開面板，才點得到。
    action: Option<usize>,
}

/// 模組要求的大型即時活動：模組代號、顯示多久、位置。
type RichRequest = (usize, u32, Placement);

/// 副螢幕儀表板（`[dashboard]`）：只在開啟、而且那個螢幕存在時才有。
struct Dash {
    hwnd: HWND,
    /// 繪製用的 DPI（螢幕 DPI × 放大倍數）。
    dpi: u32,
    /// 各模組在儀表板裡的位置（以 `dpi` 換算的 DIP），和 `tokens` 一一對應。
    rects: Vec<ovelo_api::Rect>,
    tokens: Vec<usize>,
    /// 排版依據：模組大小、螢幕工作區域、螢幕 DPI、主題。都沒變就不重建（設定視窗每點一下都會觸發重新載入）。
    key: DashKey,
}

type DashKey = (Vec<ovelo_api::Size>, RECT, u32, ovelo_api::Theme);

/// 右下角卡片視窗：只在顯示期間存在。
struct CornerCard {
    hwnd: HWND,
    token: usize,
    /// 正在滑出（TIMER_CORNER_DONE 到了就銷毀）。
    closing: bool,
}

/// 核心提供給模組的 Context。
struct ModuleCx<'a> {
    hwnd: HWND,
    token: usize,
    visible: bool,
    dirty: &'a mut bool,
    dash_dirty: &'a mut bool,
    timers: &'a mut u16,
    activity: &'a mut Option<ActivityRequest>,
    rich: &'a mut Option<RichRequest>,
    /// 這個模組自己的標記與設定順序；`seq` 是全域的遞增計數。
    slot_badge: &'a mut Badge,
    slot_seq: &'a mut u64,
    seq: &'a mut u64,
    badge_dirty: &'a mut bool,
    caption: &'a mut String,
    caption_dirty: &'a mut bool,
    backdrop: Option<ovelo_api::Backdrop>,
}

impl Context for ModuleCx<'_> {
    fn request_redraw(&mut self) {
        *self.dirty = true;
        *self.dash_dirty = true;
    }

    fn set_timer(&mut self, id: u8, ms: u32) -> bool {
        if !self.visible || id >= MAX_TIMERS {
            return false;
        }
        unsafe { SetTimer(Some(self.hwnd), module_timer_id(self.token, id), ms.max(1), None) };
        *self.timers |= 1 << id;
        true
    }

    fn kill_timer(&mut self, id: u8) {
        if id < MAX_TIMERS && *self.timers & (1 << id) != 0 {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), module_timer_id(self.token, id));
            }
            *self.timers &= !(1 << id);
        }
    }

    fn waker(&self) -> Waker {
        Waker::new(self.hwnd, WM_APP_WAKE, self.token)
    }

    fn show_activity(&mut self, text: &str, color: Color, duration_ms: u32) {
        *self.activity = Some((text.to_owned(), color, duration_ms, None));
    }

    fn show_action(&mut self, text: &str, color: Color, duration_ms: u32) {
        *self.activity = Some((text.to_owned(), color, duration_ms, Some(self.token)));
    }

    fn show_rich_activity(&mut self, duration_ms: u32, placement: Placement) {
        *self.rich = Some((self.token, duration_ms, placement));
    }

    fn set_badge(&mut self, text: &str) {
        if self.slot_badge.set(text) {
            *self.seq += 1;
            *self.slot_seq = *self.seq;
            *self.badge_dirty = true;
        }
    }

    fn backdrop(&self) -> Option<ovelo_api::Backdrop> {
        self.backdrop.clone()
    }

    fn set_caption(&mut self, text: &str) {
        if self.caption != text {
            self.caption.clear();
            self.caption.push_str(text);
            *self.caption_dirty = true;
        }
    }

    fn take_dropped_files(&mut self) -> Vec<std::path::PathBuf> {
        dragdrop::take_dropped()
    }
}

struct App {
    hwnd: HWND,
    gfx: Gfx,
    layout: Layout,
    config: Config,
    /// 顯示在面板下方的設定檔錯誤。
    error: Option<String>,
    slots: Vec<Slot>,
    next_token: usize,
    target: Target,
    /// 模組是否看得到。展開動畫開始前設為 true，收合動畫開始後設為 false。
    visible: bool,
    /// 正在顯示的即時活動。
    activity: Option<ActiveNotice>,
    /// 模組在事件處理中要求的即時活動，處理完事件後才開始顯示。
    pending_activity: Option<ActivityRequest>,
    /// 模組在事件處理中要求的大型即時活動。
    pending_rich: Option<RichRequest>,
    spring_open: Spring,
    spring_close: Spring,
    /// 四條軌道依序為：左緣、右緣、下緣、圓角。
    tracks: [Track; 4],
    anim_start: Instant,
    tracking_mouse: bool,
    /// 按鈕提示；第一次需要時才建立 tooltip 視窗。
    tip: tooltip::Tooltip,
    expand_pending: bool,
    recovering: bool,
    /// 是否已註冊接收全螢幕通知（設定 hide_in_fullscreen 為 true 時）。
    appbar: bool,
    /// 有程式在膠囊這台螢幕上全螢幕：視窗已隱藏，不繪製、不計時。
    fullscreen: bool,
    /// 收到「離開全螢幕」後，已經再看過幾次（見 `leave_fullscreen_if_uncovered`）。
    fullscreen_tries: usize,
    /// 全螢幕期間被延後的通知數量，以及最後一則。
    deferred: u32,
    deferred_last: Option<(String, Color)>,
    /// 使用者點了瀏海把面板固定住：滑鼠離開也不收合，再點一下才收回。
    pinned: bool,
    /// 收合膠囊右側的標記（模組用 set_badge 設定）。
    badge: Badge,
    /// 標記改變了還沒畫（全螢幕期間只記住，恢復時畫一次）。
    badge_dirty: bool,
    /// 模組提供的膠囊文字（歌名）與是否要重畫背景。
    caption: String,
    caption_dirty: bool,
    /// 收合膠囊上的時間；沒開 `[capsule] clock` 時是空的。
    clock: String,
    /// 比對時間有沒有換用的緩衝區，每分鐘重複使用。
    clock_next: String,
    /// 時鐘模組的 12 小時制設定。
    hour12: bool,
    /// 目前註冊的全域快捷鍵文字；None = 還沒註冊過。
    hotkey: Option<String>,
    /// 標記設定順序的計數（見 Slot::badge_seq）。
    badge_seq: u64,
    /// 右下角卡片視窗（只在顯示期間存在）。
    corner: Option<CornerCard>,
    /// 副螢幕儀表板（只在開啟時存在）。
    dash: Option<Dash>,
    /// 目前的頁面（`config.pages` 的索引）。只靠使用者點膠囊上的點點切換，不記到下次啟動。
    page: usize,
    /// 目前頁面上的模組在 `slots` 裡的索引，依面板上的順序。和 `layout.slots` 一一對應。
    shown: Vec<usize>,
    /// 是否已註冊剪貼簿監聽（有模組要 `Event::ClipboardChanged` 時才註冊）。
    clipboard: bool,
    /// 檔案拖進、拖出的狀態（見 drag.rs）。
    drag: drag::State,
}

impl App {
    fn new(hwnd: HWND, config: Config, errors: Vec<String>, device: Option<gfx::DevicePrefetch>) -> Result<Self> {
        let spring_close = Spring::new(0.35, 1.0);
        let gfx = Gfx::new(hwnd, &config.theme, device)?;
        let mut app = App {
            hwnd,
            gfx,
            layout: Layout::compute(RECT::default(), 96, &[], false, ovelo_api::Size::default(), Geometry::default()),
            config: Config::default(),
            error: None,
            slots: Vec::new(),
            next_token: 0,
            target: Target::Collapsed,
            visible: false,
            activity: None,
            pending_activity: None,
            pending_rich: None,
            spring_open: Spring::new(0.45, 0.75),
            spring_close,
            tracks: [Track::still(0.0, spring_close); 4],
            anim_start: Instant::now(),
            tracking_mouse: false,
            tip: tooltip::Tooltip::new(hwnd),
            expand_pending: false,
            recovering: false,
            appbar: false,
            fullscreen: false,
            fullscreen_tries: 0,
            deferred: 0,
            deferred_last: None,
            pinned: false,
            badge: Badge::default(),
            badge_dirty: false,
            caption: String::new(),
            caption_dirty: false,
            clock: String::with_capacity(16),
            clock_next: String::with_capacity(16),
            hour12: false,
            hotkey: None,
            badge_seq: 0,
            corner: None,
            dash: None,
            page: 0,
            shown: Vec::new(),
            clipboard: false,
            drag: drag::State::default(),
        };
        app.apply_config(config, errors, false)?;
        trace::mark("建立模組");
        Ok(app)
    }

    // ── 設定 ──────────────────────────────────────────────

    /// 套用新設定：主題、模組清單與各模組設定。`relayout` 為 false 時由呼叫端自行排版（啟動時）。
    fn apply_config(&mut self, cfg: Config, mut errors: Vec<String>, relayout: bool) -> Result<()> {
        if cfg.theme != self.config.theme {
            self.gfx.set_theme(&cfg.theme)?;
        }

        // 依新清單重建模組：已存在的沿用（保留狀態），新的建立，移除的停掉計時器
        let mut old: Vec<Option<Slot>> = std::mem::take(&mut self.slots).into_iter().map(Some).collect();
        let mut fresh = Vec::new();
        for id in &cfg.enabled {
            if self.slots.iter().any(|s| s.module.id() == id) {
                errors.push(format!("[modules] enabled 裡的「{id}」重複了"));
                continue;
            }
            if let Some(slot) = old.iter_mut().find(|s| s.as_ref().is_some_and(|s| s.module.id() == id)) {
                self.slots.push(slot.take().expect("剛確認過"));
            } else if let Some(module) = modules::create(id) {
                let token = self.next_token;
                self.next_token += 1;
                self.slots.push(Slot { token, module, visual: self.gfx.add_slot()?, dirty: true, dash_dirty: true, timers: 0, badge: Badge::default(), badge_seq: 0 });
                fresh.push(token);
            } else {
                errors.push(format!(
                    "找不到模組「{id}」，目前可用：{}；外掛區塊寫成 widget-<名稱>（小寫英文、數字、-）",
                    modules::AVAILABLE.join("、")
                ));
            }
        }
        for slot in old.into_iter().flatten() {
            self.kill_module_timers(&slot);
            self.gfx.remove_slot(&slot.visual);
            // 被移除的模組有標記：重新挑一個顯示（沒有就清掉），免得留下過期的值
            if !slot.badge.is_empty() {
                self.badge_dirty = true;
            }
        }
        for slot in &mut self.slots {
            if let Err(e) = slot.module.configure(&cfg.module_table(slot.module.id())) {
                errors.push(e);
            }
        }

        ipc::set_enabled(self.slots.iter().map(|s| s.module.id()));

        // 全域快捷鍵：文字變了才重新註冊
        if self.hotkey.as_deref() != Some(cfg.hotkey.as_str()) {
            let key = hotkey::parse(&cfg.hotkey).ok().flatten();
            if let Err(e) = hotkey::set(self.hwnd, key, &cfg.hotkey) {
                errors.push(e);
            }
            self.hotkey = Some(cfg.hotkey.clone());
        }

        self.error = match errors.len() {
            0 => None,
            1 => Some(errors.swap_remove(0)),
            n => Some(format!("{}（還有 {} 個問題）", errors.swap_remove(0), n - 1)),
        };
        self.config = cfg;
        self.page = self.page.min(self.config.pages.len().saturating_sub(1));
        self.sync_shown();
        self.sync_fullscreen_watch()?;
        self.hour12 = self.config.module_table("clock").bool("hour12").ok().flatten().unwrap_or(false);
        self.sync_clock();

        if relayout {
            self.relayout()?;
            // 新加入的模組要馬上收到第一個事件（開著是 Shown，收著是 Hidden），
            // 才能取得 Waker、啟動背景工作；否則要等使用者展開過一次面板才會開始運作
            for token in fresh {
                let on_page = self.shown.iter().any(|&i| self.slots[i].token == token);
                let event = if self.visible && on_page { Event::Shown } else { Event::Hidden };
                self.dispatch_token(token, event);
            }
            self.flush()?;
            self.sync_dash()?;
            self.sync_inputs();
        }
        Ok(())
    }

    /// 啟動完成後呼叫：每個模組都先收到一次 Hidden（面板此時是收著的），
    /// 需要背景工作的模組（例如音樂）可以在這裡取得 Waker 開始監聽，不必等第一次展開。
    fn start_modules(&mut self) -> Result<()> {
        self.dispatch_all(Event::Hidden);
        self.flush()?;
        self.sync_inputs();
        self.sync_dash()
    }

    /// 只在有模組需要時才向系統註冊（剪貼簿監聽、檔案拖放），不需要了就取消。啟動後與模組清單改變時呼叫。
    fn sync_inputs(&mut self) {
        let want = self.slots.iter().any(|s| s.module.watches_clipboard());
        if want != self.clipboard {
            let done = unsafe {
                if want { AddClipboardFormatListener(self.hwnd) } else { RemoveClipboardFormatListener(self.hwnd) }
            };
            if done.is_ok() {
                self.clipboard = want;
            }
        }
        self.sync_drop_target();
    }

    fn on_clipboard(&mut self) -> Result<()> {
        for i in 0..self.slots.len() {
            if self.slots[i].module.watches_clipboard() {
                self.dispatch(i, Event::ClipboardChanged);
            }
        }
        self.flush()
    }

    fn reload_config(&mut self) -> Result<()> {
        match config::load(&config::path()) {
            Ok((cfg, errors)) => {
                // 編輯器有時只是碰了一下檔案，內容沒變就不重排
                if cfg == self.config && errors.is_empty() && self.error.is_none() {
                    return Ok(());
                }
                self.apply_config(cfg, errors, true)?;
                if self.error.is_some() {
                    self.start_activity("設定有問題，滑到這裡查看".into(), Color::Danger, CONFIG_ERROR_MS)
                } else {
                    // 設定視窗開著時，修改是使用者在設定視窗裡做的，每點一下就跳一次通知太吵
                    let from_settings = unsafe { FindWindowW(w!("OveloSettings"), None) }.is_ok();
                    if from_settings { self.gfx.commit() } else { self.start_activity("設定已套用".into(), Color::Accent, CONFIG_OK_MS) }
                }
            }
            Err(e) => {
                // 語法錯誤：沿用上一次正確的設定，只顯示錯誤
                if self.error.as_deref() != Some(e.as_str()) {
                    self.error = Some(e);
                    self.relayout()?;
                }
                self.start_activity("設定檔有誤，滑到這裡查看".into(), Color::Danger, CONFIG_ERROR_MS)
            }
        }
    }

    // ── 排版 ──────────────────────────────────────────────

    /// 依選定螢幕（`[capsule] monitor`）的位置與 DPI、模組大小重新排版。只在啟動、DPI／螢幕改變、設定改變時執行。
    fn relayout(&mut self) -> Result<()> {
        unsafe {
            let (monitor, monitor_rect) = monitors::pick(self.config.capsule.monitor);
            let (mut dpi_x, mut dpi_y) = (96, 96);
            GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y)?;

            // 視窗要放得下最大的那一頁：切換頁面時只播 clip 動畫，不改視窗大小
            let footer = self.error.is_some();
            let mut room = ovelo_api::Size::default();
            for page in &self.config.pages {
                let sizes: Vec<_> = page
                    .modules
                    .iter()
                    .filter_map(|id| self.slots.iter().find(|s| s.module.id() == id))
                    .map(|s| s.module.size())
                    .collect();
                let p = panel_size(&sizes, footer);
                room = ovelo_api::Size { w: room.w.max(p.w), h: room.h.max(p.h) };
            }
            let sizes: Vec<_> = self.shown.iter().map(|&i| self.slots[i].module.size()).collect();
            let cap = &self.config.capsule;
            let geo = Geometry { width: cap.width as f32, top: cap.top as f32 };
            self.layout = Layout::compute(monitor_rect, dpi_x, &sizes, footer, room, geo);
            for (n, &i) in self.shown.iter().enumerate() {
                if self.slots[i].module.anchor_top() {
                    self.layout.anchor_top(n);
                }
                if self.slots[i].module.fill_card() {
                    self.layout.fill_card(n);
                }
            }
            let l = &self.layout;
            SetWindowPos(self.hwnd, Some(HWND_TOPMOST), l.win_x, l.win_y, l.win_w, l.win_h, SWP_NOACTIVATE)?;
        }
        // 膠囊的文字要依標記的寬度讓位，所以先決定標記
        self.badge = self.pick_badge();
        self.draw_background(self.pinned)?;
        for (i, slot) in self.slots.iter_mut().enumerate() {
            match self.shown.iter().position(|&s| s == i) {
                Some(n) => {
                    self.gfx.place_slot(&mut slot.visual, &self.layout, self.layout.slots[n])?;
                    // 底層 visual 鋪滿整張等高卡片（模組本身在卡片裡垂直置中，可能比較矮）
                    self.gfx.place_backdrop(&mut slot.visual, &self.layout, self.layout.cards[n])?;
                    slot.dirty = true;
                }
                None => self.gfx.park_slot(&mut slot.visual)?,
            }
        }
        self.draw_dirty()?;
        // 標記先畫：即時活動的文字要讓位給它
        self.gfx.place_badge(&self.layout)?;
        self.gfx.draw_badge(&self.layout, self.badge.as_str())?;
        self.badge_dirty = false;
        self.gfx.place_activity(&self.layout)?;
        if let Some(a) = &self.activity {
            self.gfx.draw_activity(&self.layout, &a.text, a.color, self.target == Target::Expanded)?;
        }
        // 卡片：依新版面重建；畫它的模組已被移除的話直接結束
        self.gfx.hide_rich();
        if let Some(token) = self.activity.as_ref().and_then(|a| a.rich) {
            match self.slots.iter_mut().find(|s| s.token == token) {
                Some(slot) => self.gfx.show_rich(&self.layout, slot.module.as_mut(), self.spring_open)?,
                None => {
                    self.activity = None;
                    self.kill_timer(TIMER_ACTIVITY);
                    if self.target == Target::Activity {
                        self.target = Target::Collapsed;
                    }
                }
            }
        }

        // 排版後直接停在目前的目標狀態，不播動畫。
        let shape = self.shape_of(self.target);
        let spring = self.spring_close;
        self.tracks = [shape.left, shape.right, shape.bottom, shape.radius].map(|v| Track::still(v, spring));
        self.gfx.set_shape(shape, self.layout.border)?;
        self.set_hit_region(self.target);
        self.gfx.commit()
    }

    /// 繪製管線出錯（顯示卡驅動重置、DWM 重啟…）時重建，模組狀態保留。
    /// 先只重建繪圖層（不洩漏）；還是失敗才整條連合成層一起重建（會洩漏少量 handle，見 gfx::dispose）。
    fn recover(&mut self) -> Result<()> {
        if self.recovering {
            return Ok(());
        }
        self.recovering = true;
        // 卡片視窗的 surface 綁在舊裝置上：直接收掉，不重建（卡片是當下的狀態）
        self.corner_destroy();
        // 儀表板也綁在舊裝置上：拆掉，重建成功後再開（視窗一起重建，避免對同一個視窗重複建立 target 而洩漏）
        let _ = self.close_dash_window();
        let theme = self.config.theme;
        let mut result = self.gfx.recreate_renderer(&theme).and_then(|()| self.relayout());
        if result.is_err() {
            result = (|| {
                self.gfx.release_target();
                let old = std::mem::replace(&mut self.gfx, Gfx::new(self.hwnd, &theme, None)?);
                for slot in &mut self.slots {
                    slot.visual = self.gfx.add_slot()?;
                }
                // 舊的模組 visual 已經換掉，現在才能把舊管線清乾淨
                old.dispose();
                if self.activity.as_ref().is_some_and(|a| a.rich.is_none()) {
                    self.gfx.show_activity(true)?;
                }
                self.relayout()
            })();
        }
        self.recovering = false;
        result.and_then(|()| self.sync_dash())
    }

    // ── 模組 ──────────────────────────────────────────────

    /// 第 `index` 個模組在儀表板上（一直看得到）。
    fn on_dash(&self, index: usize) -> bool {
        self.dash.as_ref().is_some_and(|d| d.tokens.contains(&self.slots[index].token))
    }

    /// 面板上看得到（展開中、在目前頁面）。
    fn on_panel(&self, index: usize) -> bool {
        self.visible && self.shown.contains(&index)
    }

    fn dispatch(&mut self, index: usize, event: Event) {
        let on_panel = self.on_panel(index);
        let visible = on_panel || self.on_dash(index);
        // 只有面板上看得到時才給底層 visual（儀表板是另一棵樹）
        let backdrop = if on_panel { self.gfx.backdrop(&self.slots[index].visual) } else { None };
        let slot = &mut self.slots[index];
        let mut cx = ModuleCx {
            hwnd: self.hwnd,
            token: slot.token,
            visible,
            dirty: &mut slot.dirty,
            dash_dirty: &mut slot.dash_dirty,
            timers: &mut slot.timers,
            activity: &mut self.pending_activity,
            rich: &mut self.pending_rich,
            slot_badge: &mut slot.badge,
            slot_seq: &mut slot.badge_seq,
            seq: &mut self.badge_seq,
            badge_dirty: &mut self.badge_dirty,
            caption: &mut self.caption,
            caption_dirty: &mut self.caption_dirty,
            backdrop,
        };
        slot.module.event(event, &mut cx);
    }

    /// 把本機 API 收到的資料交給指定模組。模組沒有啟用時直接忽略。
    fn deliver(&mut self, module_id: &str, data: &ovelo_api::Table) -> Result<()> {
        let Some(index) = self.slots.iter().position(|s| s.module.id() == module_id) else {
            return Ok(());
        };
        let visible = self.on_panel(index) || self.on_dash(index);
        let slot = &mut self.slots[index];
        let mut cx = ModuleCx {
            hwnd: self.hwnd,
            token: slot.token,
            visible,
            dirty: &mut slot.dirty,
            dash_dirty: &mut slot.dash_dirty,
            timers: &mut slot.timers,
            activity: &mut self.pending_activity,
            rich: &mut self.pending_rich,
            slot_badge: &mut slot.badge,
            slot_seq: &mut slot.badge_seq,
            seq: &mut self.badge_seq,
            badge_dirty: &mut self.badge_dirty,
            caption: &mut self.caption,
            caption_dirty: &mut self.caption_dirty,
            backdrop: None,
        };
        slot.module.receive(data, &mut cx);
        self.flush()
    }

    fn dispatch_token(&mut self, token: usize, event: Event) {
        if let Some(i) = self.slots.iter().position(|s| s.token == token) {
            self.dispatch(i, event);
        }
    }

    fn dispatch_all(&mut self, event: Event) {
        for i in 0..self.slots.len() {
            self.dispatch(i, event);
        }
    }

    /// 只送給目前頁面上的模組（Shown／Hidden：其他頁的模組本來就看不到）。
    fn dispatch_shown(&mut self, event: Event) {
        for n in 0..self.shown.len() {
            self.dispatch(self.shown[n], event);
        }
    }

    // ── 頁面 ──────────────────────────────────────────────

    /// 依目前頁面重算 `shown`（設定或頁面改變後呼叫）。
    fn sync_shown(&mut self) {
        self.shown.clear();
        if let Some(page) = self.config.pages.get(self.page) {
            for id in &page.modules {
                if let Some(i) = self.slots.iter().position(|s| s.module.id() == id)
                    && !self.shown.contains(&i)
                {
                    self.shown.push(i);
                }
            }
        }
    }

    /// 重畫背景（品牌、頁面點點、圖釘、錯誤訊息），不提交。
    fn draw_background(&mut self, pinned: bool) -> Result<()> {
        let theme = &self.config.theme;
        let mut dots = [theme.readable(theme.accent); config::MAX_PAGES];
        // 關掉點點：只有一個模式時本來就只有一顆（品牌綠點），一樣拿掉
        let n = if self.config.capsule.dots { self.config.pages.len().clamp(1, config::MAX_PAGES) } else { 0 };
        for (d, p) in dots.iter_mut().zip(&self.config.pages) {
            *d = theme.readable(p.color.unwrap_or(theme.accent));
        }
        let empty = self.shown.is_empty();
        let caption = self.config.capsule.now_playing && !self.caption.is_empty();
        let time = !caption && !self.clock.is_empty();
        let label = if caption {
            &self.caption
        } else if time {
            &self.clock
        } else {
            &self.config.capsule.label
        };
        let backdrop =
            gfx::Backdrop { empty, error: self.error.as_deref(), pinned, dots: &dots[..n], page: self.page, label, caption, time, badge: self.badge.as_str() };
        self.gfx.draw_background(&self.layout, &backdrop)
    }

    /// 點了第 `page` 個點點：換成那一頁。離開的模組收到 Hidden、計時器停掉、surface 釋放；
    /// 新的模組收到 Shown 並畫好。面板大小用 clip 動畫過去，視窗大小不變。
    fn switch_page(&mut self, page: usize) -> Result<()> {
        if page == self.page || page >= self.config.pages.len() {
            return Ok(());
        }
        let old = std::mem::take(&mut self.shown);
        self.page = page;
        self.sync_shown();
        if self.visible {
            // 離開的模組：這時已不在 shown 裡，dispatch 給它的 visible 是 false，Hidden 裡設的計時器會被擋下
            // 也在儀表板上的模組還看得到：不停計時器、不送 Hidden
            let leaving: Vec<usize> = old.iter().copied().filter(|i| !self.shown.contains(i) && !self.on_dash(*i)).collect();
            for i in leaving {
                self.kill_module_timers(&self.slots[i]);
                self.slots[i].timers = 0;
                self.dispatch(i, Event::Hidden);
            }
        }
        // 排版會讓形狀直接停在新的大小：先記住目前的形狀，排完再從這裡播動畫過去
        let now = self.anim_start.elapsed().as_secs_f32();
        let from = self.tracks.map(|t| t.value_at(now));
        self.relayout()?;
        if self.visible {
            let entering: Vec<usize> = self.shown.iter().copied().filter(|i| !old.contains(i)).collect();
            for i in entering {
                self.dispatch(i, Event::Shown);
            }
            self.draw_dirty()?;
        }
        let spring = self.spring_close;
        self.tracks = from.map(|v| Track::still(v, spring));
        let shape = Shape { left: from[0], right: from[1], bottom: from[2], radius: from[3] };
        self.gfx.set_shape(shape, self.layout.border)?;
        self.animate_to(self.target)?;
        self.flush()
    }

    /// 重畫有變動的模組（不提交）。面板收起時什麼都不畫，等展開時再畫。
    fn draw_dirty(&mut self) -> Result<bool> {
        let mut drawn = false;
        if self.visible {
            for (n, &i) in self.shown.iter().enumerate() {
                let slot = &mut self.slots[i];
                if slot.dirty {
                    slot.module.set_height(self.layout.slots[n].h);
                    self.gfx.draw_slot(&slot.visual, &self.layout, slot.module.as_mut())?;
                    slot.dirty = false;
                    drawn = true;
                }
            }
        }
        // 儀表板一直看得到：有變動就畫
        if let Some(d) = &self.dash {
            for (k, token) in d.tokens.iter().enumerate() {
                if let Some(slot) = self.slots.iter_mut().find(|s| s.token == *token)
                    && slot.dash_dirty
                {
                    slot.module.set_height(d.rects[k].h);
                    self.gfx.draw_dash(k, slot.module.as_mut())?;
                    slot.dash_dirty = false;
                    drawn = true;
                }
            }
        }
        Ok(drawn)
    }

    // ── 副螢幕儀表板 ──────────────────────────────────────

    /// 依設定開啟、更新或關閉儀表板。設定改變、螢幕改變、繪製管線重建後呼叫。
    /// 排版依據都沒變時什麼都不做。新上儀表板的模組收到 Shown，離開的（面板上也看不到的）停計時器、收到 Hidden。
    fn sync_dash(&mut self) -> Result<()> {
        let want: Option<(Vec<usize>, DashKey)> = self.config.dashboard_modules().map(<[String]>::to_vec).and_then(|ids| {
            let (monitor, area) = monitors::work_area(self.config.dashboard.monitor)?;
            let tokens: Vec<usize> =
                ids.iter().filter_map(|id| self.slots.iter().find(|s| s.module.id() == id)).map(|s| s.token).collect();
            let sizes: Vec<_> =
                tokens.iter().filter_map(|t| self.slots.iter().find(|s| s.token == *t)).map(|s| s.module.size()).collect();
            let (mut dx, mut dy) = (96, 96);
            unsafe {
                let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            }
            Some((tokens, (sizes, area, dx, self.config.theme)))
        });
        if let (Some(d), Some((tokens, key))) = (&self.dash, &want)
            && d.tokens == *tokens
            && d.key == *key
        {
            // 版面沒變，但模組設定可能改了（模組在 configure 裡不能要求重繪）：全部重畫一次。設定改變才會走到這裡，很少發生
            for t in tokens {
                if let Some(slot) = self.slots.iter_mut().find(|s| s.token == *t) {
                    slot.dash_dirty = true;
                }
            }
            return if self.draw_dirty()? { self.gfx.commit() } else { Ok(()) };
        }
        let old_tokens = self.close_dash_window();
        let Some((tokens, key)) = want else {
            self.release_dash_modules(&old_tokens, &[]);
            return self.flush();
        };
        let (w, h) = (key.1.right - key.1.left, key.1.bottom - key.1.top);
        // 模式裡沒有模組：整個螢幕只有底色會像壞掉，在中間說明怎麼加
        let empty = tokens.is_empty();
        let plan = dashboard::plan(w, h, key.2, if empty { &[dashboard::HINT] } else { &key.0 });
        let hwnd = dashboard::create(key.1, self.hwnd, WM_APP_DASH_CLICK, WM_APP_DASH_WHEEL)?;
        if let Err(e) = self.gfx.open_dash(hwnd, (w, h), key.3.background, plan.dpi, &plan.rects) {
            dashboard::destroy(hwnd);
            return Err(e);
        }
        // 說明文字不能點：`rects` 要和 `tokens` 一一對應
        let rects = if empty { Vec::new() } else { plan.rects };
        self.dash = Some(Dash { hwnd, dpi: plan.dpi, rects, tokens: tokens.clone(), key });
        if empty {
            self.gfx.draw_dash_hint()?;
        }
        self.release_dash_modules(&old_tokens, &tokens);
        for t in &tokens {
            if let Some(i) = self.slots.iter().position(|s| s.token == *t) {
                self.slots[i].dash_dirty = true;
                // 已經在儀表板或面板上看得到的不用再送
                if !old_tokens.contains(t) && !self.on_panel(i) {
                    self.dispatch(i, Event::Shown);
                }
            }
        }
        self.draw_dirty()?;
        self.gfx.commit()?;
        self.flush()
    }

    /// 拆掉儀表板視窗與合成內容（不送事件）。回傳原本在上面的模組。
    fn close_dash_window(&mut self) -> Vec<usize> {
        let Some(d) = self.dash.take() else {
            return Vec::new();
        };
        self.clear_tip();
        self.gfx.close_dash();
        let _ = self.gfx.commit();
        dashboard::destroy(d.hwnd);
        // 放大後的 surface 不小：關掉後把 WARP 保留的記憶體還給系統
        self.gfx.trim();
        d.tokens
    }

    /// 原本在儀表板上、現在不在 `now` 裡、面板上也看不到的模組：停計時器、送 Hidden。
    fn release_dash_modules(&mut self, old: &[usize], now: &[usize]) {
        for t in old.iter().filter(|t| !now.contains(t)) {
            if let Some(i) = self.slots.iter().position(|s| s.token == *t)
                && !self.on_panel(i)
            {
                self.kill_module_timers(&self.slots[i]);
                self.slots[i].timers = 0;
                self.dispatch(i, Event::Hidden);
            }
        }
    }

    /// 儀表板視窗內的座標（像素）落在哪個模組上：回傳 slots 的索引與模組內的座標（DIP）。
    fn dash_hit(&self, x: i32, y: i32) -> Option<(usize, f32, f32)> {
        let d = self.dash.as_ref()?;
        let s = d.dpi as f32 / 96.0;
        let (x, y) = (x as f32 / s, y as f32 / s);
        let k = d.rects.iter().position(|r| r.contains(x, y))?;
        let i = self.slots.iter().position(|s| s.token == d.tokens[k])?;
        Some((i, x - d.rects[k].x, y - d.rects[k].y))
    }

    /// 滑鼠在儀表板上移動：停在按鈕上就顯示和面板一樣的提示。
    fn on_dash_hover(&mut self, inside: bool, lp: LPARAM) {
        let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
        let hit = if inside { self.dash_hit(x, y) } else { None };
        let text = hit.and_then(|(i, x, y)| self.slots[i].module.tooltip(x, y)).unwrap_or("");
        // 大部分的滑鼠移動文字都沒變，不做事也不配置記憶體
        if text != self.tip.current() {
            let text = text.to_owned();
            self.set_tip(&text);
        }
    }

    /// 儀表板上的點擊（`lp` 是儀表板視窗內的像素座標）或滾輪（`wheel` 有值，`lp` 是螢幕座標）。
    fn on_dash_input(&mut self, lp: LPARAM, wheel: Option<f32>) -> Result<()> {
        let Some(d) = &self.dash else {
            return Ok(());
        };
        let mut pt = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
        if wheel.is_some() {
            unsafe {
                let _ = ScreenToClient(d.hwnd, &mut pt);
            }
        }
        let s = d.dpi as f32 / 96.0;
        let (x, y) = (pt.x as f32 / s, pt.y as f32 / s);
        let Some(k) = d.rects.iter().position(|r| r.contains(x, y)) else {
            return Ok(());
        };
        let (r, token) = (d.rects[k], d.tokens[k]);
        let Some(i) = self.slots.iter().position(|s| s.token == token) else {
            return Ok(());
        };
        let event = match wheel {
            Some(notches) => Event::Wheel { x: x - r.x, y: y - r.y, notches },
            None => Event::Click { x: x - r.x, y: y - r.y },
        };
        self.slots[i].module.set_height(r.h);
        self.dispatch(i, event);
        self.flush()
    }

    /// 處理完模組事件後呼叫：開始模組要求的即時活動、重畫有變動的模組，有變動才提交。
    fn flush(&mut self) -> Result<()> {
        let drawn = self.draw_caption()? | self.draw_badge()? | self.draw_dirty()?;
        let text = self.pending_activity.take();
        // 同一輪事件裡都有要求時，卡片優先（它本身就包含文字活動的資訊）
        if let Some((token, ms, placement)) = self.pending_rich.take()
            && self.start_rich(token, ms, placement)?
        {
            Ok(())
        } else if let Some((text, color, ms, action)) = text {
            self.start_activity(text, color, ms)?;
            // 全螢幕期間沒有顯示，activity 是空的
            if let Some(a) = &mut self.activity {
                a.action = action;
            }
            Ok(())
        } else if drawn {
            self.gfx.commit()
        } else {
            Ok(())
        }
    }

    /// 標記有改變就重畫那一小塊（不提交）。全螢幕時視窗已隱藏，不畫，等恢復時再畫。
    /// 歌名改變：有開 `now_playing` 才重畫背景（不提交）。全螢幕時不畫，等恢復時再畫。
    fn draw_caption(&mut self) -> Result<bool> {
        if !self.caption_dirty || self.fullscreen {
            return Ok(false);
        }
        self.caption_dirty = false;
        if !self.config.capsule.now_playing {
            return Ok(false);
        }
        self.draw_background(self.pinned)?;
        Ok(true)
    }

    /// 更新膠囊上的時間，並排定下一次換分鐘；沒開或全螢幕時停掉計時器。回傳文字有沒有改變。
    fn sync_clock(&mut self) -> bool {
        self.kill_timer(TIMER_CLOCK);
        if !self.config.capsule.clock {
            let shown = !self.clock.is_empty();
            self.clock.clear();
            return shown;
        }
        if self.fullscreen {
            return false;
        }
        let now = unsafe { GetLocalTime() };
        unsafe { SetTimer(Some(self.hwnd), TIMER_CLOCK, clock::until_next_minute(&now), None) };
        clock::format(&now, self.hour12, &mut self.clock_next);
        if self.clock == self.clock_next {
            return false;
        }
        std::mem::swap(&mut self.clock, &mut self.clock_next);
        true
    }

    /// 時間改變就重畫膠囊（不提交）。正在顯示歌名時看不到時間，不用畫。
    fn draw_clock(&mut self) -> Result<bool> {
        if !self.sync_clock() || (self.config.capsule.now_playing && !self.caption.is_empty()) {
            return Ok(false);
        }
        self.draw_background(self.pinned)?;
        Ok(true)
    }

    /// 換分鐘、使用者改了時間或時區、電腦睡醒。
    fn on_clock(&mut self) -> Result<()> {
        if self.draw_clock()? { self.gfx.commit() } else { Ok(()) }
    }

    /// 要顯示哪個模組的標記：圖示標記（隱私指示燈這類警示）優先，其次是最近設定的。都沒有就是空的。
    /// 所以計時器結束清掉自己的標記時，還在用麥克風的紅色圖示會留著。
    fn pick_badge(&self) -> Badge {
        let is_icon = |b: &Badge| b.as_str().chars().next().is_some_and(|c| ('\u{E000}'..='\u{F8FF}').contains(&c));
        self.slots
            .iter()
            .filter(|s| !s.badge.is_empty())
            .max_by_key(|s| (is_icon(&s.badge), s.badge_seq))
            .map_or_else(Badge::default, |s| s.badge)
    }

    fn draw_badge(&mut self) -> Result<bool> {
        if !self.badge_dirty || self.fullscreen {
            return Ok(false);
        }
        self.badge_dirty = false;
        let pick = self.pick_badge();
        if pick == self.badge {
            return Ok(false);
        }
        let old_w = self.layout.badge_w(self.badge.as_str());
        let old_right = self.gfx.activity_right();
        self.badge = pick;
        self.gfx.draw_badge(&self.layout, self.badge.as_str())?;
        // 寬度變了，膠囊的文字要跟著讓位或移回來（輸入法切換中英這種一樣寬的不用重畫底圖）
        if self.layout.badge_w(self.badge.as_str()) != old_w {
            self.draw_background(self.pinned)?;
        }
        if self.gfx.activity_right() != old_right {
            self.restyle_activity(self.target == Target::Expanded)?;
        }
        Ok(true)
    }

    /// 面板收起（或進入全螢幕）：停掉模組的計時器、目前頁面的模組收到 Hidden。
    /// 也在儀表板上的模組還看得到，不動它們。
    fn hide_panel_modules(&mut self) {
        for i in 0..self.slots.len() {
            if !self.on_dash(i) {
                self.kill_module_timers(&self.slots[i]);
                self.slots[i].timers = 0;
            }
        }
        for n in 0..self.shown.len() {
            let i = self.shown[n];
            if !self.on_dash(i) {
                self.dispatch(i, Event::Hidden);
            }
        }
    }

    fn kill_module_timers(&self, slot: &Slot) {
        for id in 0..MAX_TIMERS {
            if slot.timers & (1 << id) != 0 {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), module_timer_id(slot.token, id));
                }
            }
        }
    }

    fn on_module_timer(&mut self, timer: usize) -> Result<()> {
        let n = timer - TIMER_MODULE_BASE;
        let (token, id) = (n / MAX_TIMERS as usize, (n % MAX_TIMERS as usize) as u8);
        if let Some(i) = self.slots.iter().position(|s| s.token == token) {
            // 模組計時器都是一次性的
            self.slots[i].timers &= !(1 << id);
            self.dispatch(i, Event::Timer(id));
            self.flush()?;
        }
        Ok(())
    }

    /// 收合時點一下：立刻展開並固定；固定時再點一下：收回瀏海。
    /// 面板上 `(x, y)`（visual 座標，DIP）是第幾個模組、它的範圍。順便告訴模組它在面板上多高，
    /// 之後的點擊、滾輪、提示、拖曳才會對到畫面上的那一列（儀表板上的高度可能不同）。
    pub(crate) fn panel_slot_at(&mut self, x: f32, y: f32) -> Option<(usize, ovelo_api::Rect)> {
        let n = self.layout.slots.iter().position(|r| r.contains(x, y))?;
        let r = self.layout.slots[n];
        self.slots[self.shown[n]].module.set_height(r.h);
        Some((n, r))
    }

    /// 點擊：模組上交給模組；其他地方（瀏海、面板空白處）切換「固定」。
    fn on_click(&mut self, lp: LPARAM) -> Result<()> {
        self.clear_tip();
        let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
        let (x, y) = self.layout.client_to_dip(x, y);
        let dot = self.dot_at(x, y);
        if self.target != Target::Expanded {
            self.expand_pending = false;
            self.kill_timer(TIMER_EXPAND);
            if let Some(token) = self.action() {
                self.kill_timer(TIMER_ACTIVITY);
                self.end_activity()?;
                self.dispatch_token(token, Event::ActivityClicked);
                return self.flush();
            }
            if let Some(page) = dot {
                self.switch_page(page)?;
            }
            self.set_pinned(true)?;
            return self.expand();
        }
        if let Some(page) = dot {
            return self.switch_page(page);
        }
        if self.layout.gear_dip().contains(x, y) {
            tray::open_settings();
            return Ok(());
        }
        if let Some((n, r)) = self.panel_slot_at(x, y) {
            self.dispatch(self.shown[n], Event::Click { x: x - r.x, y: y - r.y });
            return self.flush();
        }
        if self.pinned {
            self.collapse()
        } else {
            self.kill_timer(TIMER_COLLAPSE);
            self.set_pinned(true)?;
            self.gfx.commit()
        }
    }

    /// 滾輪：只在面板展開時，交給滑鼠底下的模組。`lp` 是螢幕座標（WM_MOUSEWHEEL 的規定）。
    /// 視窗不搶焦點（WS_EX_NOACTIVATE），要靠系統「捲動停留在上方的非使用中視窗」把滾輪送到這裡。
    fn on_wheel(&mut self, wp: WPARAM, lp: LPARAM) -> Result<()> {
        if self.target != Target::Expanded {
            return Ok(());
        }
        let mut pt = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
        unsafe {
            let _ = ScreenToClient(self.hwnd, &mut pt);
        }
        let (x, y) = self.layout.client_to_dip(pt.x, pt.y);
        let delta = ((wp.0 >> 16) & 0xFFFF) as i16;
        if let Some((n, r)) = self.panel_slot_at(x, y) {
            self.dispatch(self.shown[n], Event::Wheel { x: x - r.x, y: y - r.y, notches: f32::from(delta) / WHEEL_DELTA as f32 });
            return self.flush();
        }
        Ok(())
    }

    /// 改變固定狀態並重畫背景上的圖釘（不提交）。
    fn set_pinned(&mut self, pinned: bool) -> Result<()> {
        if self.pinned != pinned {
            self.pinned = pinned;
            self.draw_background(pinned)?;
        }
        Ok(())
    }

    // ── 即時活動 ──────────────────────────────────────────

    /// 顯示一則即時活動。收合時膠囊會拉長；展開時在面板頂端顯示醒目的標籤並閃兩下。新的取代舊的。
    /// `ms` 為 0 代表停留到使用者展開面板看過為止。
    /// 全螢幕期間不顯示，先記下來，離開全螢幕後一次告訴使用者。
    fn start_activity(&mut self, text: String, color: Color, ms: u32) -> Result<()> {
        if self.fullscreen {
            self.deferred += 1;
            self.deferred_last = Some((text, color));
            return Ok(());
        }
        let expanded = self.target == Target::Expanded;
        let was_rich = self.is_rich();
        self.gfx.hide_rich();
        self.gfx.draw_activity(&self.layout, &text, color, expanded)?;
        self.gfx.show_activity(true)?;
        let sticky = ms == 0;
        self.activity = Some(ActiveNotice { text, color, sticky, rich: None, action: None });
        if sticky {
            self.kill_timer(TIMER_ACTIVITY);
        } else {
            unsafe { SetTimer(Some(self.hwnd), TIMER_ACTIVITY, ms.max(500), None) };
        }
        match self.target {
            Target::Collapsed => self.animate_to(Target::Activity),
            Target::Expanded => {
                // 展開時小小一行字很容易漏看：閃兩下
                self.gfx.blink_activity()?;
                self.gfx.commit()
            }
            // 從卡片換成一行文字：形狀變了，縮回活動膠囊
            Target::Activity if was_rich => self.animate_to(Target::Activity),
            Target::Activity => self.gfx.commit(),
        }
    }

    /// 顯示模組要求的大型即時活動（卡片）。回傳 false 表示沒有顯示（面板展開中、全螢幕、模組不存在），
    /// 這時什麼都沒改。全螢幕期間直接丟棄：卡片是當下的狀態（例如剛連上的電量），事後補看沒有意義。
    fn start_rich(&mut self, token: usize, ms: u32, placement: Placement) -> Result<bool> {
        if placement == Placement::BottomRight {
            return self.start_corner(token, ms);
        }
        if self.fullscreen || self.target == Target::Expanded {
            return Ok(false);
        }
        let Some(slot) = self.slots.iter_mut().find(|s| s.token == token) else {
            return Ok(false);
        };
        // 文字活動與卡片不同時存在：新的取代舊的
        self.gfx.show_activity(false)?;
        self.gfx.show_rich(&self.layout, slot.module.as_mut(), self.spring_open)?;
        self.activity =
            Some(ActiveNotice { text: String::new(), color: Color::Accent, sticky: false, rich: Some(token), action: None });
        unsafe { SetTimer(Some(self.hwnd), TIMER_ACTIVITY, ms.max(500), None) };
        // 同一張卡片只是重畫（例如電量更新）時形狀不變，animate_to 會原地停住
        self.animate_to(Target::Activity)?;
        Ok(true)
    }

    // ── 右下角卡片 ────────────────────────────────────────

    /// 顯示右下角卡片。全螢幕時不顯示；面板展開中照樣顯示（不在膠囊上）。
    /// 已經在顯示（或正在滑出）時重畫並重新計時，不重建視窗。
    fn start_corner(&mut self, token: usize, ms: u32) -> Result<bool> {
        if self.fullscreen {
            return Ok(false);
        }
        let Some(slot) = self.slots.iter_mut().find(|s| s.token == token) else {
            return Ok(false);
        };
        match &mut self.corner {
            Some(c) => {
                c.token = token;
                self.gfx.draw_corner(slot.module.as_mut())?;
                if std::mem::take(&mut c.closing) {
                    self.kill_timer(TIMER_CORNER_DONE);
                    self.gfx.animate_corner(true, self.spring_open)?;
                }
            }
            None => {
                let t = Instant::now();
                let spot = corner::locate(RICH_ACTIVITY.w, RICH_ACTIVITY.h);
                let hwnd = corner::create(spot, self.hwnd, WM_APP_CORNER_CLICK)?;
                let radius = layout::EXPANDED_RADIUS;
                if let Err(e) = self.gfx.open_corner(
                    hwnd,
                    (spot.w, spot.h),
                    spot.dpi,
                    radius,
                    slot.module.as_mut(),
                    self.spring_open,
                ) {
                    corner::destroy(hwnd);
                    return Err(e);
                }
                self.gfx.animate_corner(true, self.spring_open)?;
                self.corner = Some(CornerCard { hwnd, token, closing: false });
                trace::note_corner(t.elapsed());
            }
        }
        self.gfx.commit()?;
        unsafe { SetTimer(Some(self.hwnd), TIMER_CORNER, ms.max(500), None) };
        Ok(true)
    }

    /// 時間到或被點了：滑出，播完再銷毀視窗。
    fn corner_out(&mut self) -> Result<()> {
        let Some(c) = &mut self.corner else {
            return Ok(());
        };
        if c.closing {
            return Ok(());
        }
        c.closing = true;
        self.kill_timer(TIMER_CORNER);
        let secs = self.gfx.animate_corner(false, self.spring_close)?;
        self.gfx.commit()?;
        unsafe { SetTimer(Some(self.hwnd), TIMER_CORNER_DONE, (secs * 1000.0).ceil() as u32, None) };
        Ok(())
    }

    /// 立刻拿掉右下角卡片並銷毀視窗（滑出播完、全螢幕、繪製管線重建）。
    fn corner_destroy(&mut self) {
        self.kill_timer(TIMER_CORNER);
        self.kill_timer(TIMER_CORNER_DONE);
        if let Some(c) = self.corner.take() {
            self.gfx.close_corner();
            let _ = self.gfx.commit();
            corner::destroy(c.hwnd);
            self.gfx.trim();
        }
    }

    /// 展開／收合時，活動在醒目樣式（展開）與簡潔樣式（收合時膠囊已拉長）之間切換。不提交。
    fn restyle_activity(&mut self, expanded: bool) -> Result<()> {
        match &self.activity {
            Some(a) if a.rich.is_none() => self.gfx.draw_activity(&self.layout, &a.text, a.color, expanded),
            _ => Ok(()),
        }
    }

    /// 膠囊上正顯示可以點的即時活動時，點了要通知哪個模組代號。
    fn action(&self) -> Option<usize> {
        self.activity.as_ref().filter(|_| self.target == Target::Activity).and_then(|a| a.action)
    }

    fn end_activity(&mut self) -> Result<()> {
        self.activity = None;
        match self.target {
            // 等收合動畫播完（TIMER_REGION）才拿掉文字，避免縮回途中文字突然消失
            Target::Activity => self.animate_to(Target::Collapsed),
            Target::Collapsed | Target::Expanded => {
                self.gfx.show_activity(false)?;
                self.gfx.hide_rich();
                self.gfx.commit()
            }
        }
    }

    /// 沒有展開時應該停在哪個狀態。
    fn rest_target(&self) -> Target {
        if self.activity.is_some() { Target::Activity } else { Target::Collapsed }
    }

    // ── 全螢幕 ────────────────────────────────────────────

    /// 依設定註冊或取消全螢幕通知。關掉功能時如果正在隱藏，要馬上顯示回來。
    fn sync_fullscreen_watch(&mut self) -> Result<()> {
        let want = self.config.hide_in_fullscreen;
        if want && !self.appbar {
            self.appbar = fullscreen::register(self.hwnd, WM_APP_APPBAR);
        } else if !want && self.appbar {
            fullscreen::unregister(self.hwnd);
            self.appbar = false;
            if self.fullscreen {
                self.exit_fullscreen()?;
            }
        }
        Ok(())
    }

    /// 系統通知有程式進入（`opening`）或離開全螢幕。通知不分螢幕，要自己確認是不是膠囊這台。
    fn on_fullscreen_notice(&mut self, opening: bool) -> Result<()> {
        self.kill_timer(TIMER_FULLSCREEN);
        if !opening {
            return self.leave_fullscreen_if_uncovered(0);
        }
        if !self.fullscreen && fullscreen::foreground_covers(self.layout.monitor) {
            return self.enter_fullscreen();
        }
        Ok(())
    }

    /// 前景視窗已經不蓋滿螢幕就顯示回來。還蓋著的話，可能只是視窗還沒縮好（系統不會再通知一次，
    /// 不再看一次膠囊就會一直藏著），也可能是另一個全螢幕程式：隔一下再看，看完 `RECHECK_MS` 就不再看。
    fn leave_fullscreen_if_uncovered(&mut self, tries: usize) -> Result<()> {
        if !self.fullscreen {
            return Ok(());
        }
        if !fullscreen::foreground_covers(self.layout.monitor) {
            return self.exit_fullscreen();
        }
        self.fullscreen_tries = tries;
        if let Some(&ms) = fullscreen::RECHECK_MS.get(tries) {
            unsafe { SetTimer(Some(self.hwnd), TIMER_FULLSCREEN, ms, None) };
        }
        Ok(())
    }

    /// 啟動時如果已經有全螢幕程式在這台螢幕上，直接以隱藏狀態開始。回傳是否隱藏。
    fn start_hidden_if_fullscreen(&mut self) -> bool {
        if self.appbar && fullscreen::system_busy() && fullscreen::foreground_covers(self.layout.monitor) {
            self.fullscreen = true;
            self.kill_timer(TIMER_CLOCK);
        }
        self.fullscreen
    }

    /// 進入全螢幕：立刻收起（不播動畫）、停掉所有計時器、隱藏視窗。之後完全不繪製、不喚醒。
    fn enter_fullscreen(&mut self) -> Result<()> {
        self.fullscreen = true;
        for id in [TIMER_EXPAND, TIMER_COLLAPSE, TIMER_REGION, TIMER_ACTIVITY, TIMER_TRIM, TIMER_CLOCK] {
            self.kill_timer(id);
        }
        self.expand_pending = false;
        self.tracking_mouse = false;
        self.cancel_drag();
        // 停留型的活動（例如「Claude 需要你回應」）使用者還沒看到，不能因為進入全螢幕就消失：算進延後的通知裡。
        // 一般活動時間到本來就會消失，直接收掉。
        if let Some(a) = self.activity.take().filter(|a| a.sticky) {
            self.deferred += 1;
            self.deferred_last = Some((a.text, a.color));
        }
        self.gfx.show_activity(false)?;
        self.gfx.hide_rich();
        self.corner_destroy();

        self.pinned = false;
        self.target = Target::Collapsed;
        let shape = self.layout.collapsed;
        let spring = self.spring_close;
        self.tracks = [shape.left, shape.right, shape.bottom, shape.radius].map(|v| Track::still(v, spring));
        self.gfx.set_shape(shape, self.layout.border)?;
        self.set_hit_region(Target::Collapsed);

        if self.visible {
            self.visible = false;
            self.hide_panel_modules();
            // 模組在 Hidden 裡要求的活動會被 start_activity 延後
            self.flush()?;
        }
        self.gfx.commit()?;
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        // 全螢幕時不留計時器，直接把繪圖快取還給系統，遊戲或影片多一點記憶體可用
        self.gfx.trim();
        Ok(())
    }

    /// 離開全螢幕：顯示回來；期間有通知的話，用一則即時活動告訴使用者。
    fn exit_fullscreen(&mut self) -> Result<()> {
        self.fullscreen = false;
        self.kill_timer(TIMER_FULLSCREEN);
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
        if self.draw_caption()? | self.draw_badge()? | self.draw_clock()? {
            self.gfx.commit()?;
        }
        let count = std::mem::take(&mut self.deferred);
        match (count, self.deferred_last.take()) {
            (1, Some((text, color))) => self.start_activity(text, color, DEFERRED_SUMMARY_MS),
            (n, Some((text, color))) if n > 1 => {
                self.start_activity(format!("全螢幕期間有 {n} 則通知・最新：{text}"), color, DEFERRED_SUMMARY_MS)
            }
            _ => Ok(()),
        }
    }

    // ── 展開／收合 ────────────────────────────────────────

    fn expand(&mut self) -> Result<()> {
        self.kill_timer(TIMER_TRIM);
        if self.gfx.is_lost() {
            self.recover()?;
        }
        if !self.visible {
            self.visible = true;
            self.dispatch_shown(Event::Shown);
            // 在動畫提交前畫好，展開的第一幀就是最新內容
            self.draw_dirty()?;
        }
        // 展開面板就取代卡片：模組自己的內容就看得到了
        if self.is_rich() {
            self.activity = None;
            self.kill_timer(TIMER_ACTIVITY);
            self.gfx.hide_rich();
        }
        self.restyle_activity(true)?;
        self.animate_to(Target::Expanded)?;
        self.flush()
    }

    fn collapse(&mut self) -> Result<()> {
        self.clear_tip();
        self.set_pinned(false)?;
        // 停留型的通知：使用者已經展開看過了，收合時一起收掉
        if self.activity.as_ref().is_some_and(|a| a.sticky) {
            self.activity = None;
        }
        self.restyle_activity(false)?;
        self.animate_to(self.rest_target())?;
        if self.visible {
            self.visible = false;
            self.hide_panel_modules();
            self.flush()?;
            unsafe { SetTimer(Some(self.hwnd), TIMER_TRIM, TRIM_DELAY_MS, None) };
        }
        Ok(())
    }

    fn shape_of(&self, target: Target) -> Shape {
        match target {
            Target::Collapsed => self.layout.collapsed,
            Target::Activity if self.is_rich() => self.layout.rich,
            Target::Activity => self.layout.activity,
            Target::Expanded => self.layout.expanded,
        }
    }

    fn is_rich(&self) -> bool {
        self.activity.as_ref().is_some_and(|a| a.rich.is_some())
    }

    /// 播放動畫到目標狀態。中途被打斷時，從目前的位置接續，不會跳動。
    fn animate_to(&mut self, target: Target) -> Result<()> {
        let now = self.anim_start.elapsed().as_secs_f32();
        let current = self.tracks.map(|t| t.value_at(now));
        let dest = self.shape_of(target);
        // 變大用有一點回彈的彈簧，變小用不回彈的彈簧。用形狀比較而不是狀態名稱：
        // 同樣是 Activity，卡片比一行文字的膠囊大（CLAUDE.md 第 7 節：寬度先動、高度再跟上）
        let grows = dest.right - dest.left > current[1] - current[0] + 0.5 || dest.bottom > current[2] + 0.5;
        let taller = dest.bottom > current[2] + 0.5;
        let (spring, width_lag, height_lag) = match (grows, taller) {
            _ if !motion_on() => (Spring::jump(), 0.0, 0.0),
            (true, true) => (self.spring_open, 0.0, OPEN_HEIGHT_LAG),
            (true, false) => (self.spring_open, 0.0, 0.0),
            (false, _) => (self.spring_close, CLOSE_WIDTH_LAG, 0.0),
        };
        let to = [dest.left, dest.right, dest.bottom, dest.radius];
        let lag = [width_lag, width_lag, height_lag, height_lag];
        for i in 0..4 {
            self.tracks[i] = Track { from: current[i], to: to[i], delay: lag[i], spring };
        }
        self.gfx.animate_shape(&self.tracks, self.layout.border)?;

        if grows {
            // 變大：先放大可點擊範圍，動畫才不會被視窗區域切掉。
            self.kill_timer(TIMER_REGION);
            self.set_hit_region(target);
        }
        self.gfx.commit()?;
        self.anim_start = Instant::now();
        self.target = target;

        if !grows {
            // 變小：等動畫播完再縮小可點擊範圍。只在動畫期間存在的一次性計時器。
            let end = self.tracks.iter().map(Track::end_time).fold(0.0, f32::max);
            unsafe { SetTimer(Some(self.hwnd), TIMER_REGION, (end * 1000.0).ceil() as u32, None) };
        }
        Ok(())
    }

    /// 縮小動畫播完：縮小可點擊範圍；活動已結束的話拿掉活動文字。
    fn on_shrink_done(&mut self) -> Result<()> {
        self.set_hit_region(self.target);
        if self.activity.is_none() {
            self.gfx.show_activity(false)?;
            self.gfx.hide_rich();
            self.gfx.commit()?;
        }
        Ok(())
    }

    fn set_hit_region(&self, target: Target) {
        let l = &self.layout;
        let rect = match target {
            Target::Collapsed => l.capsule_hit_rect(&l.collapsed),
            Target::Activity if self.is_rich() => l.capsule_hit_rect(&l.rich),
            Target::Activity => l.capsule_hit_rect(&l.activity),
            Target::Expanded => l.expanded_hit_rect(),
        };
        // 設定成功後區域歸系統管理，不用（也不能）自己刪除。
        unsafe {
            let region = CreateRectRgnIndirect(&rect);
            SetWindowRgn(self.hwnd, Some(region), true);
        }
    }

    fn kill_timer(&self, id: usize) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), id);
        }
    }

    // ── 滑鼠 ──────────────────────────────────────────────

    /// 滑鼠底下的按鈕提示：模式點點是模式名稱、齒輪是「設定」，模組範圍內問模組。只在面板展開時有。
    /// 這個位置是第幾個頁面點點。只有一頁時不算（那顆就是品牌綠點，點了照舊固定／收合）；
    /// 有即時活動時點點被文字蓋住，也不算：點通知不可以順便換了模式。
    fn dot_at(&self, x: f32, y: f32) -> Option<usize> {
        let pages = self.config.pages.len();
        if pages < 2 || !self.config.capsule.dots || self.activity.is_some() {
            return None;
        }
        (0..pages).find(|&i| self.layout.dot_hit(i, x, y))
    }

    fn tip_at(&self, x: f32, y: f32) -> Option<&str> {
        if self.target != Target::Expanded {
            return None;
        }
        if let Some(i) = self.dot_at(x, y) {
            let p = &self.config.pages[i];
            return Some(p.label.as_deref().or(p.name.as_deref()).unwrap_or("模式"));
        }
        if self.layout.gear_dip().contains(x, y) {
            return Some("設定");
        }
        let (n, r) = self.layout.slots.iter().enumerate().find(|(_, r)| r.contains(x, y))?;
        self.slots[self.shown[n]].module.tooltip(x - r.x, y - r.y)
    }

    fn update_tip(&mut self, lp: LPARAM) {
        let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
        let (x, y) = self.layout.client_to_dip(x, y);
        if self.target == Target::Expanded {
            self.panel_slot_at(x, y);
        }
        // 文字沒變（大部分的滑鼠移動）就什麼都不做；變了才複製一份（tip_at 借用了 self）
        if self.tip_at(x, y).unwrap_or("") == self.tip.current() {
            return;
        }
        let text = self.tip_at(x, y).unwrap_or("").to_owned();
        self.set_tip(&text);
    }

    /// 換成新的提示文字並重新計時；空字串代表沒停在按鈕上。
    fn set_tip(&mut self, text: &str) {
        if self.tip.hover(Some(text)) {
            if self.tip.pending() {
                unsafe { SetTimer(Some(self.hwnd), TIMER_TOOLTIP, tooltip::DELAY_MS, None) };
            } else {
                self.kill_timer(TIMER_TOOLTIP);
            }
        }
    }

    fn show_tip(&mut self) {
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        let below = (22.0 * self.layout.scale) as i32;
        self.tip.show_at(pt.x, pt.y + below, self.config.theme.background);
    }

    fn clear_tip(&mut self) {
        self.tip.clear();
        self.kill_timer(TIMER_TOOLTIP);
    }

    fn on_mouse_move(&mut self, lp: LPARAM) {
        self.update_tip(lp);
        if !self.tracking_mouse {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            self.tracking_mouse = unsafe { TrackMouseEvent(&mut tme) }.is_ok();
        }
        self.kill_timer(TIMER_COLLAPSE);
        if self.target != Target::Expanded && !self.expand_pending && self.action().is_none() {
            self.expand_pending = true;
            unsafe { SetTimer(Some(self.hwnd), TIMER_EXPAND, self.config.hover_delay_ms.max(1), None) };
        }
    }

    /// 全域快捷鍵：收著就展開並固定，開著就收合。
    fn on_hotkey(&mut self) -> Result<()> {
        if self.fullscreen {
            return Ok(());
        }
        if self.target == Target::Expanded {
            self.collapse()
        } else {
            self.expand_pending = false;
            self.kill_timer(TIMER_EXPAND);
            self.set_pinned(true)?;
            self.expand()
        }
    }

    fn on_mouse_leave(&mut self) {
        self.tracking_mouse = false;
        self.clear_tip();
        // 拖曳檔案期間不收合；結束時 settle_mouse 會再判斷一次
        if self.drag.active() {
            return;
        }
        if self.expand_pending {
            self.expand_pending = false;
            self.kill_timer(TIMER_EXPAND);
        }
        if self.target == Target::Expanded && !self.pinned {
            unsafe { SetTimer(Some(self.hwnd), TIMER_COLLAPSE, self.config.leave_delay_ms.max(1), None) };
        }
    }

    fn on_timer(&mut self, id: usize) -> Result<()> {
        self.kill_timer(id);
        match id {
            TIMER_EXPAND => {
                self.expand_pending = false;
                self.show_drop_page()?;
                self.expand()
            }
            TIMER_COLLAPSE => self.collapse(),
            TIMER_REGION => self.on_shrink_done(),
            TIMER_TRIM => {
                self.gfx.trim();
                Ok(())
            }
            TIMER_CLOCK => self.on_clock(),
            TIMER_CONFIG => self.reload_config(),
            TIMER_ACTIVITY => self.end_activity(),
            TIMER_FULLSCREEN => self.leave_fullscreen_if_uncovered(self.fullscreen_tries + 1),
            TIMER_CORNER => self.corner_out(),
            TIMER_TOOLTIP => {
                self.show_tip();
                Ok(())
            }
            TIMER_CORNER_DONE => {
                self.corner_destroy();
                Ok(())
            }
            id if id >= TIMER_MODULE_BASE => self.on_module_timer(id),
            _ => Ok(()),
        }
    }
}

/// 處理訊息時出錯：多半是繪製裝置失效，排程重建整條繪製管線。
fn check(hwnd: HWND, result: Result<()>) {
    if result.is_err() {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_RECOVER, WPARAM(0), LPARAM(0));
        }
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let app = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
        if app.is_null() {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        // 只在需要的分支才取得 &mut App，避免系統同步送來的訊息造成重入。
        match msg {
            WM_MOUSEMOVE => {
                (*app).on_mouse_move(lp);
                let files = (*app).drag_start(wp, lp);
                if !files.is_empty() {
                    // 拖曳期間 OLE 自己跑訊息迴圈，會重新進到這個 wndproc：這裡不能留著 &mut App
                    dragdrop::drag_out(&files);
                    (*app).on_drag_out_done();
                }
            }
            WM_LBUTTONDOWN => (*app).on_press(lp),
            WM_APP_DRAG => return LRESULT(isize::from((*app).on_drag(wp.0))),
            WM_HOTKEY if wp.0 as i32 == hotkey::ID => check(hwnd, (*app).on_hotkey()),
            WM_MOUSELEAVE => (*app).on_mouse_leave(),
            WM_LBUTTONUP if (*app).on_release() => check(hwnd, (*app).on_click(lp)),
            WM_LBUTTONUP => {}
            WM_MOUSEWHEEL => check(hwnd, (*app).on_wheel(wp, lp)),
            WM_TIMER => check(hwnd, (*app).on_timer(wp.0)),
            WM_APP_WAKE => {
                (*app).dispatch_token(wp.0, Event::Wake);
                check(hwnd, (*app).flush());
            }
            WM_CLIPBOARDUPDATE => check(hwnd, (*app).on_clipboard()),
            WM_APP_CONFIG => {
                SetTimer(Some(hwnd), TIMER_CONFIG, CONFIG_DEBOUNCE_MS, None);
            }
            WM_APP_RELAYOUT => check(hwnd, (*app).relayout().and_then(|()| (*app).sync_dash())),
            WM_APP_DASH_HOVER => (*app).on_dash_hover(wp.0 != 0, lp),
            WM_APP_DASH_CLICK => {
                (*app).clear_tip();
                check(hwnd, (*app).on_dash_input(lp, None));
            }
            WM_APP_DASH_WHEEL => {
                let notches = f32::from(((wp.0 >> 16) & 0xFFFF) as i16) / WHEEL_DELTA as f32;
                (*app).clear_tip();
                check(hwnd, (*app).on_dash_input(lp, Some(notches)));
            }
            WM_APP_CORNER_CLICK => check(hwnd, (*app).corner_out()),
            WM_APP_NOTIFY => {
                for item in ipc::take_inbound() {
                    match item {
                        ipc::Inbound::Notice(n) => {
                            // 同一則通知也放進通知列模組的清單（模組看到 cmd = "notify" 就只收進清單、不再顯示即時活動）。
                            // 沒啟用通知列時 deliver 直接略過。用 encode 產生和管道請求相同的格式，再解析成 Table。
                            if let Ok(data) = ovelo_api::config::parse(&ipc::encode(&ipc::Request::Notify(n.clone()))) {
                                check(hwnd, (*app).deliver("notifications", &data));
                            }
                            let color = if n.danger { Color::Danger } else { Color::Accent };
                            check(hwnd, (*app).start_activity(n.text, color, n.duration_ms));
                        }
                        ipc::Inbound::Send { module, data } => check(hwnd, (*app).deliver(&module, &data)),
                    }
                }
            }
            WM_APP_APPBAR if wp.0 as u32 == fullscreen::ABN_FULLSCREENAPP => {
                check(hwnd, (*app).on_fullscreen_notice(lp.0 != 0));
            }
            // 檔案總管重新啟動後，AppBar 註冊會消失，要重新註冊
            WM_APP_TRAY => match tray::on_event(hwnd, (lp.0 & 0xFFFF) as u32, wp.0) {
                Some(tray::Command::Settings) => tray::open_settings(),
                Some(tray::Command::OpenConfig) => tray::open_config(),
                Some(tray::Command::Reload) => check(hwnd, (*app).reload_config()),
                Some(tray::Command::Quit) => {
                    let _ = DestroyWindow(hwnd);
                }
                None => {}
            },
            m if m != 0 && m == WM_TASKBAR_CREATED.load(Ordering::Relaxed) => {
                tray::add(hwnd, WM_APP_TRAY);
                (*app).appbar = false;
                check(hwnd, (*app).sync_fullscreen_watch());
            }
            // 重建失敗就不再重試，等下一次出錯或螢幕改變時再試，避免無限迴圈
            WM_APP_RECOVER => {
                let _ = (*app).recover();
            }
            WM_DPICHANGED | WM_DISPLAYCHANGE => {
                let _ = PostMessageW(Some(hwnd), WM_APP_RELAYOUT, WPARAM(0), LPARAM(0));
            }
            // 改了時間、時區，或睡醒（計時器在睡眠時不走）：膠囊上的時間馬上更新
            WM_TIMECHANGE => check(hwnd, (*app).on_clock()),
            WM_POWERBROADCAST if wp.0 as u32 == PBT_APMRESUMEAUTOMATIC => check(hwnd, (*app).on_clock()),
            // DWM 重新啟動（例如顯示卡驅動重置後）：舊的合成資源已失效
            WM_DWMCOMPOSITIONCHANGED => {
                let _ = PostMessageW(Some(hwnd), WM_APP_RECOVER, WPARAM(0), LPARAM(0));
            }
            // 點擊時不搶走其他視窗的焦點。
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            // 開發版：中鍵手動觸發重建，用來測試重建流程（正式版沒有這個功能）。
            WM_MBUTTONUP if cfg!(debug_assertions) => {
                let _ = PostMessageW(Some(hwnd), WM_APP_RECOVER, WPARAM(0), LPARAM(0));
            }
            WM_DESTROY => {
                (*app).close_drop_target();
                tray::remove(hwnd);
                let _ = (*app).close_dash_window();
                if (*app).appbar {
                    fullscreen::unregister(hwnd);
                }
                PostQuitMessage(0);
            }
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        LRESULT(0)
    }
}

fn main() -> Result<()> {
    trace::init();
    // 建立本機 API 管道；失敗代表已經有 Ovelo 在執行，直接結束，不要出現兩顆膠囊
    let Some(server) = ipc::create_server() else {
        // 請執行中的那個說一聲，不然看起來像點了沒反應（更新時忘了先結束舊版也會走到這裡）
        let text = "Ovelo 已經在執行".into();
        let _ = ipc::send(&ipc::Request::Notify(ipc::Notice { text, danger: false, duration_ms: ipc::DEFAULT_DURATION_MS }));
        return Ok(());
    };
    trace::mark("建立本機 API 管道");
    // 繪圖裝置在背景建立，和下面的讀設定檔、建立視窗同時進行（見 gfx::DevicePrefetch）
    let device = gfx::DevicePrefetch::spawn();
    unsafe {
        // 失敗代表 manifest 已經設定過 DPI 模式，可以忽略。
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // Ovelo 沒有任何文字輸入。停用輸入法，避免系統在建立第一個視窗時初始化輸入法框架。
        let _ = ImmDisableIME(u32::MAX);
        // 讓 COM 的 MTA 在整個程式執行期間都存在。windows crate 會把 WinRT 的工廠物件快取在全域變數；
        // 若某個模組的背景執行緒結束時 CoUninitialize 讓 MTA 完全拆除，快取的物件就失效，
        // 之後別的模組（或重新加入的同一個模組）再用就會存取違規。見 docs/decisions.md。
        let _ = CoIncrementMTAUsage();
        trace::mark("設定 DPI、停用輸入法");

        config::ensure_exists();
        let (cfg, errors) = match config::load(&config::path()) {
            Ok(loaded) => loaded,
            Err(e) => (Config::default(), vec![e]),
        };
        trace::mark("讀取設定檔");
        if let Some(d) = &device {
            d.set_theme(cfg.theme);
        }

        let instance = GetModuleHandleW(None)?;
        let class_name = w!("OveloCapsule");
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: class_name,
            ..Default::default()
        };
        if RegisterClassExW(&class) == 0 {
            return Err(Error::from_thread());
        }
        corner::register()?;
        dashboard::register()?;

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
            class_name,
            w!("Ovelo"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        trace::mark("建立視窗");

        WM_TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);
        let app = Box::into_raw(Box::new(App::new(hwnd, cfg, errors, device)?));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, app as isize);
        (*app).relayout()?;
        trace::mark("排版、提交合成");
        // 啟動時已經在看全螢幕影片或玩遊戲：先不顯示，等離開全螢幕的通知
        if !(*app).start_hidden_if_fullscreen() {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        trace::mark("顯示視窗");
        // 放在顯示視窗之後：模組啟動背景工作不會拖慢膠囊出現
        (*app).start_modules()?;
        trace::mark("通知模組啟動");
        config::watch(hwnd, WM_APP_CONFIG);
        trace::mark("啟動設定檔監看");
        tray::add(hwnd, WM_APP_TRAY);
        trace::mark("加入系統匣圖示");
        let hwnd_raw = hwnd.0 as isize;
        ipc::serve(server, move || {
            let _ = PostMessageW(Some(HWND(hwnd_raw as _)), WM_APP_NOTIFY, WPARAM(0), LPARAM(0));
        });
        trace::mark("啟動本機 API");
        trace::flush();

        // 沒有鍵盤輸入，不需要 TranslateMessage。
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }

        drop(Box::from_raw(app));
    }
    Ok(())
}
