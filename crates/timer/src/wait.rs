//! 在背景等到倒數結束。
//!
//! Windows 8 之後，等待的逾時與相對時間都**不計入睡眠**：只用「再等 N 毫秒」的話，計時中電腦睡了一小時，
//! 提醒就會晚一小時。所以同時等兩個，先到的算：
//! - waitable timer 的絕對時間：睡眠醒來時如果已經過了就立刻觸發。
//! - 等待的逾時：使用者把系統時間往回調時，絕對時間會變晚，靠這個準時。
//!
//! 醒來後一律以 `Instant`（計入睡眠、不受調整系統時間影響）判斷是不是真的到了，還沒到就重設再等。

use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_FAILED, WAIT_OBJECT_0};
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::Win32::System::Threading::{CreateEventW, CreateWaitableTimerW, SetEvent, SetWaitableTimer, WaitForMultipleObjects};
use windows::core::PCWSTR;

/// 最後一個使用者丟掉時才關閉的 handle：兩邊都不會碰到已經關掉（可能被別人拿去用）的 handle。
struct Owned(HANDLE);

// 核心物件的 handle 可以在任何執行緒使用
unsafe impl Send for Owned {}
unsafe impl Sync for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// 正在等的倒數：丟掉就取消，背景執行緒立刻結束。
pub struct Alarm(Arc<Owned>);

impl Drop for Alarm {
    fn drop(&mut self) {
        unsafe {
            let _ = SetEvent(self.0.0);
        }
    }
}

impl Alarm {
    /// 等 `ms` 毫秒後在背景執行緒呼叫 `done`；期間被丟掉就不會呼叫。
    pub fn start(ms: u64, done: impl FnOnce() + Send + 'static) -> Option<Alarm> {
        let end = Instant::now() + Duration::from_millis(ms);
        let cancel = Arc::new(Owned(unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.ok()?));
        let timer = Owned(unsafe { CreateWaitableTimerW(None, false, PCWSTR::null()) }.ok()?);
        let theirs = cancel.clone();
        std::thread::Builder::new()
            .stack_size(32 * 1024)
            .spawn(move || {
                if wait_until(end, &theirs, &timer) {
                    done();
                }
            })
            .ok()?;
        Some(Alarm(cancel))
    }
}

/// 等到 `end`。被取消時回傳 false。
fn wait_until(end: Instant, cancel: &Owned, timer: &Owned) -> bool {
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        // 無條件進位，才不會在最後不到 1 毫秒時空轉
        if !wait_once(cancel, timer, left, left.as_millis() as u32 + 1) {
            return false;
        }
    }
}

/// 等到牆上時間過了 `clock`，或（清醒的）時間過了 `timeout_ms`。被取消或失敗時回傳 false。
fn wait_once(cancel: &Owned, timer: &Owned, clock: Duration, timeout_ms: u32) -> bool {
    unsafe {
        let now = GetSystemTimeAsFileTime();
        let due = ((i64::from(now.dwHighDateTime) << 32) | i64::from(now.dwLowDateTime)) + (clock.as_nanos() / 100) as i64;
        // 設定失敗時還有逾時可以靠
        let _ = SetWaitableTimer(timer.0, &due, 0, None, None, false);
        let r = WaitForMultipleObjects(&[cancel.0, timer.0], false, timeout_ms);
        r != WAIT_OBJECT_0 && r != WAIT_FAILED
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    fn handles() -> (Owned, Owned) {
        unsafe {
            (
                Owned(CreateEventW(None, true, false, PCWSTR::null()).unwrap()),
                Owned(CreateWaitableTimerW(None, false, PCWSTR::null()).unwrap()),
            )
        }
    }

    /// 睡眠時逾時不會走，只有牆上時間會：逾時還很久，牆上時間到了就要醒。
    #[test]
    fn wakes_by_clock_even_if_timeout_is_far() {
        let (cancel, timer) = handles();
        let t = Instant::now();
        assert!(wait_once(&cancel, &timer, Duration::from_millis(50), 20_000));
        assert!(t.elapsed() < Duration::from_secs(10));
    }

    /// 系統時間往回調時牆上時間變晚，靠逾時準時。
    #[test]
    fn wakes_by_timeout_even_if_clock_is_far() {
        let (cancel, timer) = handles();
        let t = Instant::now();
        assert!(wait_once(&cancel, &timer, Duration::from_secs(20), 50));
        assert!(t.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn never_early() {
        let (cancel, timer) = handles();
        let end = Instant::now() + Duration::from_millis(80);
        assert!(wait_until(end, &cancel, &timer));
        assert!(Instant::now() >= end);
    }

    #[test]
    fn calls_done_once_and_not_after_cancel() {
        let (tx, rx) = channel();
        let tx2 = tx.clone();
        let kept = Alarm::start(30, move || tx.send("到了").unwrap()).unwrap();
        let dropped = Alarm::start(300, move || tx2.send("不該出現").unwrap()).unwrap();
        drop(dropped);
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Ok("到了"));
        // 取消的那條執行緒結束時丟掉 tx2，通道就斷了：期間沒有任何訊息
        assert!(rx.recv_timeout(Duration::from_secs(10)).is_err());
        drop(kept);
    }
}
