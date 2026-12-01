//! 開機自動啟動：目前使用者的登錄檔 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`，值名稱 `Ovelo`。
//!
//! 以前的安裝方式是在「啟動」資料夾放 `Ovelo.lnk`，所以判斷是否開啟時兩種都看；
//! 開啟時若捷徑已經存在就不再寫登錄檔（避免啟動兩次），關閉時兩種都移除。

use std::path::PathBuf;

use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW,
};
use windows::core::w;

const RUN: windows::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const NAME: windows::core::PCWSTR = w!("Ovelo");

fn startup_link() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs\Startup\Ovelo.lnk"))
}

fn open(access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> Option<HKEY> {
    let mut key = HKEY::default();
    unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN, None, access, &mut key).ok().ok()? };
    Some(key)
}

/// 現在有沒有設定開機自動啟動。
pub fn enabled() -> bool {
    if startup_link().is_some_and(|p| p.exists()) {
        return true;
    }
    let Some(key) = open(KEY_QUERY_VALUE) else { return false };
    let found = unsafe { RegQueryValueExW(key, NAME, None, None, None, None) }.is_ok();
    unsafe {
        let _ = RegCloseKey(key);
    }
    found
}

/// 開啟或關閉。執行檔路徑用和設定程式同一個資料夾裡的 ovelo.exe。
pub fn set(on: bool) -> Result<(), String> {
    if on {
        if enabled() {
            return Ok(());
        }
        let exe = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("ovelo.exe")))
            .filter(|p| p.exists())
            .ok_or("找不到 ovelo.exe（要和 ovelo-settings.exe 放在同一個資料夾）")?;
        let value: Vec<u16> = format!("\"{}\"", exe.display()).encode_utf16().chain(Some(0)).collect();
        let bytes = unsafe { std::slice::from_raw_parts(value.as_ptr().cast::<u8>(), value.len() * 2) };
        let key = open(KEY_SET_VALUE).ok_or("打不開登錄檔的 Run 機碼")?;
        let r = unsafe { RegSetValueExW(key, NAME, None, REG_SZ, Some(bytes)) };
        unsafe {
            let _ = RegCloseKey(key);
        }
        r.ok().map_err(|e| format!("寫入登錄檔失敗：{e}"))
    } else {
        if let Some(link) = startup_link().filter(|p| p.exists()) {
            std::fs::remove_file(&link).map_err(|e| format!("刪不掉啟動資料夾的捷徑：{e}"))?;
        }
        if let Some(key) = open(KEY_SET_VALUE) {
            let r = unsafe { RegDeleteValueW(key, NAME) };
            unsafe {
                let _ = RegCloseKey(key);
            }
            if r.is_err() && r != ERROR_FILE_NOT_FOUND {
                return Err(format!("刪除登錄檔的值失敗：{}", r.0));
            }
        }
        Ok(())
    }
}
