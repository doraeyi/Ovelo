//! LINE 新訊息偵測。
//!
//! LINE 電腦版不走 Windows 通知，而是自己在右下角開一個 Qt 彈出視窗，所以 `UserNotificationListener` 讀不到。
//! 這裡用 `SetWinEventHook(EVENT_OBJECT_SHOW)` 等視窗出現：背景執行緒停在 `GetMessageW`，沒有視窗出現就不醒。
//! 彈出視窗的文字沒有公開給 UI Automation（見 docs/decisions.md），所以只知道「有新訊息」，不知道內容。
//!
//! 比對條件（便宜的先比，最後才開行程查路徑）：
//! 1. 頂層視窗（`OBJID_WINDOW`）
//! 2. 標題是「LINE」
//! 3. class 以 `Qt` 開頭、以 `ToolTipSaveBits` 結尾（中間是 Qt 版本號，LINE 升級 Qt 時會變）
//! 4. 行程執行檔是 `LINE.exe`

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use ovelo_api::Waker;
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_SHOW, GetClassNameW, GetMessageW, GetWindowTextW, GetWindowThreadProcessId, MSG,
};
use windows::core::PWSTR;

// WinUser.h；windows crate 要開額外 feature 才有
const OBJID_WINDOW: i32 = 0;
const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
const WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;

/// 偵測到幾次 LINE 彈出視窗（只增不減）。主執行緒記住上次看到的值，比對就知道有沒有新的。
static COUNT: AtomicU32 = AtomicU32::new(0);
static WAKER: OnceLock<Waker> = OnceLock::new();
/// 最後一次看到的 LINE.exe 完整路徑，點通知時用它把 LINE 叫到前景。
static EXE: Mutex<String> = Mutex::new(String::new());

pub fn count() -> u32 {
    COUNT.load(Ordering::Acquire)
}

pub fn exe_path() -> String {
    EXE.lock().map(|s| s.clone()).unwrap_or_default()
}

/// 啟動監看執行緒。整個行程只會啟動一次。
pub fn start(waker: Waker) {
    if WAKER.set(waker).is_err() {
        return;
    }
    let _ = std::thread::Builder::new().name("ovelo-line".into()).stack_size(64 * 1024).spawn(|| unsafe {
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let hook = SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(on_show), 0, 0, flags);
        if hook.is_invalid() {
            return;
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {}
    });
}

unsafe extern "system" fn on_show(_: HWINEVENTHOOK, _: u32, hwnd: HWND, id_object: i32, _: i32, _: u32, _: u32) {
    if id_object != OBJID_WINDOW || hwnd.is_invalid() {
        return;
    }
    let mut buf = [0u16; 64];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) } as usize;
    if !is_line_title(&buf[..n]) {
        return;
    }
    let n = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    if !is_popup_class(&String::from_utf16_lossy(&buf[..n])) {
        return;
    }
    let Some(path) = process_path(hwnd) else { return };
    if !is_line_exe(&path) {
        return;
    }
    if let Ok(mut exe) = EXE.lock() {
        *exe = path;
    }
    COUNT.fetch_add(1, Ordering::AcqRel);
    if let Some(w) = WAKER.get() {
        w.wake();
    }
}

fn process_path(hwnd: HWND) -> Option<String> {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 {
        return None;
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

fn is_line_title(title: &[u16]) -> bool {
    title == [b'L' as u16, b'I' as u16, b'N' as u16, b'E' as u16]
}

pub fn is_popup_class(class: &str) -> bool {
    class.starts_with("Qt") && class.ends_with("ToolTipSaveBits")
}

pub fn is_line_exe(path: &str) -> bool {
    path.rsplit(['\\', '/']).next().is_some_and(|f| f.eq_ignore_ascii_case("LINE.exe"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_line_popup_only() {
        assert!(is_popup_class("Qt663QWindowToolTipSaveBits"));
        assert!(is_popup_class("Qt681QWindowToolTipSaveBits"), "Qt 版本號變了也要認得");
        assert!(!is_popup_class("Qt663QWindowIcon"));
        assert!(is_line_exe(r"C:\Users\a\AppData\Local\LINE\bin\current\LINE.exe"));
        assert!(!is_line_exe(r"C:\x\LineCall.exe"));
        let title: Vec<u16> = "LINE".encode_utf16().collect();
        assert!(is_line_title(&title));
        let other: Vec<u16> = "LINE Call".encode_utf16().collect();
        assert!(!is_line_title(&other));
    }
}
