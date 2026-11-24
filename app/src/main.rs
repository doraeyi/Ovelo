// 不開主控台視窗
#![windows_subsystem = "windows"]

mod config;
mod fullscreen;
mod gfx;
mod ipc;
mod layout;
mod lazy;
mod modules;
mod spring;
mod trace;

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use ovelo_api::{Color, Context, Event, MAX_TIMERS, Module, Waker};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateRectRgnIndirect, GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, SetWindowRgn,
};
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::Ime::ImmDisableIME;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Error, Result, w};

use config::Config;
use gfx::{Gfx, SlotVisual};
use layout::{Layout, Shape};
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
/// 子母畫面的變形動畫播完，才掛上影片縮圖（縮圖不能跟著 DirectComposition 動畫變形）。
const TIMER_PIP_SHOW: usize = 6;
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
/// 框選影片範圍的視窗結束了（結果在 lazy::take_picked）。
const WM_APP_LAZY_PICKED: u32 = WM_APP + 7;
/// 偷懶模式的來源視窗移動／縮放結束或縮到最小。wParam 為 lazy::SOURCE_*。
const WM_APP_LAZY_SOURCE: u32 = WM_APP + 8;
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
    /// 偷懶模式：長方形的子母畫面，顯示正在播放的影片。
    Pip,
}

/// 偷懶模式的狀態。
struct Lazy {
    source: HWND,
    /// 記住影片範圍用的來源名稱（例如 `chrome.exe|YouTube`）。
    key: String,
    region: lazy::Region,
    /// 固定懸浮：滑鼠離開也不收起。
    pinned: bool,
    /// 影片縮圖。變形動畫播完才建立。
    thumb: Option<lazy::Thumb>,
    _watch: Option<lazy::SourceWatch>,
    /// 正在播放縮回動畫；播完才把視窗縮回原本大小（不在動畫中改視窗大小）。
    exiting: bool,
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
}

/// 核心提供給模組的 Context。
struct ModuleCx<'a> {
    hwnd: HWND,
    token: usize,
    visible: bool,
    dirty: &'a mut bool,
    timers: &'a mut u16,
    activity: &'a mut Option<ActivityRequest>,
    lazy: &'a mut Option<HWND>,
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

    fn start_lazy(&mut self, source: HWND) {
        *self.lazy = Some(source);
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
    /// 偷懶模式（子母畫面）。
    lazy: Option<Lazy>,
    /// 模組在事件處理中要求的偷懶模式來源，處理完事件後才開始。
    pending_lazy: Option<HWND>,
    /// 正在找影片範圍的來源、名稱，以及是自動偵測（true）還是使用者框選（false）。
    picking: Option<(HWND, String, bool)>,
}

