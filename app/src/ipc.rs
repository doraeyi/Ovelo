//! 本機 API：其他程式透過 named pipe 叫 Ovelo 做事（目前是顯示即時活動）。
//!
//! - 管道名稱 `\\.\pipe\ovelo-<工作階段編號>`：同一台電腦不同登入使用者各用各的。
//! - 只接受本機連線（PIPE_REJECT_REMOTE_CLIENTS）；預設安全性只有建立者（同一使用者）能寫入。
//! - 每次連線送一則請求、收一則回應。請求是 TOML（沿用設定檔解析器），回應是 `ok…` 或 `error: …`。
//! - 伺服器是一條背景執行緒，一直等到有人連線，沒有連線時完全不佔 CPU。
//! - 一次只服務一個客戶端，所以連上之後的每一步都有時間限制（[`CLIENT_TIMEOUT_MS`]）：
//!   連上卻不送請求、或不讀回應的程式，不能擋住其他人。
//! - 建立管道時帶 FILE_FLAG_FIRST_PIPE_INSTANCE：已經有 Ovelo 在執行就會失敗，順便做到「只能開一個」。
//!
//! 協定說明見 docs/local-api.md。主程式（伺服器）與 ovelo-cli（客戶端）共用這個檔案。

#![allow(dead_code)] // 伺服器與客戶端各自只用到一部分

use std::collections::VecDeque;
use std::sync::Mutex;

use ovelo_api::config::parse;
use ovelo_api::{Table, Value, one_line};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ,
    GENERIC_WRITE, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_MESSAGE, PIPE_WAIT, SetNamedPipeHandleState, WaitNamedPipeW,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{CreateEventW, GetCurrentProcessId, INFINITE, WaitForSingleObject};
use windows::core::PCWSTR;

/// 一則請求或回應的最大長度。通知只需要一行字，4 KB 綽綽有餘。
pub const MAX_MESSAGE: usize = 4096;
/// 客戶端連上後，送出請求與讀走回應各最多等多久。比 `ovelo-cli` 排隊的 2 秒短，後面的人還等得到。
const CLIENT_TIMEOUT_MS: u32 = 800;
/// 通知文字上限（字元數）。膠囊只顯示一行，太長也看不到。
pub const MAX_TEXT_CHARS: usize = 200;
pub const MIN_DURATION_MS: i64 = 500;
pub const MAX_DURATION_MS: i64 = 30_000;
pub const DEFAULT_DURATION_MS: u32 = 3000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub text: String,
    pub danger: bool,
    pub duration_ms: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Ping,
    Notify(Notice),
    /// 把資料交給指定模組（`Module::receive`）。`data` 是整則請求，模組只讀自己認得的欄位。
    Send { module: String, data: Table },
}

/// 伺服器收到、還沒交給主執行緒處理的項目。
#[derive(Debug)]
pub enum Inbound {
    Notice(Notice),
    Send { module: String, data: Table },
}

fn pipe_name() -> Vec<u16> {
    let mut session = 0u32;
    unsafe {
        let _ = ProcessIdToSessionId(GetCurrentProcessId(), &mut session);
    }
    format!(r"\\.\pipe\ovelo-{session}").encode_utf16().chain(std::iter::once(0)).collect()
}

// ── 協定 ──────────────────────────────────────────────────

/// 解析並驗證一則請求。錯誤訊息會原樣回給客戶端，所以用使用者看得懂的中文。
pub fn parse_request(src: &str) -> Result<Request, String> {
    let t = parse(src).map_err(|e| format!("請求格式錯誤：{e}"))?;
    match t.str("cmd")? {
        Some("ping") => Ok(Request::Ping),
        Some("notify") => {
            let text = one_line(t.str("text")?.unwrap_or(""));
            if text.is_empty() {
                return Err("notify 需要 text".into());
            }
            let text: String = text.chars().take(MAX_TEXT_CHARS).collect();
            let danger = match t.str("color")? {
                None | Some("accent") => false,
                Some("danger") => true,
                Some(other) => return Err(format!("color 只能是 accent 或 danger，收到「{other}」")),
            };
            let duration_ms = match t.int("duration_ms")? {
                None => DEFAULT_DURATION_MS,
                // 0：停留到使用者展開面板看過為止
                Some(0) => 0,
                Some(ms) if (MIN_DURATION_MS..=MAX_DURATION_MS).contains(&ms) => ms as u32,
                Some(ms) => {
                    return Err(format!(
                        "duration_ms = {ms} 超出範圍，請填 {MIN_DURATION_MS} 到 {MAX_DURATION_MS}，或 0（停留到展開面板看過為止）"
                    ));
                }
            };
            Ok(Request::Notify(Notice { text, danger, duration_ms }))
        }
        Some("send") => {
            let module = t.str("module")?.ok_or("send 需要 module")?;
            if module.is_empty() || !module.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
                return Err(format!("module「{module}」不是合法的模組 id"));
            }
            Ok(Request::Send { module: module.to_owned(), data: t.clone() })
        }
        Some(other) => Err(format!("不認得的指令「{other}」，可用：notify、send、ping")),
        None => Err("請求少了 cmd".into()),
    }
}

