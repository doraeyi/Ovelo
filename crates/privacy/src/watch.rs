//! 背景執行緒：監看 Windows「誰正在用麥克風／鏡頭」的登錄檔紀錄。
//!
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\{microphone,webcam}`
//! 底下每個 App 一個子機碼（傳統桌面程式在 `NonPackaged` 底下，名稱是把路徑的 `\` 換成 `#`），
//! 有 `LastUsedTimeStart`、`LastUsedTimeStop` 兩個 QWORD；**Stop 為 0 代表正在使用**。
//! Windows 工作列上的麥克風圖示也是看這份紀錄。
//!
//! 用 `RegNotifyChangeKeyValue`（監看整個子樹）＋事件等待：有 App 開始或停止使用時系統才叫醒，
//! 平常執行緒睡在核心裡，0 CPU。叫醒後重新列舉一次（幾十個子機碼，微秒等級），狀態有變才通知模組。

use std::sync::{Arc, Mutex};

use ovelo_api::Waker;
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_ENUMERATE_SUB_KEYS, KEY_NOTIFY, KEY_QUERY_VALUE, REG_NOTIFY_CHANGE_LAST_SET,
    REG_NOTIFY_CHANGE_NAME, RRF_RT_REG_QWORD, RegCloseKey, RegEnumKeyExW, RegGetValueW, RegNotifyChangeKeyValue,
    RegOpenKeyExW,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::core::{HSTRING, PCWSTR, PWSTR};

use crate::logic::{Usage, app_name};

const BASE: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\";

/// 背景執行緒與模組共用的最新狀態。
pub type Shared = Arc<Mutex<Option<Usage>>>;

/// 讓模組停止背景執行緒。
pub struct Stop(isize);

impl Stop {
    pub fn stop(&self) {
        unsafe {
            let _ = SetEvent(HANDLE(self.0 as _));
        }
    }
}

fn open(path: &str) -> Option<HKEY> {
    let mut key = HKEY::default();
    let ok = unsafe {
        RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(path), None, KEY_NOTIFY | KEY_ENUMERATE_SUB_KEYS | KEY_QUERY_VALUE, &mut key)
    };
    (ok == ERROR_SUCCESS).then_some(key)
}

/// `key` 底下正在使用的子機碼名稱，轉成 App 名稱放進 `out`。
fn scan_key(key: HKEY, out: &mut Vec<String>) {
    let mut name = [0u16; 512];
    for i in 0.. {
        let mut len = name.len() as u32;
        let r = unsafe { RegEnumKeyExW(key, i, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None) };
        if r != ERROR_SUCCESS {
            break;
        }
        let sub = &name[..len as usize];
        let mut wide = sub.to_vec();
        wide.push(0);
        let read = |value: PCWSTR| {
            let mut v: u64 = 0;
            let mut size = 8u32;
            let r = unsafe {
                RegGetValueW(key, PCWSTR(wide.as_ptr()), value, RRF_RT_REG_QWORD, None, Some((&mut v as *mut u64).cast()), Some(&mut size))
            };
            (r == ERROR_SUCCESS).then_some(v)
        };
        if let (Some(start), Some(0)) = (read(windows::core::w!("LastUsedTimeStart")), read(windows::core::w!("LastUsedTimeStop")))
            && start != 0
        {
            let s = String::from_utf16_lossy(sub);
            let n = app_name(&s);
            if !out.contains(&n) {
                out.push(n);
            }
        }
    }
}

fn scan(cap: &str) -> Vec<String> {
    let mut out = Vec::new();
    for path in [format!("{BASE}{cap}"), format!("{BASE}{cap}\\NonPackaged")] {
        if let Some(k) = open(&path) {
            scan_key(k, &mut out);
            unsafe {
                let _ = RegCloseKey(k);
            }
        }
    }
    out.sort();
    out
}

pub fn current() -> Usage {
    Usage { mic: scan("microphone"), cam: scan("webcam") }
}

/// 開始監看。狀態改變時寫入 `shared` 並喚醒模組。
pub fn spawn(shared: Shared, waker: Waker) -> Option<Stop> {
    let quit = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.ok()?;
    let quit_raw = quit.0 as isize;
    std::thread::Builder::new()
        .stack_size(64 * 1024)
        .spawn(move || run(shared, waker, HANDLE(quit_raw as _)))
        .ok()?;
    Some(Stop(quit_raw))
}

fn run(shared: Shared, waker: Waker, quit: HANDLE) {
    let keys: Vec<HKEY> = ["microphone", "webcam"].iter().filter_map(|c| open(&format!("{BASE}{c}"))).collect();
    let events: Vec<HANDLE> = keys.iter().filter_map(|_| unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.ok()).collect();
    if keys.is_empty() || events.len() != keys.len() {
        return;
    }
    let mut last: Option<Usage> = None;
    loop {
        // 先登記通知再掃描：掃描期間發生的變化也會觸發下一次
        for (k, e) in keys.iter().zip(&events) {
            unsafe {
                let _ = RegNotifyChangeKeyValue(*k, true, REG_NOTIFY_CHANGE_LAST_SET | REG_NOTIFY_CHANGE_NAME, Some(*e), true);
            }
        }
        let now = current();
        if last.as_ref() != Some(&now) {
            *shared.lock().unwrap_or_else(|e| e.into_inner()) = Some(now.clone());
            last = Some(now);
            waker.wake();
        }
        let mut handles = vec![quit];
        handles.extend(&events);
        let r = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
        if r == WAIT_OBJECT_0 || r.0 >= WAIT_OBJECT_0.0 + handles.len() as u32 {
            break;
        }
    }
    unsafe {
        for k in keys {
            let _ = RegCloseKey(k);
        }
        for e in events {
            let _ = CloseHandle(e);
        }
        let _ = CloseHandle(quit);
    }
}
