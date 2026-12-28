//! 外掛行程：啟動、讀標準輸出（每行一個 JSON）、寫事件到標準輸入、跟著 Ovelo 一起結束。
//!
//! - 外掛放進一個 Job object（`KILL_ON_JOB_CLOSE`）：模組被移除、Ovelo 結束或當掉時，系統會把外掛和它開的子行程一起關掉，
//!   不會留下孤兒行程。
//! - 讀取執行緒阻塞在 `read`，外掛沒輸出時 0 CPU。連續很多行時只保留合併後的最新狀態，
//!   而且同一時間最多一則喚醒訊息在主執行緒排隊（`queued`），外掛狂印也不會塞爆訊息佇列。
//!   讀取有速度上限（[`Paced`]），狂印的外掛會被系統擋在寫入那邊，不會讓 Ovelo 用掉一整個 CPU 核心。
//! - 寫入在另一條執行緒：外掛不讀標準輸入時，卡住的是那條執行緒，不是 UI；佇列滿了就丟掉事件。

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ovelo_api::Waker;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Globalization::{CP_ACP, MB_ERR_INVALID_CHARS, MultiByteToWideChar};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};

use crate::logic::{self, MAX_LINE, Update};

/// winerror.h：檔案存在但不是執行檔，例如直接寫 .py。
const ERROR_BAD_EXE_FORMAT: i32 = 193;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// 寫給外掛的事件最多排幾則（外掛不讀時就丟掉後面的）。
const OUTBOX: usize = 16;
/// 每 `PACE_WINDOW` 最多讀這麼多位元組，大約每秒 2000 行，正常的外掛碰不到。
const PACE_BYTES: usize = 8 * 1024;
const PACE_WINDOW: Duration = Duration::from_millis(100);

/// 讀取執行緒交給主執行緒的東西。
#[derive(Default)]
pub struct Inbox {
    pub update: Update,
    /// 外掛結束了：結束代碼的說明。
    pub exited: Option<String>,
}

pub struct Shared {
    pub inbox: Mutex<Inbox>,
    /// 已經送出喚醒、主執行緒還沒拿走：這段期間的新資料只合併、不再喚醒。
    pub queued: AtomicBool,
}

pub struct Plugin {
    job: HANDLE,
    outbox: SyncSender<String>,
}

// HANDLE 只是一個數字；Job 只在擁有它的模組（主執行緒）上關閉
unsafe impl Send for Plugin {}

impl Plugin {
    /// 啟動 `command`（工作目錄 `dir`）。失敗時回傳給使用者看的原因。
    pub fn spawn(command: &str, dir: &std::path::Path, shared: Arc<Shared>, waker: Waker) -> Result<Plugin, String> {
        let (prog, args) = logic::split_command(command).ok_or("command 是空的")?;
        let mut child = Command::new(prog)
            .raw_arg(args)
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| match e.raw_os_error() {
                _ if e.kind() == ErrorKind::NotFound => format!("找不到程式：{prog}"),
                Some(ERROR_BAD_EXE_FORMAT) => format!("這不是執行檔：{prog}\n腳本前面要加上執行它的程式，例如 pythonw"),
                _ => format!("無法啟動：{e}（{prog}）"),
            })?;
        let job = unsafe { make_job(&child) };
        let stdout = child.stdout.take().expect("已設定 piped");
        let mut stdin = child.stdin.take().expect("已設定 piped");

        let (outbox, rx) = sync_channel::<String>(OUTBOX);
        let _ = std::thread::Builder::new().name("widget-out".into()).stack_size(32 * 1024).spawn(move || {
            for line in rx {
                if stdin.write_all(line.as_bytes()).and_then(|()| stdin.flush()).is_err() {
                    break;
                }
            }
        });
        let _ = std::thread::Builder::new()
            .name("widget-in".into())
            .stack_size(64 * 1024)
            .spawn(move || read_loop(child, stdout, &shared, waker));
        Ok(Plugin { job, outbox })
    }

    /// 寫一行事件給外掛（不等待；外掛不讀時丟掉）。
    pub fn send(&self, line: String) {
        if let Err(TrySendError::Full(_)) = self.outbox.try_send(line) {
            // 外掛沒在讀標準輸入：丟掉，不卡 UI
        }
    }
}

impl Drop for Plugin {
    fn drop(&mut self) {
        // 關掉 Job：系統結束外掛（和它的子行程）；讀取執行緒讀到結尾後自己結束
        if !self.job.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.job);
            }
        }
    }
}

unsafe fn make_job(child: &Child) -> HANDLE {
    unsafe {
        let Ok(job) = CreateJobObjectW(None, None) else {
            return HANDLE::default();
        };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const _,
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .is_ok()
            && AssignProcessToJobObject(job, HANDLE(child.as_raw_handle())).is_ok();
        if !ok {
            let _ = CloseHandle(job);
            return HANDLE::default();
        }
        job
    }
}

fn deliver(shared: &Shared, waker: Waker, f: impl FnOnce(&mut Inbox)) {
    f(&mut shared.inbox.lock().unwrap_or_else(|e| e.into_inner()));
    if !shared.queued.swap(true, Ordering::AcqRel) {
        waker.wake();
    }
}

