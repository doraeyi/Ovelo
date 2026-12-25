//! 全螢幕偵測：註冊成 AppBar（但不保留任何螢幕空間），由系統在有程式進入／離開全螢幕時
//! 送 `ABN_FULLSCREENAPP` 通知過來。完全事件驅動，沒有任何輪詢。
//!
//! 系統的通知不分螢幕，所以收到後要再確認「前景視窗是不是蓋滿膠囊所在的那台螢幕」，
//! 避免副螢幕在看影片時，主螢幕的膠囊也被藏起來。

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Shell::{
    ABM_NEW, ABM_REMOVE, APPBARDATA, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
    SHAppBarMessage, SHQueryUserNotificationState,
};
use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetDesktopWindow, GetForegroundWindow, GetShellWindow, GetWindowRect};

pub use windows::Win32::UI::Shell::ABN_FULLSCREENAPP;

/// 收到「離開全螢幕」但視窗還蓋滿螢幕時，每次隔多久再看一次（毫秒）。間隔越來越長，看完就停，全螢幕期間不會一直喚醒。
pub const RECHECK_MS: [u32; 4] = [100, 300, 900, 2700];

fn appbar_data(hwnd: HWND, msg: u32) -> APPBARDATA {
    APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: hwnd, uCallbackMessage: msg, ..Default::default() }
}

/// 註冊接收全螢幕通知。只呼叫 ABM_NEW、不呼叫 ABM_SETPOS，所以不會佔用螢幕邊緣的空間。
pub fn register(hwnd: HWND, msg: u32) -> bool {
    let mut data = appbar_data(hwnd, msg);
    unsafe { SHAppBarMessage(ABM_NEW, &mut data) != 0 }
}

pub fn unregister(hwnd: HWND) {
    let mut data = appbar_data(hwnd, 0);
    unsafe {
        SHAppBarMessage(ABM_REMOVE, &mut data);
    }
}

/// 啟動時用：系統目前是否處於「有全螢幕程式」的狀態（遊戲、簡報、全螢幕影片）。
pub fn system_busy() -> bool {
    matches!(
        unsafe { SHQueryUserNotificationState() },
        Ok(QUNS_BUSY | QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE)
    )
}

/// 前景視窗是否蓋滿指定螢幕（桌面本身不算）。
pub fn foreground_covers(monitor: RECT) -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() || fg == GetDesktopWindow() || fg == GetShellWindow() || is_desktop_class(fg) {
            return false;
        }
        let mut r = RECT::default();
        if GetWindowRect(fg, &mut r).is_err() {
            return false;
        }
        covers(r, monitor)
    }
}

/// 點選桌面時，前景視窗是 WorkerW 或 Progman，它們也蓋滿螢幕，但不是全螢幕程式。
fn is_desktop_class(hwnd: HWND) -> bool {
    let mut buf = [0u16; 16];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    let name = &buf[..n.min(buf.len())];
    name == "WorkerW".encode_utf16().collect::<Vec<_>>().as_slice() || name == "Progman".encode_utf16().collect::<Vec<_>>().as_slice()
}

fn covers(window: RECT, monitor: RECT) -> bool {
    window.left <= monitor.left && window.top <= monitor.top && window.right >= monitor.right && window.bottom >= monitor.bottom
}

#[cfg(test)]
mod tests {
    use super::*;

    const MON: RECT = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };

    #[test]
    fn covering_rules() {
        assert!(covers(MON, MON));
        // 有些全螢幕視窗會超出螢幕幾個像素（隱藏邊框）
        assert!(covers(RECT { left: -8, top: -8, right: 2568, bottom: 1448 }, MON));
        // 最大化視窗不蓋工作列，不算全螢幕
        assert!(!covers(RECT { left: 0, top: 0, right: 2560, bottom: 1392 }, MON));
        // 在另一台螢幕上全螢幕
        assert!(!covers(RECT { left: 2560, top: 0, right: 5120, bottom: 1440 }, MON));
    }
}
