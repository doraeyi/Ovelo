//! 開機自動啟動：目前使用者的登錄檔 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`，值名稱 `Ovelo`。
//!
//! - 以前的安裝方式是在「啟動」資料夾放 `Ovelo.lnk`，所以判斷是否開啟時兩種都看；
//!   開啟時若捷徑已經存在就不再寫登錄檔（避免啟動兩次），關閉時兩種都移除。
//! - 開關要照實顯示「下次開機會不會啟動這一份 Ovelo」：登錄檔指到別的位置（搬過資料夾、解壓縮了新版）、
//!   或在工作管理員的「啟動應用程式」停用過，都算關著。再打開一次就會改成現在的位置，並取消停用。

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SAM_FLAGS, REG_SZ, RegCloseKey, RegDeleteValueW,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::{PCWSTR, w};

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const NAME: PCWSTR = w!("Ovelo");
/// 工作管理員「啟動應用程式」的開關：第一個位元組是奇數表示停用，沒有值就是沒停用過。
/// 微軟沒有正式的文件，這是實際的格式。
const APPROVED_RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
const APPROVED_LINK: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\StartupFolder");
const LINK_NAME: PCWSTR = w!("Ovelo.lnk");

fn startup_link() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs\Startup\Ovelo.lnk")).filter(|p| p.exists())
}

/// 和設定程式同一個資料夾裡的 ovelo.exe。
fn ovelo_exe() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.with_file_name("ovelo.exe")).filter(|p| p.exists())
}

struct Key(HKEY);

impl Key {
    fn open(root: HKEY, path: PCWSTR, access: REG_SAM_FLAGS) -> Option<Key> {
        let mut key = HKEY::default();
        unsafe { RegOpenKeyExW(root, path, None, access, &mut key).ok().ok()? };
        Some(Key(key))
    }

    fn read(&self, name: PCWSTR) -> Option<Vec<u8>> {
        let mut len = 0u32;
        unsafe { RegQueryValueExW(self.0, name, None, None, None, Some(&mut len)).ok().ok()? };
        let mut data = vec![0u8; len as usize];
        unsafe { RegQueryValueExW(self.0, name, None, None, Some(data.as_mut_ptr()), Some(&mut len)).ok().ok()? };
        data.truncate(len as usize);
        Some(data)
    }

