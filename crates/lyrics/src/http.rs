//! 用 WinHTTP 對 lrclib.net 送一個 GET（系統內建，不引入 HTTP crate）。只在背景執行緒呼叫，會阻塞到有結果或逾時。

use std::sync::OnceLock;

use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetTimeouts,
};
use windows::core::{HSTRING, PCWSTR, w};

const HOST: &str = "lrclib.net";
/// 回應最多讀這麼多（歌詞通常 < 20 KB），避免異常回應吃掉記憶體。
const MAX_BODY: usize = 512 * 1024;

pub enum Reply {
    Ok(String),
    /// 伺服器明確說沒有，或不接受這個查詢（4xx）：再問一次結果也一樣。
    NotFound,
    /// 網路錯誤、逾時、伺服器忙碌或出錯：不快取，下次再試。
    Failed,
    /// 根本連不上（沒有網路、網站沒回應）：換一個查詢也一樣。
    Unreachable,
}

/// 關閉時自動釋放的 WinHTTP handle。
struct Handle(*mut core::ffi::c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// 整個程式共用的 WinHTTP 工作階段，第一次查歌詞時才建立，之後不關。
///
/// 每次查詢各開各關的話，系統每次會留下 1–2 個 handle 不還（2026-12-23 實測：連續 12 次多 20 個，共用時 0 個）。
/// 工作階段本身可以跨執行緒使用。
fn session() -> Option<*mut core::ffi::c_void> {
    static SESSION: OnceLock<usize> = OnceLock::new();
    if let Some(&s) = SESSION.get() {
        return Some(s as _);
    }
    unsafe {
        // LRCLIB 希望用戶端帶上能辨識的 User-Agent
        let new = Handle(WinHttpOpen(
            w!("Ovelo (https://github.com/doraeyi/Ovelo)"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if new.0.is_null() {
            return None;
        }
        // 解析、連線、送出、接收各 10 秒
        WinHttpSetTimeouts(new.0, 10_000, 10_000, 10_000, 10_000).ok()?;
        // 兩條執行緒同時建立時只留先放進去的，另一個在這裡關掉
        if SESSION.set(new.0 as usize).is_ok() {
            std::mem::forget(new);
        }
    }
    SESSION.get().map(|&s| s as _)
}

pub fn get(path: &str) -> Reply {
    unsafe { get_inner(path) }.unwrap_or(Reply::Failed)
}

unsafe fn get_inner(path: &str) -> Option<Reply> {
    unsafe {
        let connect = Handle(WinHttpConnect(session()?, &HSTRING::from(HOST), 443, 0));
        if connect.0.is_null() {
            return None;
        }
        let request = Handle(WinHttpOpenRequest(
            connect.0,
            w!("GET"),
            &HSTRING::from(path),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_OPEN_REQUEST_FLAGS(WINHTTP_FLAG_SECURE.0),
        ));
        if request.0.is_null() {
            return None;
        }
        // 解析名稱和連線都在這一步；連上之後才慢或出錯的，會在下一步失敗
        if WinHttpSendRequest(request.0, None, None, 0, 0, 0).is_err() {
            return Some(Reply::Unreachable);
        }
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).ok()?;

        let mut status: u32 = 0;
        let mut len = size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut _),
            &mut len,
            std::ptr::null_mut(),
        )
        .ok()?;
        if status != 200 {
            return refused(status).then_some(Reply::NotFound);
        }

        let mut body = Vec::with_capacity(16 * 1024);
        loop {
            let mut avail = 0u32;
            WinHttpQueryDataAvailable(request.0, &mut avail).ok()?;
            if avail == 0 {
                break;
            }
            if body.len() + avail as usize > MAX_BODY {
                return None;
            }
            let start = body.len();
            body.resize(start + avail as usize, 0);
            let mut read = 0u32;
            WinHttpReadData(request.0, body[start..].as_mut_ptr().cast(), avail, &mut read).ok()?;
            body.truncate(start + read as usize);
            if read == 0 {
                break;
            }
        }
        String::from_utf8(body).ok().map(Reply::Ok)
    }
}

/// 這個狀態碼是不是「再問一次也一樣」。408（逾時）與 429（太頻繁）過一陣子會好，不算。
fn refused(status: u32) -> bool {
    (400..500).contains(&status) && !matches!(status, 408 | 429)
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_definite_refusals_are_remembered() {
        assert!(super::refused(404));
        assert!(super::refused(400));
        for retry in [301, 408, 429, 500, 503] {
            assert!(!super::refused(retry), "{retry}");
        }
    }

    /// 實際連到 lrclib.net（需要網路），預設不跑：`cargo test -p ovelo-lyrics -- --ignored`
    #[test]
    #[ignore]
    fn fetches_from_lrclib() {
        let path = crate::logic::query_path("Coldplay", "Yellow", "", 266_000);
        match super::get(&path) {
            super::Reply::Ok(body) => assert!(matches!(crate::logic::parse_response(&body), crate::logic::Found::Synced(_))),
            _ => panic!("抓不到"),
        }
    }
}
