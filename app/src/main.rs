// 不開主控台視窗
#![windows_subsystem = "windows"]

mod gfx;
mod layout;
mod spring;
mod trace;

use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateRectRgnIndirect, GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, SetWindowRgn,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::Ime::ImmDisableIME;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Error, Result, w};

use gfx::Gfx;
use layout::{Layout, Shape};
use spring::{Spring, Track};

// ── 互動參數 ─────────────────────────────────────────────
/// 滑鼠停留多久才展開。避免滑鼠只是經過（例如要點瀏覽器分頁）就誤觸。
const HOVER_DELAY_MS: u32 = 120;
/// 滑鼠離開多久才收合。允許短暫滑出邊界。
const LEAVE_DELAY_MS: u32 = 220;
/// 展開時高度比寬度晚開始；收合時寬度比高度晚開始（CLAUDE.md 第 7 節）。
const OPEN_HEIGHT_LAG: f32 = 0.05;
const CLOSE_WIDTH_LAG: f32 = 0.04;

const TIMER_EXPAND: usize = 1;
const TIMER_COLLAPSE: usize = 2;
const TIMER_REGION: usize = 3;
/// DPI 或螢幕改變時用 PostMessage 延後處理，避免在 SetWindowPos 期間重入。
const WM_APP_RELAYOUT: u32 = WM_APP + 1;
/// windows crate 把它放在 UI_Controls 模組；為了一個常數開啟整個 feature 不划算，直接定義。
const WM_MOUSELEAVE: u32 = 0x02A3;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Collapsed,
    Expanded,
}

struct App {
    hwnd: HWND,
    gfx: Gfx,
    layout: Layout,
    target: Target,
    spring_open: Spring,
    spring_close: Spring,
    /// 四條軌道依序為：左緣、右緣、下緣、圓角。
    tracks: [Track; 4],
    anim_start: Instant,
    tracking_mouse: bool,
    expand_pending: bool,
}

impl App {
    fn new(hwnd: HWND) -> Result<Self> {
        let spring_close = Spring::new(0.35, 1.0);
        Ok(App {
            hwnd,
            gfx: Gfx::new(hwnd)?,
            layout: Layout::compute(RECT::default(), 96),
            target: Target::Collapsed,
            spring_open: Spring::new(0.45, 0.75),
            spring_close,
            tracks: [Track::still(0.0, spring_close); 4],
            anim_start: Instant::now(),
            tracking_mouse: false,
            expand_pending: false,
        })
    }