    /// 刪除一個值；本來就沒有也算成功。
    fn delete(&self, name: PCWSTR) -> Result<(), WIN32_ERROR> {
        match unsafe { RegDeleteValueW(self.0, name) } {
            r if r.is_ok() || r == ERROR_FILE_NOT_FOUND => Ok(()),
            r => Err(r),
        }
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

/// 有沒有在工作管理員停用。
fn disabled(root: HKEY, approved: PCWSTR, name: PCWSTR) -> bool {
    Key::open(root, approved, KEY_QUERY_VALUE)
        .and_then(|k| k.read(name))
        .is_some_and(|d| d.first().is_some_and(|b| b & 1 == 1))
}

/// 取消工作管理員裡的停用。
fn allow(root: HKEY, approved: PCWSTR, name: PCWSTR) -> Result<(), String> {
    if !disabled(root, approved, name) {
        return Ok(());
    }
    Key::open(root, approved, KEY_SET_VALUE)
        .ok_or(WIN32_ERROR::default())
        .and_then(|k| k.delete(name))
        .map_err(|_| "Ovelo 在工作管理員的「啟動應用程式」被停用，請到那裡開啟".into())
}

/// Run 的值（UTF-16）執行的是不是 `exe`。
fn runs(value: &[u8], exe: &Path) -> bool {
    let text: Vec<u16> = value.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).take_while(|&c| c != 0).collect();
    let text = String::from_utf16_lossy(&text);
    let text = text.trim();
    // 有引號的取引號裡面，後面可能有參數
    let path = text.strip_prefix('"').map_or(text, |t| t.split('"').next().unwrap_or(t));
    path.to_lowercase() == exe.to_string_lossy().to_lowercase()
}

fn is_on(root: HKEY, has_link: bool, exe: Option<&Path>) -> bool {
    if has_link && !disabled(root, APPROVED_LINK, LINK_NAME) {
        return true;
    }
    let value = Key::open(root, RUN, KEY_QUERY_VALUE).and_then(|k| k.read(NAME));
    value.is_some_and(|v| exe.is_some_and(|e| runs(&v, e))) && !disabled(root, APPROVED_RUN, NAME)
}

fn turn_on(root: HKEY, has_link: bool, exe: &Path) -> Result<(), String> {
    if has_link {
        return allow(root, APPROVED_LINK, LINK_NAME);
    }
    let quote = u16::from(b'"');
    let value: Vec<u8> = std::iter::once(quote)
        .chain(exe.as_os_str().encode_wide())
        .chain([quote, 0])
        .flat_map(u16::to_le_bytes)
        .collect();
    let key = Key::open(root, RUN, KEY_SET_VALUE).ok_or("打不開登錄檔的 Run 機碼")?;
    unsafe { RegSetValueExW(key.0, NAME, None, REG_SZ, Some(&value)) }.ok().map_err(|e| format!("寫入登錄檔失敗：{e}"))?;
    allow(root, APPROVED_RUN, NAME)
}

fn turn_off(root: HKEY) -> Result<(), String> {
    match Key::open(root, RUN, KEY_SET_VALUE) {
        Some(key) => key.delete(NAME).map_err(|e| format!("刪除登錄檔的值失敗：{}", e.0)),
        None => Ok(()),
    }
}

/// 下次開機會不會自動啟動這一份 Ovelo。
pub fn enabled() -> bool {
    is_on(HKEY_CURRENT_USER, startup_link().is_some(), ovelo_exe().as_deref())
}

/// 開啟或關閉。執行檔路徑用和設定程式同一個資料夾裡的 ovelo.exe。
pub fn set(on: bool) -> Result<(), String> {
    if on {
        let exe = ovelo_exe().ok_or("找不到 ovelo.exe（要和 ovelo-settings.exe 放在同一個資料夾）")?;
        turn_on(HKEY_CURRENT_USER, startup_link().is_some(), &exe)
    } else {
        if let Some(link) = startup_link() {
            std::fs::remove_file(&link).map_err(|e| format!("刪不掉啟動資料夾的捷徑：{e}"))?;
        }
        turn_off(HKEY_CURRENT_USER)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Registry::{KEY_ALL_ACCESS, REG_BINARY, RegCreateKeyW, RegLoadAppKeyW};
    use windows::core::HSTRING;

    fn write(root: HKEY, path: PCWSTR, name: PCWSTR, data: &[u8]) {
        let mut key = HKEY::default();
        unsafe {
            RegCreateKeyW(root, path, &mut key).ok().unwrap();
            RegSetValueExW(key, name, None, REG_BINARY, Some(data)).ok().unwrap();
            RegCloseKey(key).ok().unwrap();
        }
    }

    /// 用暫存檔裡的私有登錄檔測，不碰使用者的登錄檔。
    #[test]
    fn toggle_shows_whether_this_copy_really_starts() {
        let dir = std::env::temp_dir().join(format!("ovelo-autostart-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut root = HKEY::default();
        let hive = HSTRING::from(dir.join("test.hiv").as_os_str());
        unsafe { RegLoadAppKeyW(&hive, &mut root, KEY_ALL_ACCESS.0, 0, None).ok().unwrap() };
        let (old, new) = (Path::new(r"D:\Ovelo-v0.1.4\ovelo.exe"), Path::new(r"D:\新的 資料夾\ovelo.exe"));
        const OFF: [u8; 12] = [3, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8];
        const ON: [u8; 12] = [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

        // 全新的電腦：關著，關掉也不會出錯
        assert!(!is_on(root, false, Some(old)));
        turn_off(root).unwrap();
        write(root, RUN, w!("Other"), b"x");
        turn_on(root, false, old).unwrap();
        assert!(is_on(root, false, Some(old)));

        // 換了資料夾：不會啟動這一份，所以算關著；再打開就指到新的位置
        assert!(!is_on(root, false, Some(new)));
        turn_on(root, false, new).unwrap();
        assert!(is_on(root, false, Some(new)) && !is_on(root, false, Some(old)));

        // 在工作管理員停用、重新啟用
        write(root, APPROVED_RUN, NAME, &OFF);
        assert!(!is_on(root, false, Some(new)));
        write(root, APPROVED_RUN, NAME, &ON);
        assert!(is_on(root, false, Some(new)));
        // 停用後在 Ovelo 打開
        write(root, APPROVED_RUN, NAME, &OFF);
        turn_on(root, false, new).unwrap();
        assert!(is_on(root, false, Some(new)));

        turn_off(root).unwrap();
        assert!(!is_on(root, false, Some(new)));
        assert!(Key::open(root, RUN, KEY_QUERY_VALUE).unwrap().read(w!("Other")).is_some(), "別的程式不受影響");

        // 啟動資料夾的捷徑：不另外寫登錄檔，停用一樣看得出來
        assert!(is_on(root, true, Some(new)));
        write(root, APPROVED_LINK, LINK_NAME, &OFF);
        assert!(!is_on(root, true, Some(new)));
        turn_on(root, true, new).unwrap();
        assert!(is_on(root, true, Some(new)) && !is_on(root, false, Some(new)));

        unsafe { RegCloseKey(root).ok().unwrap() };
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_value_may_have_no_quotes_or_extra_arguments() {
        let exe = Path::new(r"D:\My Apps\ovelo.exe");
        let v = |s: &str| s.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        assert!(runs(&v(r#""D:\My Apps\Ovelo.exe""#), exe));
        assert!(runs(&v(r#""D:\My Apps\ovelo.exe" --quiet"#), exe));
        assert!(runs(&v(r"D:\My Apps\ovelo.exe"), exe));
        assert!(!runs(&v(r#""D:\ovelo.exe""#), exe));
        assert!(!runs(&[], exe));
    }
}
