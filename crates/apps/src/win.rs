//! 主執行緒上的視窗操作：列舉「工作列會顯示的視窗」、讀標題、切換。
//!
//! 這些呼叫都不會等待其他程式（`GetWindowText` 對別的行程的視窗直接讀系統保存的標題，不送訊息；
//! 還原與切換用非同步版本），所以放在主執行緒上不會因為某個程式沒回應而卡住 Ovelo。
//! 會等待其他程式的 `WM_GETICON` 放在背景執行緒（見 worker.rs）。

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GetForegroundWindow, GetLastActivePopup, GetShellWindow, GetWindow, GetWindowLongPtrW,
    GetWindowTextW, IsIconic, IsWindowVisible, SW_MINIMIZE, SW_RESTORE, SetForegroundWindow, ShowWindowAsync,
    WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
use windows::core::BOOL;

/// 工作列的規則：看得見、沒被隱藏（cloaked：其他虛擬桌面、暫停中的商店 App），
/// 沒有 owner 且不是工具視窗；或明確標了 `WS_EX_APPWINDOW`。
fn is_app_window(hwnd: HWND, shell: HWND) -> bool {
    unsafe {
        if hwnd == shell || !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if ex & WS_EX_APPWINDOW.0 == 0 {
            if ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 {
                return false;
            }
            if GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
                return false;
            }
        }
        let mut cloaked = 0u32;
        let ok = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        );
        !(ok.is_ok() && cloaked != 0)
    }
}

unsafe extern "system" fn collect(hwnd: HWND, lp: LPARAM) -> BOOL {
    let (out, shell) = unsafe { &mut *(lp.0 as *mut (&mut Vec<isize>, HWND)) };
    if is_app_window(hwnd, *shell) {
        out.push(hwnd.0 as isize);
    }
    true.into()
}

/// 列舉目前的程式視窗到 `out`（重用緩衝區）。
pub fn enumerate(out: &mut Vec<isize>) {
    out.clear();
    let shell = unsafe { GetShellWindow() };
    let mut state = (out, shell);
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM((&raw mut state) as isize));
    }
}

/// 最前面的程式視窗。最前面的是對話框（例如「另存新檔」）時，回傳開啟它的主視窗，和工作列一樣。
pub fn foreground() -> isize {
    unsafe { main_window(GetForegroundWindow()).0 as isize }
}

/// 對話框所屬的主視窗；本來就是主視窗時回傳自己。
/// 不用 `GetAncestor(GA_ROOTOWNER)`：對話框沒有 `WS_POPUP` 樣式時（例如 WinForms），它找不到擁有者。
fn main_window(mut h: HWND) -> HWND {
    unsafe {
        while let Ok(owner) = GetWindow(h, GW_OWNER) {
            // 有些程式的擁有者是看不見的視窗，不會出現在清單裡
            if owner.is_invalid() || !IsWindowVisible(owner).as_bool() {
                break;
            }
            h = owner;
        }
    }
    h
}

/// 讀標題到 `buf`。標題超過 255 字只取前面，畫面上本來就放不下。
pub fn title(hwnd: isize, buf: &mut String) {
    let mut w = [0u16; 256];
    let n = unsafe { GetWindowTextW(HWND(hwnd as _), &mut w) }.max(0) as usize;
    buf.clear();
    buf.extend(char::decode_utf16(w[..n].iter().copied()).map(|c| c.unwrap_or('\u{FFFD}')));
}

/// 像工作列一樣：點一般視窗就切過去（最小化的先還原）；點已經在最前面的視窗就把它最小化。
/// 視窗開著對話框時切到對話框：主視窗這時不能操作，切過去會打不了字。
pub fn activate(hwnd: isize) {
    let h = HWND(hwnd as _);
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_RESTORE);
        } else if main_window(GetForegroundWindow()) == h {
            let _ = ShowWindowAsync(h, SW_MINIMIZE);
            return;
        }
        // 剛才那一下點擊是送給 Ovelo 的輸入，系統因此允許我們把別的視窗帶到前景
        let _ = SetForegroundWindow(GetLastActivePopup(h));
    }
}