/// 把字串寫成 TOML 的雙引號字串。
pub fn toml_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn toml_value(v: &Value) -> Option<String> {
    match v {
        Value::Str(s) => Some(toml_string(s)),
        Value::Int(n) => Some(n.to_string()),
        // 一定要帶小數點，否則讀回來會變成整數
        Value::Float(f) if f.is_finite() => Some(format!("{f:?}")),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

pub fn encode(req: &Request) -> String {
    match req {
        Request::Ping => "cmd = \"ping\"\n".into(),
        Request::Send { module, data } => {
            let mut out = format!("cmd = \"send\"\nmodule = {}\n", toml_string(module));
            for key in data.keys().filter(|k| *k != "cmd" && *k != "module") {
                // key 只允許英數、_、-，否則略過（不能讓 key 破壞格式）
                if !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
                    continue;
                }
                if let Some(v) = data.get(key).and_then(toml_value) {
                    out.push_str(&format!("{key} = {v}\n"));
                }
            }
            out
        }
        // 在這裡就截短：整則請求有長度上限，太長會送不出去
        Request::Notify(n) => format!(
            "cmd = \"notify\"\ntext = {}\ncolor = \"{}\"\nduration_ms = {}\n",
            toml_string(&n.text.trim().chars().take(MAX_TEXT_CHARS).collect::<String>()),
            if n.danger { "danger" } else { "accent" },
            n.duration_ms
        ),
    }
}

// ── 伺服器（ovelo.exe）──────────────────────────────────────

/// 收到、還沒交給主執行緒的項目。
static INBOX: Mutex<VecDeque<Inbound>> = Mutex::new(VecDeque::new());

/// 主執行緒收到通知訊息後呼叫，取走所有待處理的項目。
pub fn take_inbound() -> Vec<Inbound> {
    INBOX.lock().map(|mut q| q.drain(..).collect()).unwrap_or_default()
}

fn push_inbound(item: Inbound, notify_main: &impl Fn()) {
    if let Ok(mut q) = INBOX.lock() {
        // 主執行緒卡住時不讓佇列無限長大
        if q.len() >= 64 {
            q.pop_front();
        }
        q.push_back(item);
    }
    notify_main();
}

/// 目前有放進模式的模組 id。背景執行緒回應請求時用：模組沒啟用時，資料送到了也沒有作用，要讓對方知道。
static ENABLED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// 套用設定後由主執行緒更新。
pub fn set_enabled<'a>(ids: impl Iterator<Item = &'a str>) {
    if let Ok(mut list) = ENABLED.lock() {
        *list = ids.map(str::to_owned).collect();
    }
}

/// `send` 的回應。模組沒啟用時仍然是 `ok`（hooks、排程腳本常常不管有沒有啟用都送），但說明沒有作用。
fn send_reply(enabled: &[String], module: &str) -> String {
    if enabled.iter().any(|m| m == module) {
        "ok".into()
    } else {
        format!("ok 但「{module}」沒有放進任何模式，這次沒有作用。請在設定視窗的「模式」頁把它拖進去")
    }
}

/// 已建立、還沒開始服務的管道。
pub struct Server(isize);

/// 建立管道。已經有 Ovelo 在執行時回傳 None（呼叫端應直接結束）。
pub fn create_server() -> Option<Server> {
    create_server_at(&pipe_name())
}