    /// 依主螢幕的位置與 DPI 重新排版。只在啟動、DPI 改變、螢幕設定改變時執行。
    fn relayout(&mut self) -> Result<()> {
        unsafe {
            let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            GetMonitorInfoW(monitor, &mut info).ok()?;
            let (mut dpi_x, mut dpi_y) = (96, 96);
            GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y)?;

            self.layout = Layout::compute(info.rcMonitor, dpi_x);
            let l = &self.layout;
            SetWindowPos(self.hwnd, Some(HWND_TOPMOST), l.win_x, l.win_y, l.win_w, l.win_h, SWP_NOACTIVATE)?;
            self.gfx.rebuild(&self.layout)?;

            // 排版後直接停在目前的目標狀態，不播動畫。
            let shape = self.shape_of(self.target);
            let spring = self.spring_close;
            self.tracks = [shape.left, shape.right, shape.bottom, shape.radius].map(|v| Track::still(v, spring));
            self.apply_static(shape)?;
            self.set_hit_region(self.target);
            self.gfx.dcomp.Commit()
        }
    }

    fn shape_of(&self, target: Target) -> Shape {
        match target {
            Target::Collapsed => self.layout.collapsed,
            Target::Expanded => self.layout.expanded,
        }
    }

    fn apply_static(&self, s: Shape) -> Result<()> {
        let c = &self.gfx.clip;
        unsafe {
            c.SetTop2(0.0)?;
            c.SetLeft2(s.left)?;
            c.SetRight2(s.right)?;
            c.SetBottom2(s.bottom)?;
            c.SetTopLeftRadiusX2(s.radius)?;
            c.SetTopLeftRadiusY2(s.radius)?;
            c.SetTopRightRadiusX2(s.radius)?;
            c.SetTopRightRadiusY2(s.radius)?;
            c.SetBottomLeftRadiusX2(s.radius)?;
            c.SetBottomLeftRadiusY2(s.radius)?;
            c.SetBottomRightRadiusX2(s.radius)?;
            c.SetBottomRightRadiusY2(s.radius)?;
        }
        Ok(())
    }

    /// 播放動畫到目標狀態。中途被打斷時，從目前的位置接續，不會跳動。
    fn animate_to(&mut self, target: Target) -> Result<()> {
        let now = self.anim_start.elapsed().as_secs_f32();
        let current = self.tracks.map(|t| t.value_at(now));
        let dest = self.shape_of(target);
        let (spring, width_lag, height_lag) = match target {
            Target::Expanded => (self.spring_open, 0.0, OPEN_HEIGHT_LAG),
            Target::Collapsed => (self.spring_close, CLOSE_WIDTH_LAG, 0.0),
        };
        let to = [dest.left, dest.right, dest.bottom, dest.radius];
        let lag = [width_lag, width_lag, height_lag, height_lag];
        for i in 0..4 {
            self.tracks[i] = Track { from: current[i], to: to[i], delay: lag[i], spring };
        }

        let g = &self.gfx;
        self.tracks[0].write_to(&g.anim_left)?;
        self.tracks[1].write_to(&g.anim_right)?;
        self.tracks[2].write_to(&g.anim_bottom)?;
        self.tracks[3].write_to(&g.anim_radius)?;
        unsafe {
            let c = &g.clip;
            c.SetLeft(&g.anim_left)?;
            c.SetRight(&g.anim_right)?;
            c.SetBottom(&g.anim_bottom)?;
            let r = &g.anim_radius;
            c.SetTopLeftRadiusX(r)?;
            c.SetTopLeftRadiusY(r)?;
            c.SetTopRightRadiusX(r)?;
            c.SetTopRightRadiusY(r)?;
            c.SetBottomLeftRadiusX(r)?;
            c.SetBottomLeftRadiusY(r)?;
            c.SetBottomRightRadiusX(r)?;
            c.SetBottomRightRadiusY(r)?;
        }

        if target == Target::Expanded {
            // 展開：先放大可點擊範圍，動畫才不會被視窗區域切掉。
            self.kill_timer(TIMER_REGION);
            self.set_hit_region(Target::Expanded);
        }
        unsafe { g.dcomp.Commit()? };
        self.anim_start = Instant::now();
        self.target = target;

        if target == Target::Collapsed {
            // 收合：等動畫播完再縮小可點擊範圍。這是唯一的計時器，只在動畫期間存在。
            let end = self.tracks.iter().map(Track::end_time).fold(0.0, f32::max);
            unsafe { SetTimer(Some(self.hwnd), TIMER_REGION, (end * 1000.0).ceil() as u32, None) };
        }
        Ok(())
    }

    fn set_hit_region(&self, target: Target) {
        let rect = match target {
            Target::Collapsed => self.layout.collapsed_hit_rect(),
            Target::Expanded => self.layout.expanded_hit_rect(),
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
        if self.target == Target::Collapsed && !self.expand_pending {
            self.expand_pending = true;
            unsafe { SetTimer(Some(self.hwnd), TIMER_EXPAND, HOVER_DELAY_MS, None) };
        }
    }

    fn on_mouse_leave(&mut self) {
        self.tracking_mouse = false;
        if self.expand_pending {
            self.expand_pending = false;
            self.kill_timer(TIMER_EXPAND);
        }
        if self.target == Target::Expanded {
            unsafe { SetTimer(Some(self.hwnd), TIMER_COLLAPSE, LEAVE_DELAY_MS, None) };
        }
    }

    fn on_timer(&mut self, id: usize) -> Result<()> {
        self.kill_timer(id);
        match id {
            TIMER_EXPAND => {
                self.expand_pending = false;
                self.animate_to(Target::Expanded)
            }
            TIMER_COLLAPSE => self.animate_to(Target::Collapsed),
            TIMER_REGION => {
                self.set_hit_region(Target::Collapsed);
                Ok(())
            }
            _ => Ok(()),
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
            WM_TIMER => {
                let _ = (*app).on_timer(wp.0);
            }
            WM_APP_RELAYOUT => {
                let _ = (*app).relayout();
            }
            WM_DPICHANGED | WM_DISPLAYCHANGE => {
                let _ = PostMessageW(Some(hwnd), WM_APP_RELAYOUT, WPARAM(0), LPARAM(0));
            }
            // 點擊時不搶走其他視窗的焦點。
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            // 原型階段：右鍵結束程式。
            WM_RBUTTONUP => {
                let _ = DestroyWindow(hwnd);
            }
            WM_DESTROY => PostQuitMessage(0),
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        LRESULT(0)
    }
}

fn main() -> Result<()> {
    trace::init();
    unsafe {
        // 失敗代表 manifest 已經設定過 DPI 模式，可以忽略。
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        trace::mark("設定 DPI 模式");
        // Ovelo 沒有任何文字輸入。停用輸入法，避免系統在建立第一個視窗時初始化輸入法框架。
        let _ = ImmDisableIME(u32::MAX);
        trace::mark("停用輸入法");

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
        trace::mark("註冊視窗類別");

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

        let app = Box::into_raw(Box::new(App::new(hwnd)?));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, app as isize);
        (*app).relayout()?;
        trace::mark("排版、提交合成");
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        trace::mark("顯示視窗");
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
