// 不開主控台視窗
#![windows_subsystem = "windows"]

mod config;
mod corner;
mod fullscreen;
mod gfx;
mod ipc;
mod layout;
mod modules;
mod spring;
mod trace;
mod tray;

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use ovelo_api::{Badge, Color, Context, Event, MAX_TIMERS, Module, Placement, RICH_ACTIVITY, Waker};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateRectRgnIndirect, GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, ScreenToClient, SetWindowRgn,
};
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::Ime::ImmDisableIME;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Error, Result, w};

use config::Config;
use gfx::{Gfx, SlotVisual};
use layout::{Layout, Shape, panel_size};
use spring::{Spring, Track};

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
    /// 目前有設定的計時器（第 n 位代表 id n）。
    timers: u16,
}

fn module_timer_id(token: usize, id: u8) -> usize {
    TIMER_MODULE_BASE + token * MAX_TIMERS as usize + id as usize
}

/// 模組要求顯示的即時活動：文字、圓點顏色、顯示多久（0 = 停留到使用者展開面板看過為止）。
type ActivityRequest = (String, Color, u32);

/// 正在顯示的即時活動。
struct ActiveNotice {
    text: String,
    color: Color,
    /// 停留到使用者展開面板看過為止（例如「Claude 需要你回應」），沒有自動收回的時間。
    sticky: bool,
    /// 大型即時活動（卡片）：由這個模組代號的 `draw_activity` 畫，膠囊展開成 `layout.rich`。
    rich: Option<usize>,
}

/// 模組要求的大型即時活動：模組代號、顯示多久、位置。
type RichRequest = (usize, u32, Placement);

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
    timers: &'a mut u16,
    activity: &'a mut Option<ActivityRequest>,
    rich: &'a mut Option<RichRequest>,
    badge: &'a mut Badge,
    badge_dirty: &'a mut bool,
    badge_owner: &'a mut Option<usize>,
}

impl Context for ModuleCx<'_> {
    fn request_redraw(&mut self) {
        *self.dirty = true;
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
        *self.activity = Some((text.to_owned(), color, duration_ms));
    }

    fn show_rich_activity(&mut self, duration_ms: u32, placement: Placement) {
        *self.rich = Some((self.token, duration_ms, placement));
    }

    fn set_badge(&mut self, text: &str) {
        *self.badge_owner = Some(self.token);
        if self.badge.set(text) {
            *self.badge_dirty = true;
        }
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
    expand_pending: bool,
    recovering: bool,
    /// 是否已註冊接收全螢幕通知（設定 hide_in_fullscreen 為 true 時）。
    appbar: bool,
    /// 有程式在膠囊這台螢幕上全螢幕：視窗已隱藏，不繪製、不計時。
    fullscreen: bool,
    /// 全螢幕期間被延後的通知數量，以及最後一則。
    deferred: u32,
    deferred_last: Option<(String, Color)>,
    /// 使用者點了瀏海把面板固定住：滑鼠離開也不收合，再點一下才收回。
    pinned: bool,
    /// 收合膠囊右側的標記（模組用 set_badge 設定）。
    badge: Badge,
    /// 標記改變了還沒畫（全螢幕期間只記住，恢復時畫一次）。
    badge_dirty: bool,
    /// 最後設定標記的模組代號。那個模組被移除時清掉標記，免得留下過期的值。
    badge_owner: Option<usize>,
    /// 右下角卡片視窗（只在顯示期間存在）。
    corner: Option<CornerCard>,
    /// 目前的頁面（`config.pages` 的索引）。只靠使用者點膠囊上的點點切換，不記到下次啟動。
    page: usize,
    /// 目前頁面上的模組在 `slots` 裡的索引，依面板上的順序。和 `layout.slots` 一一對應。
    shown: Vec<usize>,
    /// 編輯模式（在展開的面板上按右鍵）：可以拖曳模組排列、拖到點點換頁。
    editing: bool,
    /// 正在拖曳的模組。
    drag: Option<Drag>,
}

/// 拖曳中的模組。座標都是 visual 座標（DIP）。
struct Drag {
    /// 在 `shown`（也就是面板上）的位置。
    n: usize,
    /// 按下的點相對於模組左上角的位移，拖曳時模組跟著游標、不會跳。
    grab: (f32, f32),
    /// 按下的位置。移動超過一點點才算開始拖，避免手抖。
    from: (f32, f32),
    moved: bool,
}