impl App {
    fn new(hwnd: HWND, config: Config, errors: Vec<String>) -> Result<Self> {
        let spring_close = Spring::new(0.35, 1.0);
        let gfx = Gfx::new(hwnd, &config.theme)?;
        let mut app = App {
            hwnd,
            gfx,
            layout: Layout::compute(RECT::default(), 96, &[], false, None),
            config: Config::default(),
            error: None,
            slots: Vec::new(),
            next_token: 0,
            target: Target::Collapsed,
            visible: false,
            activity: None,
            pending_activity: None,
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
            lazy: None,
            pending_lazy: None,
            picking: None,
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
        self.sync_fullscreen_watch()?;

        if relayout {
            self.relayout()?;
            // 新加入的模組要馬上收到第一個事件（開著是 Shown，收著是 Hidden），
            // 才能取得 Waker、啟動背景工作；否則要等使用者展開過一次面板才會開始運作
            let event = if self.visible { Event::Shown } else { Event::Hidden };
            for token in fresh {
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

            // 縮回動畫播到一半就要重新排版（例如換了 DPI）：直接結束偷懶模式，回到原本的視窗大小
            if self.lazy.as_ref().is_some_and(|l| l.exiting) {
                self.lazy = None;
            }
            let sizes: Vec<_> = self.slots.iter().map(|s| s.module.size()).collect();
            let pip = self.lazy.as_ref().map(|l| lazy::pip_size(l.source, l.region));
            self.layout = Layout::compute(info.rcMonitor, dpi_x, &sizes, self.error.is_some(), pip);
            let l = &self.layout;
            SetWindowPos(self.hwnd, Some(HWND_TOPMOST), l.win_x, l.win_y, l.win_w, l.win_h, SWP_NOACTIVATE)?;
        }
        self.gfx.draw_background(&self.layout, self.slots.is_empty(), self.error.as_deref())?;
        for (slot, rect) in self.slots.iter_mut().zip(&self.layout.slots) {
            self.gfx.place_slot(&mut slot.visual, &self.layout, *rect)?;
            slot.dirty = true;
        }
        self.draw_dirty()?;
        self.gfx.place_activity(&self.layout)?;
        if let Some(a) = &self.activity {
            self.gfx.draw_activity(&self.layout, &a.text, a.color, self.target == Target::Expanded)?;
        }
        if self.layout.pip.is_some() {
            self.gfx.place_pip(&self.layout)?;
            self.draw_pip()?;
            self.update_thumb();
        } else {
            self.gfx.remove_pip();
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
                if self.activity.is_some() {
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
        let slot = &mut self.slots[index];
        let mut cx = ModuleCx {
            hwnd: self.hwnd,
            token: slot.token,
            visible: self.visible,
            dirty: &mut slot.dirty,
            timers: &mut slot.timers,
            activity: &mut self.pending_activity,
            lazy: &mut self.pending_lazy,
        };
        slot.module.event(event, &mut cx);
    }

    /// 把本機 API 收到的資料交給指定模組。模組沒有啟用時直接忽略。
    fn deliver(&mut self, module_id: &str, data: &ovelo_api::Table) -> Result<()> {
        let Some(slot) = self.slots.iter_mut().find(|s| s.module.id() == module_id) else {
            return Ok(());
        };
        let mut cx = ModuleCx {
            hwnd: self.hwnd,
            token: slot.token,
            visible: self.visible,
            dirty: &mut slot.dirty,
            timers: &mut slot.timers,
            activity: &mut self.pending_activity,
            lazy: &mut self.pending_lazy,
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

    /// 重畫有變動的模組（不提交）。面板收起時什麼都不畫，等展開時再畫。
    fn draw_dirty(&mut self) -> Result<bool> {
        if !self.visible {
            return Ok(false);
        }
        let mut drawn = false;
        for slot in &mut self.slots {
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
        let drawn = self.draw_dirty()?;
        if let Some(source) = self.pending_lazy.take() {
            self.start_lazy(source)?;
        }
        if let Some((text, color, ms)) = self.pending_activity.take() {
            self.start_activity(text, color, ms)
        } else if drawn {
            self.gfx.commit()
        } else {
            Ok(())
        }
    }

    /// 停掉所有模組計時器並通知模組面板已收起。之後要呼叫 flush。
    fn hide_modules(&mut self) {
        if !self.visible {
            return;
        }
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
        self.dispatch_all(Event::Hidden);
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

    fn on_click(&mut self, lp: LPARAM) -> Result<()> {
        let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
        let (x, y) = self.layout.client_to_dip(x, y);
        if self.target == Target::Pip {
            return self.on_pip_click(x, y);
        }
        if !self.visible {
            return Ok(());
        }
        if let Some(i) = self.layout.slots.iter().position(|r| r.contains(x, y)) {
            let r = self.layout.slots[i];
            self.dispatch(i, Event::Click { x: x - r.x, y: y - r.y });
            self.flush()?;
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
        let sticky = ms == 0;
        if sticky {
            self.kill_timer(TIMER_ACTIVITY);
        } else {
            unsafe { SetTimer(Some(self.hwnd), TIMER_ACTIVITY, ms.max(500), None) };
        }
        if self.target == Target::Pip {
            // 子母畫面：影片蓋住上方，活動顯示在下方的控制列
            self.activity = Some(ActiveNotice { text, color, sticky });
            self.draw_pip()?;
            return self.gfx.commit();
        }
        let expanded = self.target == Target::Expanded;
        self.gfx.draw_activity(&self.layout, &text, color, expanded)?;
        self.gfx.show_activity(true)?;
        self.activity = Some(ActiveNotice { text, color, sticky });
        match self.target {
            Target::Collapsed => self.animate_to(Target::Activity),
            Target::Expanded => {
                // 展開時小小一行字很容易漏看：閃兩下
                self.gfx.blink_activity()?;
                self.gfx.commit()
            }
            Target::Activity | Target::Pip => self.gfx.commit(),
        }
    }

    /// 展開／收合時，活動在醒目樣式（展開）與簡潔樣式（收合時膠囊已拉長）之間切換。不提交。
    fn restyle_activity(&mut self, expanded: bool) -> Result<()> {
        match &self.activity {
            Some(a) => self.gfx.draw_activity(&self.layout, &a.text, a.color, expanded),
            None => Ok(()),
        }
    }

    fn end_activity(&mut self) -> Result<()> {
        self.activity = None;
        match self.target {
            // 等收合動畫播完（TIMER_REGION）才拿掉文字，避免縮回途中文字突然消失
            Target::Activity => self.animate_to(Target::Collapsed),
            Target::Pip => {
                self.draw_pip()?;
                self.gfx.commit()
            }
            Target::Collapsed | Target::Expanded => {
                self.gfx.show_activity(false)?;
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
        for id in [TIMER_EXPAND, TIMER_COLLAPSE, TIMER_REGION, TIMER_ACTIVITY, TIMER_PIP_SHOW] {
            self.kill_timer(id);
        }
        // 偷懶模式直接結束（通常就是來源影片切成全螢幕了），視窗縮回原本大小
        let had_lazy = self.lazy.take().is_some();
        self.gfx.remove_pip();
        self.expand_pending = false;
        self.tracking_mouse = false;
        // 停留型的活動（例如「Claude 需要你回應」）使用者還沒看到，不能因為進入全螢幕就消失：算進延後的通知裡。
        // 一般活動時間到本來就會消失，直接收掉。
        if let Some(a) = self.activity.take().filter(|a| a.sticky) {
            self.deferred += 1;
            self.deferred_last = Some((a.text, a.color));
        }
        self.gfx.show_activity(false)?;

        self.target = Target::Collapsed;
        let shape = self.layout.collapsed;
        let spring = self.spring_close;
        self.tracks = [shape.left, shape.right, shape.bottom, shape.radius].map(|v| Track::still(v, spring));
        self.gfx.set_shape(shape, self.layout.border)?;
        self.set_hit_region(Target::Collapsed);
        if had_lazy {
            self.relayout()?;
        }

        if self.visible {
            self.hide_modules();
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
            self.dispatch_all(Event::Shown);
            // 在動畫提交前畫好，展開的第一幀就是最新內容
            self.draw_dirty()?;
        }
        self.restyle_activity(true)?;
        self.animate_to(Target::Expanded)?;
        self.flush()
    }

    fn collapse(&mut self) -> Result<()> {
        // 停留型的通知：使用者已經展開看過了，收合時一起收掉
        if self.activity.as_ref().is_some_and(|a| a.sticky) {
            self.activity = None;
        }
        self.restyle_activity(false)?;
        self.animate_to(self.rest_target())?;
        if self.visible {
            self.hide_modules();
            self.flush()?;
        }
        Ok(())
    }

    fn shape_of(&self, target: Target) -> Shape {
        match target {
            Target::Collapsed => self.layout.collapsed,
            Target::Activity => self.layout.activity,
            Target::Expanded => self.layout.expanded,
            Target::Pip => self.layout.pip.map_or(self.layout.expanded, |p| p.shape),
        }
    }

    // ── 偷懶模式 ──────────────────────────────────────────

    /// 模組（或本機 API）要求開子母畫面。這個來源還沒框選過影片範圍時，先讓使用者框選。
    fn start_lazy(&mut self, source: HWND) -> Result<()> {
        if self.fullscreen || self.picking.is_some() {
            return Ok(());
        }
        if self.lazy.as_ref().is_some_and(|l| l.source == source && !l.exiting) {
            return Ok(());
        }
        let usable = unsafe { IsWindow(Some(source)).as_bool() && !IsIconic(source).as_bool() };
        if !usable || lazy::client_size(source).is_none() {
            return self.start_activity("找不到可以顯示的影片視窗".into(), Color::Danger, CONFIG_ERROR_MS);
        }
        // 先自動找影片位置（每次都找：同一個網站的影片位置也會變，例如 YouTube 的劇院模式）；
        // 找不到才用之前手動框選的範圍，再沒有才請使用者框選
        let key = ovelo_api::lazy::source_key(source);
        lazy::detect_region(self.hwnd, source, WM_APP_LAZY_PICKED);
        self.picking = Some((source, key, true));
        Ok(())
    }

    fn open_picker(&mut self, source: HWND, key: String) -> Result<()> {
        if lazy::open_picker(self.hwnd, source, WM_APP_LAZY_PICKED).is_ok() {
            self.picking = Some((source, key, false));
        }
        Ok(())
    }

    /// 自動偵測或框選結束：開始（或更新）子母畫面。手動框選的範圍會記住。
    fn on_picked(&mut self) -> Result<()> {
        let Some((source, key, auto)) = self.picking.take() else { return Ok(()) };
        let region = match (lazy::take_picked(), auto) {
            (Some(r), true) => r,
            (Some(r), false) => {
                lazy::save_region(&key, r);
                r
            }
            (None, true) => match lazy::load_region(&key) {
                Some(r) => r,
                None => return self.open_picker(source, key),
            },
            (None, false) => return Ok(()),
        };
        match &mut self.lazy {
            Some(l) if l.source == source && !l.exiting => {
                l.region = region;
                // 長寬比可能變了：重新排版（目前沒有動畫，可以直接改視窗大小）
                self.relayout()
            }
            _ => self.begin_pip(source, key, region),
        }
    }

    fn begin_pip(&mut self, source: HWND, key: String, region: lazy::Region) -> Result<()> {
        if self.fullscreen {
            return Ok(());
        }
        self.kill_timer(TIMER_COLLAPSE);
        self.kill_timer(TIMER_EXPAND);
        self.expand_pending = false;
        // 先拿掉舊的（包含縮回途中的），再建立新的監看（舊的監看結束時會清掉共用狀態）
        self.lazy = None;
        let watch = lazy::watch_source(self.hwnd, source, WM_APP_LAZY_SOURCE);
        // 使用者要一邊做別的事一邊看：滑鼠離開不收起。點一下畫面「固定」，再點一下才回到動態島
        self.lazy = Some(Lazy { source, key, region, pinned: false, thumb: None, _watch: watch, exiting: false });
        // 放大視窗（目前沒有在播動畫），再從目前的形狀變形成長方形
        self.relayout()?;
        self.animate_to(Target::Pip)?;
        let end = self.tracks.iter().map(Track::end_time).fold(0.0, f32::max);
        unsafe { SetTimer(Some(self.hwnd), TIMER_PIP_SHOW, (end * 1000.0).ceil() as u32 + 16, None) };
        self.hide_modules();
        // 不在這裡啟動「滑鼠離開就收起」：從框選視窗或本機 API 開始時滑鼠本來就不在上面，
        // 要等滑鼠移上來再離開（on_mouse_leave）才算
        self.flush()
    }

    /// 變形動畫播完：掛上影片縮圖。
    fn show_thumb(&mut self) -> Result<()> {
        if self.target != Target::Pip {
            return Ok(());
        }
        let Some(l) = &mut self.lazy else { return Ok(()) };
        if l.thumb.is_none() {
            match lazy::Thumb::register(self.hwnd, l.source) {
                Ok(t) => l.thumb = Some(t),
                Err(_) => {
                    self.exit_lazy()?;
                    return self.start_activity("無法顯示這個視窗的畫面".into(), Color::Danger, CONFIG_ERROR_MS);
                }
            }
        }
        self.update_thumb();
        Ok(())
    }

    /// 依目前版面與來源視窗大小更新縮圖位置。來源視窗已經關閉時結束偷懶模式。
    fn update_thumb(&mut self) {
        let (Some(l), Some(p)) = (&self.lazy, self.layout.pip) else { return };
        if let Some(t) = &l.thumb
            && t.update(l.source, p.video_px, l.region).is_err()
        {
            // 不能在這裡直接結束（呼叫端可能正在排版），排到訊息佇列
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_APP_LAZY_SOURCE, WPARAM(lazy::SOURCE_MINIMIZED), LPARAM(0));
            }
        }
    }

    fn draw_pip(&mut self) -> Result<()> {
        let Some(l) = &self.lazy else { return Ok(()) };
        let view = gfx::PipView { pinned: l.pinned, notice: self.activity.as_ref().map(|a| (a.text.as_str(), a.color)) };
        self.gfx.draw_pip(&self.layout, &view)
    }

    /// 結束偷懶模式：拿掉縮圖，縮回動態島。動畫播完（on_shrink_done）才把視窗縮回原本大小。
    fn exit_lazy(&mut self) -> Result<()> {
        let Some(l) = &mut self.lazy else { return Ok(()) };
        if l.exiting {
            return Ok(());
        }
        l.thumb = None;
        l._watch = None;
        self.kill_timer(TIMER_PIP_SHOW);
        self.kill_timer(TIMER_COLLAPSE);
        self.gfx.remove_pip();
        // 回到收合或即時活動：活動文字改回簡潔樣式
        match &self.activity {
            Some(a) => {
                self.gfx.draw_activity(&self.layout, &a.text, a.color, false)?;
                self.gfx.show_activity(true)?;
            }
            None => self.gfx.show_activity(false)?,
        }
        self.animate_to(self.rest_target())?;
        // 放在 animate_to 之後：animate_to 看到 exiting 會當成「縮回途中被打斷」
        if let Some(l) = &mut self.lazy {
            l.exiting = true;
        }
        Ok(())
    }

    /// 縮回途中又要播別的動畫（例如滑鼠又移上來要展開）：先把視窗縮回原本大小。
    fn finish_lazy_exit(&mut self) -> Result<()> {
        if self.lazy.as_ref().is_some_and(|l| l.exiting) {
            self.lazy = None;
            self.relayout()?;
        }
        Ok(())
    }

    /// 來源視窗發生變化。
    fn on_lazy_source(&mut self, what: usize) -> Result<()> {
        match what {
            lazy::SOURCE_MOVED => {
                self.update_thumb();
                Ok(())
            }
            _ => self.exit_lazy(),
        }
    }

    /// 子母畫面上的點擊：控制列左邊「重新框選」、右邊「關閉」；其他地方：沒固定就固定，已固定就回到動態島。
    fn on_pip_click(&mut self, x: f32, y: f32) -> Result<()> {
        let (Some(p), Some(l)) = (self.layout.pip, &mut self.lazy) else { return Ok(()) };
        if l.exiting {
            return Ok(());
        }
        if p.bar.contains(x, y) && x < p.bar.x + gfx::PIP_BUTTON_W {
            let (source, key) = (l.source, l.key.clone());
            self.kill_timer(TIMER_COLLAPSE);
            return self.open_picker(source, key);
        }
        if (p.bar.contains(x, y) && x > p.bar.x + p.bar.w - gfx::PIP_BUTTON_W) || l.pinned {
            return self.exit_lazy();
        }
        l.pinned = true;
        self.draw_pip()?;
        self.gfx.commit()
    }

    /// 播放動畫到目標狀態。中途被打斷時，從目前的位置接續，不會跳動。
    fn animate_to(&mut self, target: Target) -> Result<()> {
        self.finish_lazy_exit()?;
        let now = self.anim_start.elapsed().as_secs_f32();
        let current = self.tracks.map(|t| t.value_at(now));
        let dest = self.shape_of(target);
        // 變大用有一點回彈的彈簧，變小用不回彈的彈簧
        let grows = matches!(target, Target::Expanded | Target::Pip)
            || (target == Target::Activity && self.target == Target::Collapsed);
        let (spring, width_lag, height_lag) = match (grows, target) {
            (true, Target::Expanded | Target::Pip) => (self.spring_open, 0.0, OPEN_HEIGHT_LAG),
            (true, _) => (self.spring_open, 0.0, 0.0),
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
        // 偷懶模式的縮回動畫播完：視窗縮回原本大小
        self.finish_lazy_exit()?;
        self.set_hit_region(self.target);
        if self.activity.is_none() {
            self.gfx.show_activity(false)?;
            self.gfx.commit()?;
        }
        Ok(())
    }

    fn set_hit_region(&self, target: Target) {
        let l = &self.layout;
        let rect = match target {
            Target::Collapsed => l.capsule_hit_rect(&l.collapsed),
            Target::Activity => l.capsule_hit_rect(&l.activity),
            Target::Expanded => l.expanded_hit_rect(),
            Target::Pip => l.pip_hit_rect(),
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
            // 滑鼠移到子母畫面上：順便確認來源視窗大小（範圍是比例，視窗最大化等不會發出移動結束的事件）
            if self.target == Target::Pip {
                self.update_thumb();
            }
        }
        self.kill_timer(TIMER_COLLAPSE);
        if self.target == Target::Pip {
            return;
        }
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
        if self.target == Target::Expanded {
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
            TIMER_COLLAPSE if self.target == Target::Pip => self.exit_lazy(),
            TIMER_COLLAPSE => self.collapse(),
            TIMER_REGION => self.on_shrink_done(),
            TIMER_PIP_SHOW => self.show_thumb(),
            TIMER_CONFIG => self.reload_config(),
            TIMER_ACTIVITY => self.end_activity(),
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
            WM_MOUSEMOVE => (*app).on_mouse_move(),
            WM_MOUSELEAVE => (*app).on_mouse_leave(),
            WM_LBUTTONUP => check(hwnd, (*app).on_click(lp)),
            WM_TIMER => check(hwnd, (*app).on_timer(wp.0)),
            WM_APP_WAKE => {
                (*app).dispatch_token(wp.0, Event::Wake);
                check(hwnd, (*app).flush());
            }
            WM_APP_CONFIG => {
                SetTimer(Some(hwnd), TIMER_CONFIG, CONFIG_DEBOUNCE_MS, None);
            }
            WM_APP_RELAYOUT => check(hwnd, (*app).relayout()),
            WM_APP_LAZY_PICKED => check(hwnd, (*app).on_picked()),
            WM_APP_LAZY_SOURCE => check(hwnd, (*app).on_lazy_source(wp.0)),
            WM_APP_NOTIFY => {
                for item in ipc::take_inbound() {
                    match item {
                        ipc::Inbound::Notice(n) => {
                            let color = if n.danger { Color::Danger } else { Color::Accent };
                            check(hwnd, (*app).start_activity(n.text, color, n.duration_ms));
                        }
                        ipc::Inbound::Send { module, data } => check(hwnd, (*app).deliver(&module, &data)),
                        ipc::Inbound::Lazy { title } => match ovelo_api::lazy::find_video_window(&title) {
                            Some(source) => check(hwnd, (*app).start_lazy(source)),
                            None => check(
                                hwnd,
                                (*app).start_activity(format!("找不到正在顯示「{title}」的視窗"), Color::Danger, CONFIG_ERROR_MS),
                            ),
                        },
                    }
                }
            }
            WM_APP_APPBAR if wp.0 as u32 == fullscreen::ABN_FULLSCREENAPP => {
                check(hwnd, (*app).on_fullscreen_notice(lp.0 != 0));
            }
            // 檔案總管重新啟動後，AppBar 註冊會消失，要重新註冊
            m if m != 0 && m == WM_TASKBAR_CREATED.load(Ordering::Relaxed) => {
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
            // 原型階段：右鍵結束程式。
            WM_RBUTTONUP => {
                let _ = DestroyWindow(hwnd);
            }
            WM_DESTROY => {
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