fn create_server_at(name: &[u16]) -> Option<Server> {
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            // 送出方向不要緩衝：寫入要等客戶端讀走才算完成，這樣才知道什麼時候可以斷線
            0,
            MAX_MESSAGE as u32,
            0,
            None,
        )
    };
    (!handle.is_invalid()).then_some(Server(handle.0 as isize))
}

/// 等一個非同步的管道動作做完，最多等 `timeout_ms`；逾時就取消。回傳傳輸的位元組數。
/// 回傳時動作一定已經結束，系統不會再碰 `OVERLAPPED` 與緩衝區。
fn finish_io(
    pipe: HANDLE,
    event: HANDLE,
    timeout_ms: u32,
    start: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>,
) -> windows::core::Result<u32> {
    let mut ov = OVERLAPPED { hEvent: event, ..Default::default() };
    if let Err(e) = start(&mut ov) {
        if e.code() != ERROR_IO_PENDING.to_hresult() {
            return Err(e);
        }
        unsafe {
            if WaitForSingleObject(event, timeout_ms) != WAIT_OBJECT_0 {
                let _ = CancelIoEx(pipe, Some(&ov));
            }
        }
    }
    let mut n = 0u32;
    unsafe { GetOverlappedResult(pipe, &ov, &mut n, true)? };
    Ok(n)
}

/// 開背景執行緒服務請求。收到通知時放進 INBOX，再呼叫 `notify_main` 通知主執行緒。
pub fn serve(server: Server, notify_main: impl Fn() + Send + 'static) {
    let raw = server.0;
    let _ = std::thread::Builder::new().name("local-api".into()).stack_size(64 * 1024).spawn(move || {
        let pipe = HANDLE(raw as _);
        let Ok(event) = (unsafe { CreateEventW(None, true, false, PCWSTR::null()) }) else { return };
        let mut buf = vec![0u8; MAX_MESSAGE];
        loop {
            match finish_io(pipe, event, INFINITE, |ov| unsafe { ConnectNamedPipe(pipe, Some(ov)) }) {
                Ok(_) => {}
                // 客戶端在 Create 與 Connect 之間就連上了，也算成功
                Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => {}
                // 連上之後馬上又關掉了：斷線、等下一個
                Err(e) if e.code() == ERROR_NO_DATA.to_hresult() => {
                    let _ = unsafe { DisconnectNamedPipe(pipe) };
                    continue;
                }
                Err(_) => return,
            }
            let reply = match finish_io(pipe, event, CLIENT_TIMEOUT_MS, |ov| unsafe { ReadFile(pipe, Some(&mut buf), None, Some(ov)) }) {
                Ok(read) => match std::str::from_utf8(&buf[..read as usize]) {
                    Ok(src) => match parse_request(src) {
                        Ok(Request::Ping) => format!("ok Ovelo {}", env!("CARGO_PKG_VERSION")),
                        Ok(Request::Notify(n)) => {
                            push_inbound(Inbound::Notice(n), &notify_main);
                            "ok".into()
                        }
                        Ok(Request::Send { module, data }) => {
                            let reply = ENABLED.lock().map_or_else(|_| "ok".into(), |list| send_reply(&list, &module));
                            push_inbound(Inbound::Send { module, data }, &notify_main);
                            reply
                        }
                        Err(e) => format!("error: {e}"),
                    },
                    Err(_) => "error: 請求不是合法的 UTF-8".into(),
                },
                Err(_) => "error: 請求太長、讀取失敗或太久沒有送出".into(),
            };
            let _ = finish_io(pipe, event, CLIENT_TIMEOUT_MS, |ov| unsafe { WriteFile(pipe, Some(reply.as_bytes()), None, Some(ov)) });
            let _ = unsafe { DisconnectNamedPipe(pipe) };
        }
    });
}

// ── 客戶端（ovelo-cli.exe）──────────────────────────────────

#[derive(Debug)]
pub enum ClientError {
    /// 沒有 Ovelo 在執行。
    NotRunning,
    Io(String),
}

/// 送出請求並等待回應。
pub fn send(req: &Request) -> Result<String, ClientError> {
    send_to(&pipe_name(), req)
}

