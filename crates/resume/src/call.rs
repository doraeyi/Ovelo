//! 剛關掉的視窗是不是通話或會議：看它的程式是不是到剛剛都還在用麥克風。
//!
//! Windows 把每個程式使用麥克風的時間記在登錄檔（和工作列的麥克風圖示同一份，見 `crates/privacy`）。
//! 只在視窗關掉的那一刻讀一次，不監看；完全不碰麥克風本身。

use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_ENUMERATE_SUB_KEYS, KEY_QUERY_VALUE, RRF_RT_REG_QWORD, RegCloseKey, RegEnumKeyExW, RegGetValueW,
    RegOpenKeyExW,
};
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows::core::{PCWSTR, PWSTR, w};

/// 停止使用麥克風後這麼久以內關掉視窗，都算剛結束通話（掛斷後常有評分之類的畫面）。單位同 FILETIME。
const RECENT: u64 = 2 * 60 * 10_000_000;

/// 一個程式在麥克風紀錄裡的名字。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum App {
    /// 市集程式：套件系列名稱（`MSTeams_8wekyb3d8bbwe`）。
    Package(String),
    /// 傳統程式：安裝資料夾，`\` 換成 `#`。比資料夾而不是執行檔：通話常由同一個資料夾裡的另一個執行檔負責。
    Folder(String),
}

/// 執行檔的完整路徑 → 紀錄裡的名字。
pub fn app(path: &str) -> Option<App> {
    let (dir, _) = path.rsplit_once('\\')?;
    // …\WindowsApps\MSTeams_24.1.2.3_x64__8wekyb3d8bbwe\ms-teams.exe
    if let Some((_, rest)) = path.split_once("\\WindowsApps\\")
        && let Some(full) = rest.split('\\').next()
        && let (Some((name, _)), Some((_, publisher))) = (full.split_once('_'), full.rsplit_once('_'))
    {
        return Some(App::Package(format!("{name}_{publisher}")));
    }
    Some(App::Folder(format!("{}#", dir.replace('\\', "#"))))
}

impl App {
    fn matches(&self, key: &str) -> bool {
        match self {
            App::Package(name) => key.eq_ignore_ascii_case(name),
            App::Folder(dir) => key.get(..dir.len()).is_some_and(|k| k.eq_ignore_ascii_case(dir)),
        }
    }
}

/// `stop` 是停止使用的時間，0 代表還在用。
fn recent(start: u64, stop: u64, now: u64) -> bool {
    start != 0 && (stop == 0 || now.saturating_sub(stop) <= RECENT)
}

/// 行程的執行檔。要趁行程還在時問，視窗關掉後可能就問不到了。
pub fn app_of(pid: u32) -> Option<App> {
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(process);
        ok.ok()?;
    }
    app(&String::from_utf16_lossy(&buf[..len as usize]))
}

/// 這個程式是不是正在用、或剛剛還在用麥克風。
pub fn used_microphone(app: &App) -> bool {
    let path = match app {
        App::Package(_) => w!(r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone"),
        App::Folder(_) => w!(r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone\NonPackaged"),
    };
    let now = unsafe { GetSystemTimeAsFileTime() };
    let now = u64::from(now.dwHighDateTime) << 32 | u64::from(now.dwLowDateTime);
    let mut key = HKEY::default();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, path, None, KEY_ENUMERATE_SUB_KEYS | KEY_QUERY_VALUE, &mut key) } != ERROR_SUCCESS {
        return false;
    }
    let mut name = [0u16; 512];
    let mut found = false;
    for i in 0.. {
        let mut len = name.len() as u32;
        if unsafe { RegEnumKeyExW(key, i, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None) } != ERROR_SUCCESS {
            break;
        }
        // 系統寫進 name 的內容以 0 結尾，可以直接當成子機碼名稱
        let sub = PCWSTR(name.as_ptr());
        if app.matches(&String::from_utf16_lossy(&name[..len as usize]))
            && let (Some(start), Some(stop)) = (qword(key, sub, w!("LastUsedTimeStart")), qword(key, sub, w!("LastUsedTimeStop")))
            && recent(start, stop, now)
        {
            found = true;
            break;
        }
    }
    unsafe {
        let _ = RegCloseKey(key);
    }
    found
}

fn qword(key: HKEY, sub: PCWSTR, value: PCWSTR) -> Option<u64> {
    let mut v = 0u64;
    let mut size = size_of::<u64>() as u32;
    let r = unsafe { RegGetValueW(key, sub, value, RRF_RT_REG_QWORD, None, Some((&raw mut v).cast()), Some(&mut size)) };
    (r == ERROR_SUCCESS).then_some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_name_used_in_the_microphone_records() {
        let teams = app(r"C:\Program Files\WindowsApps\MSTeams_24.1.2.3_x64__8wekyb3d8bbwe\ms-teams.exe").unwrap();
        assert_eq!(teams, App::Package("MSTeams_8wekyb3d8bbwe".into()));
        assert!(teams.matches("MSTeams_8wekyb3d8bbwe"));
        assert!(!teams.matches("MSTeams2_8wekyb3d8bbwe"));

        let zoom = app(r"C:\Users\me\AppData\Roaming\Zoom\bin\Zoom.exe").unwrap();
        assert!(zoom.matches("C:#Users#me#AppData#Roaming#Zoom#bin#Zoom.exe"));
        assert!(zoom.matches("c:#users#me#appdata#roaming#zoom#bin#CptHost.exe"), "同一個資料夾裡的另一個執行檔");
        assert!(!zoom.matches("C:#Users#me#AppData#Roaming#Zoom#bin2#Zoom.exe"));
        assert!(!zoom.matches("C:#Users"));
        assert!(!app(r"D:\文件\a.exe").unwrap().matches("D:#文字#a.exe"), "切在中文字中間也不會出錯");
        assert_eq!(app("沒有資料夾"), None);
    }

    #[test]
    fn a_call_that_just_ended_counts() {
        let now = 10 * RECENT;
        assert!(recent(1, 0, now), "還在用");
        assert!(recent(1, now - RECENT, now));
        assert!(!recent(1, now - RECENT - 1, now), "早就掛斷了");
        assert!(!recent(0, 0, now), "從來沒用過");
    }

    #[test]
    fn reads_real_process_and_records() {
        // 測試程式沒有用麥克風；同時確認讀得到行程與登錄檔、不會出錯
        let me = app_of(std::process::id()).expect("讀得到自己的執行檔");
        assert!(matches!(me, App::Folder(_)));
        assert!(!used_microphone(&me));
        assert_eq!(app_of(0), None);
    }
}
