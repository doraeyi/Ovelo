//! 系統匣圖示：在還沒有設定頁之前，給使用者一個找得到的入口（開啟設定檔、重新載入、結束）。
//!
//! 只用 `Shell_NotifyIconW`，事件由檔案總管送到主視窗（`WM_APP_TRAY`），平常不喚醒、不佔 CPU。
//! 檔案總管重新啟動時圖示會消失，主視窗收到 `TaskbarCreated` 時呼叫 [`add`] 重新加入。

use windows::Win32::Foundation::HWND;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_SETVERSION, NOTIFYICON_VERSION_4, NOTIFYICONDATAW,
    ShellExecuteW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, HICON, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR,
    LoadIconW, LoadImageW, MF_SEPARATOR, MF_STRING,
    SW_SHOWNORMAL, SetForegroundWindow, TPM_BOTTOMALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
};
use windows::core::{HSTRING, PCWSTR, w};

/// 選單項目。
pub enum Command {
    Settings,
    OpenConfig,
    Reload,
    Quit,
}

const ID_OPEN: usize = 1;
const ID_RELOAD: usize = 2;
const ID_QUIT: usize = 3;
const ID_SETTINGS: usize = 4;

fn data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() }
}

/// 加入圖示。`msg`：滑鼠事件送到主視窗時用的訊息編號。失敗（例如檔案總管還沒啟動）不影響執行。
pub fn add(hwnd: HWND, msg: u32) {
    let mut d = data(hwnd);
    // 版本 4 的圖示預設不顯示提示文字，要加 NIF_SHOWTIP
    d.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
    d.uCallbackMessage = msg;
    d.hIcon = icon(16);
    let tip: Vec<u16> = "Ovelo".encode_utf16().collect();
    d.szTip[..tip.len()].copy_from_slice(&tip);
    unsafe {
        if Shell_NotifyIconW(NIM_ADD, &d).as_bool() {
            // 版本 4：右鍵送 WM_CONTEXTMENU、左鍵送 NIN_SELECT，放在 lParam 的低 16 位元
            d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &d);
        }
    }
}

/// 執行檔裡的 Ovelo 圖示（資源編號 1，見 app/build.rs），`size` 是 DIP 大小，依系統 DPI 挑最接近的那張。
/// 沒有資源（找不到 rc.exe 編出來的版本）時用系統的應用程式圖示。
pub fn icon(size: i32) -> HICON {
    unsafe {
        let px = size * GetDpiForSystem() as i32 / 96;
        let module = GetModuleHandleW(None).unwrap_or_default();
        LoadImageW(Some(module.into()), PCWSTR(1 as _), IMAGE_ICON, px, px, LR_DEFAULTCOLOR)
            .map(|h| HICON(h.0))
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
            .unwrap_or_default()
    }
}

pub fn remove(hwnd: HWND) {
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &data(hwnd));
    }
}

/// 圖示被點了：`event` 是 lParam 的低 16 位元，`at` 是 wParam（版本 4 的圖示把選單位置放在這裡，螢幕座標）。
/// 左鍵或右鍵都顯示選單，回傳使用者選的項目。用鍵盤打開時滑鼠不在圖示上，所以不能用滑鼠的位置。
pub fn on_event(hwnd: HWND, event: u32, at: usize) -> Option<Command> {
    // WM_CONTEXTMENU、NIN_SELECT（WM_USER）、NIN_KEYSELECT（WM_USER + 1）
    const WM_CONTEXTMENU: u32 = 0x007B;
    const NIN_SELECT: u32 = 0x0400;
    const NIN_KEYSELECT: u32 = 0x0401;
    if !matches!(event, WM_CONTEXTMENU | NIN_SELECT | NIN_KEYSELECT) {
        return None;
    }
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        let _ = AppendMenuW(menu, MF_STRING, ID_SETTINGS, w!("設定…"));
        let _ = AppendMenuW(menu, MF_STRING, ID_OPEN, w!("開啟設定檔"));
        let _ = AppendMenuW(menu, MF_STRING, ID_RELOAD, w!("重新載入設定"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, ID_QUIT, w!("結束 Ovelo"));
        let (x, y) = (i32::from(at as u16 as i16), i32::from((at >> 16) as u16 as i16));
        // 規定要先把擁有者設為前景視窗，否則點選單外面時選單不會關掉
        let _ = SetForegroundWindow(hwnd);
        let id = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
            x,
            y,
            None,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        match id.0 as usize {
            ID_SETTINGS => Some(Command::Settings),
            ID_OPEN => Some(Command::OpenConfig),
            ID_RELOAD => Some(Command::Reload),
            ID_QUIT => Some(Command::Quit),
            _ => None,
        }
    }
}

/// 開設定視窗：和 ovelo.exe 放在同一個資料夾的 ovelo-settings.exe（獨立程式，關掉就結束）。
/// 找不到時退而用記事本開設定檔。
pub fn open_settings() {
    let exe = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("ovelo-settings.exe")));
    match exe {
        Some(exe) if exe.exists() => {
            let exe = HSTRING::from(exe.as_os_str());
            unsafe {
                ShellExecuteW(None, w!("open"), &exe, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
            }
        }
        _ => open_config(),
    }
}

/// 用記事本開設定檔（.toml 不一定有預設的開啟程式）。
pub fn open_config() {
    let path = HSTRING::from(crate::config::path().as_os_str());
    unsafe {
        ShellExecuteW(None, w!("open"), w!("notepad.exe"), &path, PCWSTR::null(), SW_SHOWNORMAL);
    }
}