fn send_to(name: &[u16], req: &Request) -> Result<String, ClientError> {
    let pipe = loop {
        match unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        } {
            Ok(h) => break h,
            Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return Err(ClientError::NotRunning),
            // 另一個客戶端正在用，最多等 2 秒
            Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() => {
                if !unsafe { WaitNamedPipeW(PCWSTR(name.as_ptr()), 2000) }.as_bool() {
                    return Err(ClientError::Io("Ovelo 忙碌中，請稍後再試".into()));
                }
            }
            Err(e) => return Err(ClientError::Io(e.message())),
        }
    };
    let result = (|| unsafe {
        SetNamedPipeHandleState(pipe, Some(&PIPE_READMODE_MESSAGE), None, None).map_err(|e| e.message())?;
        let msg = encode(req);
        if msg.len() > MAX_MESSAGE {
            return Err("訊息太長".to_string());
        }
        WriteFile(pipe, Some(msg.as_bytes()), None, None).map_err(|e| e.message())?;
        let mut buf = vec![0u8; MAX_MESSAGE];
        let mut read = 0u32;
        ReadFile(pipe, Some(&mut buf), Some(&mut read), None).map_err(|e| e.message())?;
        Ok(String::from_utf8_lossy(&buf[..read as usize]).into_owned())
    })();
    unsafe {
        let _ = CloseHandle(pipe);
    }
    result.map_err(ClientError::Io)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(text: &str, danger: bool, ms: u32) -> Request {
        Request::Notify(Notice { text: text.into(), danger, duration_ms: ms })
    }

    #[test]
    fn send_reply_says_when_module_is_off() {
        let on = ["timer".to_owned(), "widget-build".to_owned()];
        assert_eq!(send_reply(&on, "timer"), "ok");
        assert_eq!(send_reply(&on, "widget-build"), "ok");
        // 仍然是 ok 開頭（ovelo-cli 用它判斷成功），但說得出是哪個模組
        let off = send_reply(&on, "widget-buil");
        assert!(off.starts_with("ok ") && off.contains("widget-buil"), "{off}");
    }

    #[test]
    fn encode_then_parse_round_trips() {
        for req in [
            Request::Ping,
            notice("Claude 任務完成", false, 3000),
            notice("路徑 C:\\Users\\me 有 \"引號\"", true, 500),
        ] {
            assert_eq!(parse_request(&encode(&req)), Ok(req));
        }
    }

    /// 膠囊只有一行：換行換成空白，第二行以後才看得到。
    #[test]
    fn lines_are_joined() {
        let lines = parse_request("cmd = \"notify\"\ntext = \"建置失敗\\r\\n3 個錯誤\\n\"");
        assert_eq!(lines, Ok(notice("建置失敗 3 個錯誤", false, DEFAULT_DURATION_MS)));
        assert!(parse_request("cmd = \"notify\"\ntext = \" \\n \"").is_err());
    }

    #[test]
    fn defaults_and_limits() {
        assert_eq!(parse_request("cmd = \"notify\"\ntext = \"嗨\""), Ok(notice("嗨", false, DEFAULT_DURATION_MS)));
        let long = "字".repeat(500);
        let Ok(Request::Notify(n)) = parse_request(&format!("cmd = \"notify\"\ntext = \"{long}\"")) else { panic!() };
        assert_eq!(n.text.chars().count(), MAX_TEXT_CHARS);
        // 送出的那一邊也會截短，再長都放得進一則請求
        let sent = encode(&notice(&"\u{1F389}".repeat(5000), true, 500));
        assert!(sent.len() < MAX_MESSAGE);
        let Ok(Request::Notify(n)) = parse_request(&sent) else { panic!() };
        assert_eq!(n.text.chars().count(), MAX_TEXT_CHARS);
    }

    #[test]
    fn rejects_bad_requests_with_readable_errors() {
        let cases = [
            ("", "cmd"),
            ("cmd = \"launch\"", "不認得"),
            ("cmd = \"notify\"", "text"),
            ("cmd = \"notify\"\ntext = \"   \"", "text"),
            ("cmd = \"notify\"\ntext = \"x\"\ncolor = \"red\"", "accent 或 danger"),
            ("cmd = \"notify\"\ntext = \"x\"\nduration_ms = 99", "超出範圍"),
            ("cmd = \"notify\"\ntext = \"x\"\nduration_ms = \"long\"", "整數"),
            ("cmd = notify", "格式錯誤"),
        ];
        for (src, expect) in cases {
            let e = parse_request(src).unwrap_err();
            assert!(e.contains(expect), "{src:?} → {e}");
        }
    }

    #[test]
    fn send_round_trips_and_validates_module() {
        let src = "cmd = \"send\"\nmodule = \"claude\"\nfive_hour_pct = 23.5\nfive_hour_resets_at = 1738425600\nmodel = \"Opus\"\n";
        let req = parse_request(src).unwrap();
        let Request::Send { module, data } = &req else { panic!() };
        assert_eq!(module, "claude");
        assert_eq!(data.float("five_hour_pct"), Ok(Some(23.5)));
        assert_eq!(data.int("five_hour_resets_at"), Ok(Some(1738425600)));
        // 整數百分比也要能正確往返（50.0 不能變成 50 整數之外的東西）
        let again = parse_request(&encode(&req)).unwrap();
        assert_eq!(again, req);
        assert!(parse_request("cmd = \"send\"").unwrap_err().contains("module"));
        assert!(parse_request("cmd = \"send\"\nmodule = \"Bad Id\"").unwrap_err().contains("不是合法"));
    }

    #[test]
    fn control_characters_cannot_break_out_of_the_string() {
        let s = toml_string("a\u{1}b\"\\");
        assert_eq!(parse(&format!("x = {s}")).unwrap().str("x"), Ok(Some("a b\"\\")));
    }

    fn test_pipe(tag: &str) -> Vec<u16> {
        format!(r"\\.\pipe\ovelo-test-{}-{tag}", std::process::id()).encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 只連上，什麼都不做。上一個客戶端剛走、伺服器還沒準備好時會是「忙碌」，和 [`send_to`] 一樣等一下再試。
    fn connect(name: &[u16]) -> std::fs::File {
        let path = String::from_utf16_lossy(&name[..name.len() - 1]);
        loop {
            match std::fs::OpenOptions::new().read(true).write(true).open(&path) {
                Ok(f) => return f,
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => {
                    assert!(unsafe { WaitNamedPipeW(PCWSTR(name.as_ptr()), 2000) }.as_bool(), "等不到伺服器");
                }
                Err(e) => panic!("{e}"),
            }
        }
    }

    fn ping_ok(name: &[u16]) {
        let r = send_to(name, &Request::Ping);
        assert!(matches!(&r, Ok(s) if s.starts_with("ok Ovelo ")), "{r:?}");
    }

    #[test]
    fn silent_client_does_not_block_others() {
        let name = test_pipe("silent");
        serve(create_server_at(&name).unwrap(), || {});
        ping_ok(&name);
        let _silent = connect(&name);
        ping_ok(&name);
    }

    #[test]
    fn client_that_never_reads_does_not_block_others() {
        use std::io::Write as _;
        let name = test_pipe("noread");
        serve(create_server_at(&name).unwrap(), || {});
        let mut c = connect(&name);
        c.write_all(encode(&Request::Ping).as_bytes()).unwrap();
        ping_ok(&name);
    }

    /// 讀到結尾的客戶端：讀走回應後馬上斷線，不用等到逾時。
    #[test]
    fn disconnects_as_soon_as_reply_is_read() {
        use std::io::{Read as _, Write as _};
        let name = test_pipe("toend");
        serve(create_server_at(&name).unwrap(), || {});
        let mut c = connect(&name);
        c.write_all(encode(&Request::Ping).as_bytes()).unwrap();
        let start = std::time::Instant::now();
        let mut reply = Vec::new();
        let _ = c.read_to_end(&mut reply);
        assert!(reply.starts_with(b"ok Ovelo "), "{}", String::from_utf8_lossy(&reply));
        assert!(start.elapsed().as_millis() < u128::from(CLIENT_TIMEOUT_MS) / 2);
    }

    /// 伺服器還沒開始等，客戶端就連上又關掉：之後仍然要能服務。
    #[test]
    fn survives_client_gone_before_serving() {
        let name = test_pipe("gone");
        let server = create_server_at(&name).unwrap();
        drop(connect(&name));
        serve(server, || {});
        ping_ok(&name);
    }
}
