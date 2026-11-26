//! 右下角卡片視窗（`Placement::BottomRight`）。
//!
//! 只在顯示卡片時建立、收回後銷毀（建立耗時與「預先建立、隱藏著」的記憶體比較見 docs/decisions.md）。
//! 樣式與膠囊視窗相同（TOPMOST、TOOLWINDOW、NOACTIVATE、NOREDIRECTIONBITMAP），內容由 DirectComposition 畫。
//! 點一下卡片就收回。
//!
//! 位置：主工作列所在的螢幕（通知區域在那裡，跟系統通知同一個角落）的工作區域右下角。
//! 工作區域本來就扣掉了工作列，所以工作列在左、上、右時右下角仍然正確；
//! 工作列自動隱藏時工作區域不扣，另外讓出隱藏工作列露出的那一條。

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::{
    ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETSTATE, ABM_GETTASKBARPOS, ABS_AUTOHIDE, APPBARDATA,
    SHAppBarMessage,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, IDC_HAND, LoadCursorW,
    MA_NOACTIVATE, PostMessageW, RegisterClassExW, SW_SHOWNOACTIVATE, SetWindowLongPtrW, ShowWindow, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};
use windows::core::{Result, w};

/// 卡片與工作區域邊緣的距離（DIP）。
const MARGIN: f32 = 12.0;
/// 自動隱藏的工作列收起時仍露出的寬度（像素）；卡片要避開它，滑鼠移過去時工作列才不會蓋住卡片的邊。
const AUTOHIDE_STRIP: i32 = 4;

/// 卡片視窗在螢幕上的位置（像素）與 DPI。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub dpi: u32,
}

/// 工作列在哪一邊（自動隱藏時才需要）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Edge {
    Left,
    Top,
    Right,
    Bottom,
}

/// 純計算：在工作區域右下角放一張 `w_dip × h_dip` 的卡片。`autohide` 為自動隱藏工作列所在的邊。
pub fn compute(work: RECT, dpi: u32, w_dip: f32, h_dip: f32, autohide: Option<Edge>) -> Spot {
    let s = dpi as f32 / 96.0;
    let (w, h) = ((w_dip * s).ceil() as i32, (h_dip * s).ceil() as i32);
    let m = (MARGIN * s).round() as i32;
    let (mut right, mut bottom) = (work.right, work.bottom);
    match autohide {
        Some(Edge::Bottom) => bottom -= AUTOHIDE_STRIP,
        Some(Edge::Right) => right -= AUTOHIDE_STRIP,
        _ => {}
    }
    Spot { x: right - m - w, y: bottom - m - h, w, h, dpi }
}

/// 主工作列所在的螢幕；查不到工作列時用主螢幕。回傳螢幕、工作列的自動隱藏邊。
fn taskbar_monitor() -> (HMONITOR, Option<Edge>) {
    unsafe {
        let mut data = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, ..Default::default() };
        let found = SHAppBarMessage(ABM_GETTASKBARPOS, &mut data) != 0;
        let monitor = MonitorFromRect(&data.rc, MONITOR_DEFAULTTOPRIMARY);
        if !found {
            return (monitor, None);
        }
        let mut state = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, ..Default::default() };
        let autohide = SHAppBarMessage(ABM_GETSTATE, &mut state) as u32 & ABS_AUTOHIDE != 0;
        let edge = match data.uEdge {
            e if e == ABE_LEFT => Edge::Left,
            e if e == ABE_TOP => Edge::Top,
            e if e == ABE_RIGHT => Edge::Right,
            e if e == ABE_BOTTOM => Edge::Bottom,
            _ => Edge::Bottom,
        };
        (monitor, autohide.then_some(edge))
    }
}

/// 現在要把 `w_dip × h_dip` 的卡片放在哪裡。
pub fn locate(w_dip: f32, h_dip: f32) -> Spot {
    let (monitor, autohide) = taskbar_monitor();
    unsafe {
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        compute(info.rcWork, dx, w_dip, h_dip, autohide)
    }
}

const CLASS: windows::core::PCWSTR = w!("OveloCorner");

/// 註冊視窗類別（啟動時一次）。`owner` 是膠囊視窗：卡片被點擊時通知它。
pub fn register() -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_HAND)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&class);
        Ok(())
    }
}

/// 建立並顯示卡片視窗（還沒有內容，DComp 提交後才看得到）。點擊時對 `owner` 送 `click_msg`。
pub fn create(spot: Spot, owner: HWND, click_msg: u32) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
            CLASS,
            w!("Ovelo"),
            WS_POPUP,
            spot.x,
            spot.y,
            spot.w,
            spot.h,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        // 低 32 位元：膠囊視窗；訊息編號另外存（PostMessage 時再組回去）
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, owner.0 as isize);
        CLICK_MSG.store(click_msg, std::sync::atomic::Ordering::Relaxed);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        Ok(hwnd)
    }
}

pub fn destroy(hwnd: HWND) {
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

static CLICK_MSG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_LBUTTONUP => {
                let owner = HWND(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as _);
                let m = CLICK_MSG.load(std::sync::atomic::Ordering::Relaxed);
                if !owner.is_invalid() && m != 0 {
                    let _ = PostMessageW(Some(owner), m, WPARAM(0), LPARAM(0));
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: RECT = RECT { left: 0, top: 0, right: 2560, bottom: 1392 };

    #[test]
    fn bottom_right_of_work_area() {
        let s = compute(WORK, 96, 340.0, 176.0, None);
        assert_eq!((s.x + s.w, s.y + s.h), (2560 - 12, 1392 - 12));
        assert_eq!((s.w, s.h), (340, 176));
    }

    #[test]
    fn scales_with_dpi() {
        let s = compute(WORK, 144, 340.0, 176.0, None);
        assert_eq!((s.w, s.h), (510, 264));
        assert_eq!(s.x + s.w, 2560 - 18);
    }

    #[test]
    fn avoids_autohide_strip() {
        let full = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let s = compute(full, 96, 340.0, 176.0, Some(Edge::Bottom));
        assert_eq!(s.y + s.h, 1440 - AUTOHIDE_STRIP - 12);
        let s = compute(full, 96, 340.0, 176.0, Some(Edge::Right));
        assert_eq!(s.x + s.w, 2560 - AUTOHIDE_STRIP - 12);
        // 工作列在左或上時，右下角不受影響
        let s = compute(full, 96, 340.0, 176.0, Some(Edge::Left));
        assert_eq!((s.x + s.w, s.y + s.h), (2560 - 12, 1440 - 12));
    }
}
