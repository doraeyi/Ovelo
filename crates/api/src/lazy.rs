//! 偷懶模式（子母畫面）的共用工具：找出「正在播放媒體的視窗」，以及用來記住影片範圍的來源名稱。
//!
//! 模組用 [`find_video_window`] 判斷按鈕要不要顯示，再用 [`crate::Context::start_lazy`] 請核心開子母畫面。
//! 這些函式會列舉視窗、配置字串，只能在事件裡呼叫（例如媒體資訊改變時），不要放在 `draw`。

use std::ffi::c_void;

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
};
use windows::core::{BOOL, PWSTR};

/// 已知用 DRM 保護影片的來源：DWM 縮圖只會是黑畫面，所以不提供偷懶模式。
/// DRM 無法事先偵測，只能用名稱判斷，不保證完整。
const DRM_SOURCES: &[&str] = &["Netflix", "Disney+", "Prime Video", "Apple TV", "HBO Max", "Hulu"];

/// 視窗標題就是「目前分頁標題 - 網站 - 瀏覽器」的瀏覽器。
const BROWSERS: &[&str] = &["chrome.exe", "msedge.exe", "firefox.exe", "brave.exe", "opera.exe", "vivaldi.exe"];

/// 找出正在播放 `media_title` 的視窗：可見、沒有縮到最小、沒有被隱藏（例如在其他虛擬桌面），
/// 而且標題包含曲名。瀏覽器的視窗標題是目前分頁的標題，所以這也代表影片就在畫面上的那個分頁；
/// 影片在背景分頁時找不到（瀏覽器不會畫背景分頁，本來就不能用）。
/// 已知有 DRM 的來源回傳 None。
pub fn find_video_window(media_title: &str) -> Option<HWND> {
    let media_title = media_title.trim();
    if media_title.is_empty() {
        return None;
    }
    let mut ctx = Search { title: media_title, found: None, buf: [0; 512] };
    unsafe {
        // 回呼找到就回傳 FALSE 中止列舉，此時 EnumWindows 會回報「失敗」，忽略即可
        let _ = EnumWindows(Some(search_cb), LPARAM(&mut ctx as *mut Search as isize));
    }
    ctx.found
}

struct Search<'a> {
    title: &'a str,
    found: Option<HWND>,
    buf: [u16; 512],
}

unsafe extern "system" fn search_cb(hwnd: HWND, lp: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lp.0 as *mut Search) };
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() || cloaked(hwnd) {
            return BOOL(1);
        }
        let n = GetWindowTextW(hwnd, &mut ctx.buf).max(0) as usize;
        if n == 0 {
            return BOOL(1);
        }
        let title = String::from_utf16_lossy(&ctx.buf[..n]);
        if title.contains(ctx.title) {
            if !DRM_SOURCES.iter().any(|d| title.contains(d)) {
                ctx.found = Some(hwnd);
            }
            return BOOL(0);
        }
    }
    BOOL(1)
}

fn cloaked(hwnd: HWND) -> bool {
    let mut v: u32 = 0;
    unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut v as *mut u32 as *mut c_void, 4).is_ok() && v != 0 }
}

fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// 視窗所屬程式的執行檔名稱（小寫，例如 `chrome.exe`）。取不到時回傳空字串。
pub fn exe_name(hwnd: HWND) -> String {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit('\\').next().unwrap_or_default().to_lowercase()
    }
}

/// 記住影片範圍用的來源名稱：一般程式是執行檔名稱；瀏覽器再加上網站名稱，
/// 例如「… - YouTube - Google Chrome」→ `chrome.exe|YouTube`。
pub fn source_key(hwnd: HWND) -> String {
    let exe = exe_name(hwnd);
    if !BROWSERS.contains(&exe.as_str()) {
        return exe;
    }
    match site_from_title(&window_title(hwnd), exe == "msedge.exe") {
        Some(site) => format!("{exe}|{site}"),
        None => exe,
    }
}

/// 從瀏覽器視窗標題取出網站名稱：「分頁標題 - 網站 - 瀏覽器」的倒數第二段。
/// Edge 還會多一段設定檔名稱（「… - 個人 - Microsoft Edge」），以及「和另外 N 個頁面」之類的字尾。
fn site_from_title(title: &str, edge: bool) -> Option<String> {
    let mut parts: Vec<&str> = title.split(" - ").map(str::trim).collect();
    parts.pop()?; // 瀏覽器名稱
    if edge && parts.len() >= 3 {
        parts.pop(); // 設定檔名稱
    }
    if parts.len() < 2 {
        return None;
    }
    let mut site = parts.pop()?;
    for cut in [" 和另外", " and "] {
        if let Some(i) = site.find(cut) {
            site = site[..i].trim();
        }
    }
    (!site.is_empty()).then(|| site.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_names() {
        assert_eq!(site_from_title("貓咪影片 - YouTube - Google Chrome", false).as_deref(), Some("YouTube"));
        assert_eq!(site_from_title("a - b - YouTube - Google Chrome", false).as_deref(), Some("YouTube"));
        assert_eq!(site_from_title("New Tab - Google Chrome", false), None);
        assert_eq!(
            site_from_title("貓咪影片 - YouTube 和另外 3 個頁面 - 個人 - Microsoft\u{200b} Edge", true).as_deref(),
            Some("YouTube")
        );
        assert_eq!(site_from_title("Cat - Twitch and 2 more pages - Work - Microsoft Edge", true).as_deref(), Some("Twitch"));
    }
}
