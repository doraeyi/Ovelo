//! 啟動計時：設定環境變數 OVELO_TRACE=1 時，把各階段耗時寫到 %TEMP%\ovelo-trace.txt。
//! 沒設定時每個 mark 只是一次布林判斷，不配置記憶體。

use std::cell::RefCell;
use std::fmt::Write as _;
use std::time::Instant;

use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

struct Trace {
    start: Instant,
    last: Instant,
    out: String,
}

thread_local! {
    static TRACE: RefCell<Option<Trace>> = const { RefCell::new(None) };
}

fn filetime_100ns(ft: FILETIME) -> u64 {
    (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
}

/// 在 main 一開始呼叫。順便記錄「行程建立 → 進入 main」花了多久（載入 DLL 等）。
pub fn init() {
    if std::env::var_os("OVELO_TRACE").is_none() {
        return;
    }
    let mut out = String::new();
    unsafe {
        let (mut created, mut exit, mut kernel, mut user) = Default::default();
        if GetProcessTimes(GetCurrentProcess(), &mut created, &mut exit, &mut kernel, &mut user).is_ok() {
            let now = GetSystemTimeAsFileTime();
            let ms = (filetime_100ns(now).saturating_sub(filetime_100ns(created))) as f64 / 10_000.0;
            let _ = writeln!(out, "{ms:8.1} ms  行程建立 → 進入 main");
        }
    }
    let now = Instant::now();
    TRACE.with(|t| *t.borrow_mut() = Some(Trace { start: now, last: now, out }));
}

pub fn mark(label: &str) {
    TRACE.with(|t| {
        if let Some(t) = t.borrow_mut().as_mut() {
            let now = Instant::now();
            let step = (now - t.last).as_secs_f64() * 1000.0;
            let total = (now - t.start).as_secs_f64() * 1000.0;
            let _ = writeln!(t.out, "{step:8.1} ms  {label}（main 後累計 {total:.1} ms）");
            t.last = now;
        }
    });
}

pub fn flush() {
    TRACE.with(|t| {
        if let Some(t) = t.borrow_mut().take() {
            let _ = std::fs::write(std::env::temp_dir().join("ovelo-trace.txt"), t.out);
        }
    });
}

/// 右下角卡片視窗從「要求顯示」到「建立好並提交第一幀」的耗時，附加到 %TEMP%\ovelo-corner.txt。
/// 只在設定 OVELO_TRACE 時記錄（量測「需要時才建立視窗」的延遲用，見 docs/decisions.md）。
pub fn note_corner(elapsed: std::time::Duration) {
    if std::env::var_os("OVELO_TRACE").is_none() {
        return;
    }
    use std::io::Write as _;
    if let Ok(mut f) =
        std::fs::OpenOptions::new().create(true).append(true).open(std::env::temp_dir().join("ovelo-corner.txt"))
    {
        let _ = writeln!(f, "{:.1} ms", elapsed.as_secs_f64() * 1000.0);
    }
}