/// 移動超過這個距離（DIP）才算拖曳。
const DRAG_SLOP: f32 = 4.0;

impl App {
    fn new(hwnd: HWND, config: Config, errors: Vec<String>) -> Result<Self> {
        let spring_close = Spring::new(0.35, 1.0);
        let gfx = Gfx::new(hwnd, &config.theme)?;
        let mut app = App {
            hwnd,
            gfx,
            layout: Layout::compute(RECT::default(), 96, &[], false, ovelo_api::Size::default()),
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
            expand_pending: false,
            recovering: false,
            appbar: false,
            fullscreen: false,
            deferred: 0,
            deferred_last: None,
            pinned: false,
            badge: Badge::default(),
            badge_dirty: false,
            badge_owner: None,
            corner: None,
            page: 0,
            shown: Vec::new(),
            editing: false,
            drag: None,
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
                self.slots.push(Slot { token, module, visual: self.gfx.add_slot()?, dirty: true, timers: 0 });
                fresh.push(token);
            } else {
                errors.push(format!("找不到模組「{id}」，目前可用：{}", modules::AVAILABLE.join("、")));
            }
        }
        for slot in old.into_iter().flatten() {
            self.kill_module_timers(&slot);
            self.gfx.remove_slot(&slot.visual);
            if self.badge_owner == Some(slot.token) {
                self.badge_owner = None;
                self.badge_dirty |= self.badge.set("");
            }
        }
        for slot in &mut self.slots {
            if let Err(e) = slot.module.configure(&cfg.module_table(slot.module.id())) {
                errors.push(e);
            }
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
        }
        Ok(())
    }

    /// 啟動完成後呼叫：每個模組都先收到一次 Hidden（面板此時是收著的），
    /// 需要背景工作的模組（例如音樂）可以在這裡取得 Waker 開始監聽，不必等第一次展開。
    fn start_modules(&mut self) -> Result<()> {
        self.dispatch_all(Event::Hidden);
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
                    self.start_activity("設定已套用".into(), Color::Accent, CONFIG_OK_MS)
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

    /// 依主螢幕的位置與 DPI、模組大小重新排版。只在啟動、DPI／螢幕改變、設定改變時執行。
    fn relayout(&mut self) -> Result<()> {
        unsafe {
            let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            GetMonitorInfoW(monitor, &mut info).ok()?;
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
            self.layout = Layout::compute(info.rcMonitor, dpi_x, &sizes, footer, room);
            let l = &self.layout;
            SetWindowPos(self.hwnd, Some(HWND_TOPMOST), l.win_x, l.win_y, l.win_w, l.win_h, SWP_NOACTIVATE)?;
        }
        self.draw_background(self.pinned)?;
        for (i, slot) in self.slots.iter_mut().enumerate() {
            match self.shown.iter().position(|&s| s == i) {
                Some(n) => {
                    self.gfx.place_slot(&mut slot.visual, &self.layout, self.layout.slots[n])?;
                    slot.dirty = true;
                }
                None => self.gfx.park_slot(&mut slot.visual)?,
            }
        }
        self.draw_dirty()?;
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
        self.gfx.place_badge(&self.layout)?;
        self.gfx.draw_badge(&self.layout, self.badge.as_str())?;
        self.badge_dirty = false;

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
        let theme = self.config.theme;
        let mut result = self.gfx.recreate_renderer(&theme).and_then(|()| self.relayout());
        if result.is_err() {
            result = (|| {
                self.gfx.release_target();
                let old = std::mem::replace(&mut self.gfx, Gfx::new(self.hwnd, &theme)?);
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
        result
    }

    // ── 模組 ──────────────────────────────────────────────

    fn dispatch(&mut self, index: usize, event: Event) {
        let visible = self.visible && self.shown.contains(&index);
        let slot = &mut self.slots[index];
        let mut cx = ModuleCx {
            hwnd: self.hwnd,
            token: slot.token,
            visible,
            dirty: &mut slot.dirty,
            timers: &mut slot.timers,
            activity: &mut self.pending_activity,
            rich: &mut self.pending_rich,
            badge: &mut self.badge,
            badge_dirty: &mut self.badge_dirty,
            badge_owner: &mut self.badge_owner,
        };
        slot.module.event(event, &mut cx);
    }

    /// 把本機 API 收到的資料交給指定模組。模組沒有啟用時直接忽略。
    fn deliver(&mut self, module_id: &str, data: &ovelo_api::Table) -> Result<()> {
        let Some(index) = self.slots.iter().position(|s| s.module.id() == module_id) else {
            return Ok(());
        };
        let visible = self.visible && self.shown.contains(&index);
        let slot = &mut self.slots[index];
        let mut cx = ModuleCx {
            hwnd: self.hwnd,
            token: slot.token,
            visible,
            dirty: &mut slot.dirty,
            timers: &mut slot.timers,
            activity: &mut self.pending_activity,
            rich: &mut self.pending_rich,
            badge: &mut self.badge,
            badge_dirty: &mut self.badge_dirty,
            badge_owner: &mut self.badge_owner,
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
        let accent = self.config.theme.accent;
        let mut dots = [accent; config::MAX_PAGES];
        let n = self.config.pages.len().clamp(1, config::MAX_PAGES);
        for (d, p) in dots.iter_mut().zip(&self.config.pages) {
            *d = p.color.unwrap_or(accent);
        }
        let empty = self.shown.is_empty();
        let editing = self.editing;
        let backdrop = gfx::Backdrop { empty, error: self.error.as_deref(), pinned, dots: &dots[..n], page: self.page, editing };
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
            let leaving: Vec<usize> = old.iter().copied().filter(|i| !self.shown.contains(i)).collect();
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
        if !self.visible {
            return Ok(false);
        }
        let mut drawn = false;
        for &i in &self.shown {
            let slot = &mut self.slots[i];
            if slot.dirty {
                self.gfx.draw_slot(&slot.visual, &self.layout, slot.module.as_mut())?;
                slot.dirty = false;
                drawn = true;
            }
        }
        Ok(drawn)
    }

    /// 處理完模組事件後呼叫：開始模組要求的即時活動、重畫有變動的模組，有變動才提交。
    fn flush(&mut self) -> Result<()> {
        let drawn = self.draw_badge()? | self.draw_dirty()?;
        let text = self.pending_activity.take();
        // 同一輪事件裡都有要求時，卡片優先（它本身就包含文字活動的資訊）
        if let Some((token, ms, placement)) = self.pending_rich.take()
            && self.start_rich(token, ms, placement)?
        {
            Ok(())
        } else if let Some((text, color, ms)) = text {
            self.start_activity(text, color, ms)
        } else if drawn {
            self.gfx.commit()
        } else {
            Ok(())
        }
    }

    /// 標記有改變就重畫那一小塊（不提交）。全螢幕時視窗已隱藏，不畫，等恢復時再畫。
    fn draw_badge(&mut self) -> Result<bool> {
        if !self.badge_dirty || self.fullscreen {
            return Ok(false);
        }
        self.badge_dirty = false;
        self.gfx.draw_badge(&self.layout, self.badge.as_str())?;
        Ok(true)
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

    /// 點擊：模組上交給模組；其他地方（瀏海、面板空白處）切換「固定」。
    /// 收合時點一下：立刻展開並固定；固定時再點一下：收回瀏海。
    fn on_click(&mut self, lp: LPARAM) -> Result<()> {
        let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
        let (x, y) = self.layout.client_to_dip(x, y);
        // 頁面點點：只有一頁時不算（那顆就是品牌綠點，點了照舊固定／收合）
        let pages = self.config.pages.len();
        let dot = if pages > 1 { (0..pages).find(|&i| self.layout.dot_hit(i, x, y)) } else { None };
        if self.target != Target::Expanded {
            self.expand_pending = false;
            self.kill_timer(TIMER_EXPAND);
            if let Some(page) = dot {
                self.switch_page(page)?;
            }
            self.set_pinned(true)?;
            return self.expand();
        }
        if let Some(page) = dot {
            return self.switch_page(page);
        }
        // 編輯模式：模組不接受點擊（按下去是拖曳），點空白處也不收合
        if self.editing {
            return Ok(());
        }
        if let Some(n) = self.layout.slots.iter().position(|r| r.contains(x, y)) {
            let r = self.layout.slots[n];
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
        if let Some(n) = self.layout.slots.iter().position(|r| r.contains(x, y)) {
            let r = self.layout.slots[n];
            self.dispatch(self.shown[n], Event::Wheel { x: x - r.x, y: y - r.y, notches: f32::from(delta) / WHEEL_DELTA as f32 });
            return self.flush();
        }
        Ok(())
    }

    // ── 編輯模式與拖曳 ────────────────────────────────────

    /// 右鍵：展開時切換編輯模式（進入時固定面板，避免拖到一半收合）。收合時不做事。
    fn on_right_click(&mut self) -> Result<()> {
        if self.target != Target::Expanded {
            return Ok(());
        }
        self.cancel_drag();
        self.editing = !self.editing;
        if self.editing {
            self.kill_timer(TIMER_COLLAPSE);
            self.pinned = true;
        }
        self.draw_background(self.pinned)?;
        self.relayout_slots()?;
        self.gfx.commit()
    }

    fn client_dip(&self, lp: LPARAM) -> (f32, f32) {
        let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
        self.layout.client_to_dip(x, y)
    }

    /// 按下左鍵：編輯模式下按在模組上就準備拖曳。
    fn on_button_down(&mut self, lp: LPARAM) {
        if !self.editing || self.target != Target::Expanded {
            return;
        }
        let (x, y) = self.client_dip(lp);
        if let Some(n) = self.layout.slots.iter().position(|r| r.contains(x, y)) {
            let r = self.layout.slots[n];
            self.drag = Some(Drag { n, grab: (x - r.x, y - r.y), from: (x, y), moved: false });
            // 拖出視窗外也要收到移動和放開
            unsafe { SetCapture(self.hwnd) };
        }
    }

    /// 拖曳中移動：模組跟著游標。只在拖曳期間、每次滑鼠移動才更新（使用者看得到的動作，不是輪詢）。
    fn on_drag_move(&mut self, lp: LPARAM) -> Result<()> {
        let (x, y) = self.client_dip(lp);
        let Some(d) = self.drag.as_mut() else { return Ok(()) };
        let raise = !d.moved;
        if !d.moved {
            if (x - d.from.0).abs() < DRAG_SLOP && (y - d.from.1).abs() < DRAG_SLOP {
                return Ok(());
            }
            d.moved = true;
        }
        let (n, grab) = (d.n, d.grab);
        let slot = &self.slots[self.shown[n]];
        self.gfx.drag_slot(&slot.visual, &self.layout, x - grab.0, y - grab.1, raise)?;
        self.gfx.commit()
    }

    /// 放開：拖到另一頁的點點就移過去；否則依放下的位置重新排序。結果寫回設定檔。
    fn on_drop(&mut self, lp: LPARAM) -> Result<()> {
        // 先取出拖曳狀態再放開擷取：ReleaseCapture 會同步送來 WM_CAPTURECHANGED，
        // 那時 drag 若還在，會被當成「拖曳被打斷」而取消，放下就沒有作用
        let Some(d) = self.drag.take() else { return Ok(()) };
        unsafe {
            let _ = ReleaseCapture();
        }
        let (x, y) = self.client_dip(lp);
        if !d.moved {
            return Ok(());
        }
        let id = self.slots[self.shown[d.n]].module.id().to_owned();
        let pages = self.config.pages.len();
        let target = if pages > 1 { (0..pages).find(|&i| self.layout.dot_hit(i, x, y)) } else { None };
        let mut changes = Vec::new();
        match target {
            Some(t) if t != self.page => {
                let mut here = self.config.pages[self.page].modules.clone();
                here.retain(|m| *m != id);
                let mut there = self.config.pages[t].modules.clone();
                if !there.contains(&id) {
                    there.push(id);
                }
                changes.push((self.page, here));
                changes.push((t, there));
            }
            _ => {
                // 依拖曳後的模組中心，數有幾個其他模組在它左邊，就是新的位置
                let r = self.layout.slots[d.n];
                let center = x - d.grab.0 + r.w / 2.0;
                let mut order: Vec<String> = Vec::new();
                for (k, rect) in self.layout.slots.iter().enumerate() {
                    if k != d.n && rect.x + rect.w / 2.0 < center {
                        order.push(self.slots[self.shown[k]].module.id().to_owned());
                    }
                }
                order.push(id.clone());
                for (k, _) in self.layout.slots.iter().enumerate() {
                    let other = self.slots[self.shown[k]].module.id();
                    if !order.iter().any(|m| m == other) {
                        order.push(other.to_owned());
                    }
                }
                // 設定裡有、但沒建立起來的模組（例如名稱打錯）留在最後，不要弄丟
                for m in &self.config.pages[self.page].modules {
                    if !order.contains(m) {
                        order.push(m.clone());
                    }
                }
                if order != self.config.pages[self.page].modules {
                    changes.push((self.page, order));
                }
            }
        }
        if changes.is_empty() {
            // 放回原位：位置還原
            self.relayout_slots()?;
            return self.gfx.commit();
        }
        self.save_pages(&changes)
    }

    /// 拖曳被打斷（例如別的視窗搶走滑鼠）：放回原位，不存檔。
    fn cancel_drag(&mut self) {
        if self.drag.take().is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
            let _ = self.relayout_slots().and_then(|()| self.gfx.commit());
        }
    }

    /// 把模組放回版面上的位置（不重建 surface、不重畫）。拖曳取消或放回原位時用。
    fn relayout_slots(&mut self) -> Result<()> {
        for (n, &i) in self.shown.iter().enumerate() {
            let r = self.layout.slots[n];
            self.gfx.drag_slot(&self.slots[i].visual, &self.layout, r.x, r.y, false)?;
        }
        Ok(())
    }

    /// 把頁面的新模組清單寫回設定檔並立即套用。只換掉那幾個陣列的文字，註解與排版原樣保留。
    /// 立即套用後，設定檔監看隨後送來的通知會看到內容沒變而略過，不會再顯示「設定已套用」。
    fn save_pages(&mut self, changes: &[(usize, Vec<String>)]) -> Result<()> {
        let path = config::path();
        let mut src = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(_) => {
                self.relayout_slots()?;
                return self.start_activity("讀不到設定檔，排列沒有存下來".into(), Color::Danger, CONFIG_ERROR_MS);
            }
        };
        for (page, modules) in changes {
            let (section, key) = config::page_location(&self.config.pages[*page]);
            src = config::set_array(&src, &section, key, modules);
        }
        if std::fs::write(&path, &src).is_err() {
            self.relayout_slots()?;
            return self.start_activity("存不了設定檔，排列沒有存下來".into(), Color::Danger, CONFIG_ERROR_MS);
        }
        match config::load(&path) {
            Ok((cfg, errors)) => self.apply_config(cfg, errors, true),
            Err(e) => {
                self.error = Some(e);
                self.relayout()
            }
        }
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
        self.activity = Some(ActiveNotice { text, color, sticky, rich: None });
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
            Some(ActiveNotice { text: String::new(), color: Color::Accent, sticky: false, rich: Some(token) });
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
        let covers = fullscreen::foreground_covers(self.layout.monitor);
        if opening && covers && !self.fullscreen {
            self.enter_fullscreen()
        } else if !opening && !covers && self.fullscreen {
            self.exit_fullscreen()
        } else {
            Ok(())
        }
    }

    /// 啟動時如果已經有全螢幕程式在這台螢幕上，直接以隱藏狀態開始。回傳是否隱藏。
    fn start_hidden_if_fullscreen(&mut self) -> bool {
        if self.appbar && fullscreen::system_busy() && fullscreen::foreground_covers(self.layout.monitor) {
            self.fullscreen = true;
        }
        self.fullscreen
    }

    /// 進入全螢幕：立刻收起（不播動畫）、停掉所有計時器、隱藏視窗。之後完全不繪製、不喚醒。
    fn enter_fullscreen(&mut self) -> Result<()> {
        self.fullscreen = true;
        for id in [TIMER_EXPAND, TIMER_COLLAPSE, TIMER_REGION, TIMER_ACTIVITY] {
            self.kill_timer(id);
        }
        self.expand_pending = false;
        self.tracking_mouse = false;
        // 停留型的活動（例如「Claude 需要你回應」）使用者還沒看到，不能因為進入全螢幕就消失：算進延後的通知裡。
        // 一般活動時間到本來就會消失，直接收掉。
        if let Some(a) = self.activity.take().filter(|a| a.sticky) {
            self.deferred += 1;
            self.deferred_last = Some((a.text, a.color));
        }
        self.gfx.show_activity(false)?;
        self.gfx.hide_rich();
        self.corner_destroy();

        self.cancel_drag();
        self.editing = false;
        self.pinned = false;
        self.target = Target::Collapsed;
        let shape = self.layout.collapsed;
        let spring = self.spring_close;
        self.tracks = [shape.left, shape.right, shape.bottom, shape.radius].map(|v| Track::still(v, spring));
        self.gfx.set_shape(shape, self.layout.border)?;
        self.set_hit_region(Target::Collapsed);

        if self.visible {
            self.visible = false;
            for slot in &mut self.slots {
                for id in 0..MAX_TIMERS {
                    if slot.timers & (1 << id) != 0 {
                        unsafe {
                            let _ = KillTimer(Some(self.hwnd), module_timer_id(slot.token, id));
                        }
                    }
                }
                slot.timers = 0;
            }
            self.dispatch_shown(Event::Hidden);
            // 模組在 Hidden 裡要求的活動會被 start_activity 延後
            self.flush()?;
        }
        self.gfx.commit()?;
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        Ok(())
    }

    /// 離開全螢幕：顯示回來；期間有通知的話，用一則即時活動告訴使用者。
    fn exit_fullscreen(&mut self) -> Result<()> {
        self.fullscreen = false;
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
        if self.draw_badge()? {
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
        self.cancel_drag();
        if self.editing {
            self.editing = false;
            self.pinned = false;
            self.draw_background(false)?;
        }
        self.set_pinned(false)?;
        // 停留型的通知：使用者已經展開看過了，收合時一起收掉
        if self.activity.as_ref().is_some_and(|a| a.sticky) {
            self.activity = None;
        }
        self.restyle_activity(false)?;
        self.animate_to(self.rest_target())?;
        if self.visible {
            self.visible = false;
            for slot in &mut self.slots {
                for id in 0..MAX_TIMERS {
                    if slot.timers & (1 << id) != 0 {
                        unsafe {
                            let _ = KillTimer(Some(self.hwnd), module_timer_id(slot.token, id));
                        }
                    }
                }
                slot.timers = 0;
            }
            self.dispatch_shown(Event::Hidden);
            self.flush()?;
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

    fn on_mouse_move(&mut self) {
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
        if self.target != Target::Expanded && !self.expand_pending {
            self.expand_pending = true;
            unsafe { SetTimer(Some(self.hwnd), TIMER_EXPAND, self.config.hover_delay_ms.max(1), None) };
        }
    }

    fn on_mouse_leave(&mut self) {
        self.tracking_mouse = false;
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
                self.expand()
            }
            TIMER_COLLAPSE => self.collapse(),
            TIMER_REGION => self.on_shrink_done(),
            TIMER_CONFIG => self.reload_config(),
            TIMER_ACTIVITY => self.end_activity(),
            TIMER_CORNER => self.corner_out(),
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
                if (*app).drag.is_some() {
                    check(hwnd, (*app).on_drag_move(lp));
                } else {
                    (*app).on_mouse_move();
                }
            }
            WM_LBUTTONDOWN => (*app).on_button_down(lp),
            WM_CAPTURECHANGED if (*app).drag.is_some() && HWND(lp.0 as _) != hwnd => (*app).cancel_drag(),
            WM_MOUSELEAVE => (*app).on_mouse_leave(),
            WM_LBUTTONUP => {
                if (*app).drag.is_some() {
                    check(hwnd, (*app).on_drop(lp));
                } else {
                    check(hwnd, (*app).on_click(lp));
                }
            }
            WM_MOUSEWHEEL => check(hwnd, (*app).on_wheel(wp, lp)),
            WM_TIMER => check(hwnd, (*app).on_timer(wp.0)),
            WM_APP_WAKE => {
                (*app).dispatch_token(wp.0, Event::Wake);
                check(hwnd, (*app).flush());
            }
            WM_APP_CONFIG => {
                SetTimer(Some(hwnd), TIMER_CONFIG, CONFIG_DEBOUNCE_MS, None);
            }
            WM_APP_RELAYOUT => check(hwnd, (*app).relayout()),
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
            WM_APP_TRAY => match tray::on_event(hwnd, (lp.0 & 0xFFFF) as u32) {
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
            // 右鍵：展開時切換編輯模式（結束程式改到系統匣選單）
            WM_RBUTTONUP => check(hwnd, (*app).on_right_click()),
            WM_DESTROY => {
                tray::remove(hwnd);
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
        return Ok(());
    };
    trace::mark("建立本機 API 管道");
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
        let app = Box::into_raw(Box::new(App::new(hwnd, cfg, errors)?));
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