/// 一行輸出的文字。不是 UTF-8 時用系統的編碼（繁體中文 Windows 是 Big5）讀：
/// Python 印到 pipe 時預設就是系統的編碼，不處理的話中文外掛會一直停在「等待外掛輸出…」。
pub fn decode(line: &[u8]) -> Option<std::borrow::Cow<'_, str>> {
    if let Ok(s) = std::str::from_utf8(line) {
        return Some(s.into());
    }
    // 每個位元組最多變成一個 UTF-16 單元
    let mut wide = vec![0u16; line.len()];
    let n = unsafe { MultiByteToWideChar(CP_ACP, MB_ERR_INVALID_CHARS, line, Some(&mut wide)) };
    (n > 0).then(|| String::from_utf16_lossy(&wide[..n as usize]).into())
}

/// 丟掉到換行為止的內容。邊讀邊丟、不留在記憶體：外掛可能永遠不換行。讀到結尾時回傳 false。
fn skip_line(reader: &mut impl BufRead) -> bool {
    loop {
        let Ok(buf) = reader.fill_buf() else { return false };
        if buf.is_empty() {
            return false;
        }
        let end = buf.iter().position(|&b| b == b'\n');
        let n = end.map_or(buf.len(), |i| i + 1);
        reader.consume(n);
        if end.is_some() {
            return true;
        }
    }
}

/// 限制讀取速度。超過上限就先不讀：pipe 滿了之後，外掛自己會停在寫入，兩邊的 CPU 都降下來。
/// 只有真的超過才會等，外掛安靜或照正常速度輸出時沒有額外的喚醒。
struct Paced<R> {
    inner: R,
    since: Instant,
    used: usize,
}

impl<R: Read> Paced<R> {
    fn new(inner: R) -> Self {
        Paced { inner, since: Instant::now(), used: 0 }
    }
}

impl<R: Read> Read for Paced<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.used >= PACE_BYTES {
            let rest = PACE_WINDOW.saturating_sub(self.since.elapsed());
            if !rest.is_zero() {
                std::thread::sleep(rest);
            }
            self.used = 0;
        }
        if self.used == 0 {
            self.since = Instant::now();
        }
        let n = self.inner.read(buf)?;
        self.used += n;
        Ok(n)
    }
}

fn read_loop(mut child: Child, stdout: impl Read, shared: &Shared, waker: Waker) {
    let mut reader = BufReader::with_capacity(4096, Paced::new(stdout));
    let mut line = Vec::with_capacity(256);
    loop {
        line.clear();
        // 限制長度：外掛不換行時也不會無限長
        match reader.by_ref().take(MAX_LINE as u64 + 1).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) if line.len() > MAX_LINE => {
                // 太長：丟掉直到換行
                if !line.ends_with(b"\n") && !skip_line(&mut reader) {
                    break;
                }
            }
            Ok(_) => {
                let Some(text) = decode(&line) else { continue };
                if let Some(u) = logic::from_json(&text).filter(|u| !u.is_empty()) {
                    deliver(shared, waker, |inbox| inbox.update.merge(u));
                }
            }
        }
    }
    let why = match child.wait() {
        Ok(s) => match s.code() {
            Some(0) => "外掛已結束".to_owned(),
            Some(c) => format!("外掛已結束（代碼 {c}）"),
            None => "外掛已結束".to_owned(),
        },
        Err(_) => "外掛已結束".to_owned(),
    };
    deliver(shared, waker, |inbox| inbox.exited = Some(why));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endless_output_is_paced_but_normal_output_is_not() {
        let start = Instant::now();
        let mut buf = [0u8; 4096];
        let mut r = Paced::new(std::io::repeat(b'x'));
        r.read_exact(&mut buf).unwrap();
        assert!(start.elapsed() < PACE_WINDOW, "一般的量馬上讀到");
        // 4 個時間窗的量：第一個不用等，後面三個各等一次
        for _ in 0..(4 * PACE_BYTES / buf.len()) {
            r.read_exact(&mut buf).unwrap();
        }
        assert!(start.elapsed() >= PACE_WINDOW * 3);
    }

    #[test]
    fn skip_line_stops_after_newline_or_at_end() {
        // 緩衝區很小，換行落在後面幾次讀取才出現
        let mut r = BufReader::with_capacity(4, &b"xxxxxxxxxxxxx\nnext"[..]);
        assert!(skip_line(&mut r));
        let mut rest = String::new();
        r.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "next");
        assert!(!skip_line(&mut BufReader::with_capacity(4, &b"xxxxxxxxxxxxx"[..])));
    }

    #[test]
    fn start_failure_says_what_to_fix() {
        let dir = std::env::temp_dir();
        let start = |command: &str| {
            let shared = Arc::new(Shared { inbox: Mutex::default(), queued: AtomicBool::new(false) });
            Plugin::spawn(command, &dir, shared, Waker::new(Default::default(), 0, 0)).err().unwrap()
        };
        assert_eq!(start(r"C:\ovelo-no-such\a.exe --x"), r"找不到程式：C:\ovelo-no-such\a.exe");
        let script = dir.join(format!("ovelo-plugin-{}.py", std::process::id()));
        std::fs::write(&script, "print(1)").unwrap();
        let why = start(&format!("\"{}\"", script.display()));
        std::fs::remove_file(&script).unwrap();
        assert!(why.starts_with("這不是執行檔") && why.contains("pythonw"), "{why}");
    }
}
