//! 鬧鐘：設定檔 `[module.alarm] times = ["07:30", "13:00"]` 列出每天要響的時間，時間到用停留型即時活動提醒並播放提示音。
//!
//! 效能重點：
//! - 不輪詢。一條背景執行緒用 **waitable timer（絕對時間）** 等到下一個鬧鐘，同時等一個取消事件；
//!   設定改變或模組移除時設定取消事件，執行緒立刻結束。沒有鬧鐘時沒有任何執行緒。
//! - 用絕對時間而不是「再等 N 毫秒」：使用者改系統時間、電腦睡眠醒來，系統都會照牆上時間觸發（睡眠中錯過的會在醒來時觸發）。
//!   不設 `fResume`，不會為了鬧鐘把電腦叫醒。
//! - 面板上的內容只在設定改變、鬧鐘響過時更新，沒有每秒重畫。

pub mod logic;

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ovelo_api::{Align, Canvas, Color, Context, Event, Module, Rect, Size, Table, TextStyle, Waker};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, SYSTEMTIME, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_ASYNC};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{CreateEventW, CreateWaitableTimerW, INFINITE, SetEvent, SetWaitableTimer, WaitForMultipleObjects};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime};
use windows::core::{PCWSTR, w};

use logic::{H, PAD, W};

/// 一天的 FILETIME 單位（100 ns）。
const DAY_100NS: i64 = 86_400 * 10_000_000;
/// 計時器：看得到時，到午夜重新判斷「今天／明天」。
const MIDNIGHT: u8 = 0;

/// 最後一個使用者丟掉時才關閉的 handle。取消事件由兩邊共用：鬧鐘響過之後背景執行緒已經結束，
/// 主執行緒才丟掉 [`Armed`]，如果執行緒自己先關掉 handle，就會去設定一個已經關閉（號碼可能已被別人拿去用）的 handle。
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

/// 排好的鬧鐘：丟掉就設定取消事件，背景執行緒立刻結束。
struct Armed {
    cancel: Arc<Owned>,
}

impl Drop for Armed {
    fn drop(&mut self) {
        unsafe {
            let _ = SetEvent(self.cancel.0);
        }
    }
}

pub struct Alarm {
    /// 排序過的鬧鐘（一天中的第幾分鐘）。
    times: Vec<u16>,
    sound: bool,
    waker: Option<Waker>,
    armed: Option<Armed>,
    /// 背景執行緒在時間到時設為 true。
    fired: Arc<AtomicBool>,
    /// 目前排的是哪一個（第幾分鐘）；響的時候顯示用。
    pending: Option<u16>,
    big: String,
    status: String,
    chips: Vec<String>,
    /// 下一個要響的是第幾個方塊（畫成強調色）。
    next_index: Option<usize>,
    activity: String,
}

impl Default for Alarm {
    fn default() -> Self {
        Self::new()
    }
}

impl Alarm {
    pub fn new() -> Self {
        let mut a = Alarm {
            times: Vec::new(),
            sound: true,
            waker: None,
            armed: None,
            fired: Arc::new(AtomicBool::new(false)),
            pending: None,
            big: String::with_capacity(16),
            status: String::with_capacity(48),
            chips: Vec::new(),
            next_index: None,
            activity: String::with_capacity(48),
        };
        a.refresh_text(None);
        a
    }

    /// 重新排下一個鬧鐘（設定改變、響過之後）。
    fn schedule(&mut self) {
        self.armed = None;
        self.pending = None;
        let now = unsafe { GetLocalTime() };
        let now_sec = u32::from(now.wHour) * 3600 + u32::from(now.wMinute) * 60 + u32::from(now.wSecond);
        let next = logic::next_alarm(&self.times, now_sec);
        self.refresh_text(next);
        let (Some((minute, tomorrow)), Some(waker)) = (next, self.waker) else { return };
        let Some(due) = due_utc(&now, minute, tomorrow) else { return };
        self.armed = arm(due, waker, self.fired.clone());
        if self.armed.is_some() {
            self.pending = Some(minute);
        }
    }

    /// 看得到時重新判斷「今天／明天」：昨晚寫的「明天」，過了午夜就是今天。
    /// 只更新文字，不重排鬧鐘：睡眠中錯過的那一個可能還沒處理。一直開著（副螢幕儀表板）時，午夜再更新一次。
    fn refresh_day(&mut self, cx: &mut dyn Context) {
        let now = unsafe { GetLocalTime() };
        let now_sec = u32::from(now.wHour) * 3600 + u32::from(now.wMinute) * 60 + u32::from(now.wSecond);
        self.refresh_text(logic::next_alarm(&self.times, now_sec));
        if !self.times.is_empty() {
            cx.set_timer(MIDNIGHT, (86_400 - now_sec) * 1000 + 100);
        }
        cx.request_redraw();
    }

    fn refresh_text(&mut self, next: Option<(u16, bool)>) {
        self.big.clear();
        self.status.clear();
        self.next_index = None;
        match next {
            Some((minute, tomorrow)) => {
                logic::write_hhmm(minute, &mut self.big);
                let _ = write!(self.status, "下一個鬧鐘・{}", if tomorrow { "明天" } else { "今天" });
                self.next_index = self.times.iter().position(|&t| t == minute);
            }
            None => {
                self.big.push_str("鬧鐘");
                self.status.push_str("在設定視窗的「模組選項」新增");
            }
        }
    }

    fn ring(&mut self, cx: &mut dyn Context) {
        let Some(minute) = self.pending else { return };
        self.activity.clear();
        // U+FE0E：這是介面圖示，和其他圖示一樣用單色，不用彩色表情符號
        self.activity.push_str("⏰\u{FE0E} 鬧鐘 ");
        logic::write_hhmm(minute, &mut self.activity);
        // 停留到使用者展開面板看過為止，不會錯過
        cx.show_activity(&self.activity, Color::Accent, 0);
        if self.sound {
            play_alarm_sound();
        }
        self.schedule();
        cx.request_redraw();
    }
}

/// 鬧鐘提示音：系統音效配置裡的「鬧鐘 1」（使用者可以在控制台換掉），非同步播放、不擋主執行緒。
fn play_alarm_sound() {
    unsafe {
        let _ = PlaySoundW(w!("Notification.Looping.Alarm"), None, SND_ALIAS | SND_ASYNC);
    }
}

/// 本地時間今天（或明天）的 `minute` 分，換成 UTC FILETIME（SetWaitableTimer 的絕對時間）。
/// 先在本地時間上加一天再換算，夏令時間切換那天也正確。
fn due_utc(now: &SYSTEMTIME, minute: u16, tomorrow: bool) -> Option<i64> {
    unsafe {
        let mut local = SYSTEMTIME { wHour: minute / 60, wMinute: minute % 60, wSecond: 0, wMilliseconds: 0, ..*now };
        if tomorrow {
            let mut ft = FILETIME::default();
            SystemTimeToFileTime(&local, &mut ft).ok()?;
            let t = ft_to_i64(ft) + DAY_100NS;
            let ft = FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
            FileTimeToSystemTime(&ft, &mut local).ok()?;
        }
        let mut utc = SYSTEMTIME::default();
        TzSpecificLocalTimeToSystemTime(None, &local, &mut utc).ok()?;
        let mut ft = FILETIME::default();
        SystemTimeToFileTime(&utc, &mut ft).ok()?;
        Some(ft_to_i64(ft))
    }
}

fn ft_to_i64(ft: FILETIME) -> i64 {
    (i64::from(ft.dwHighDateTime) << 32) | i64::from(ft.dwLowDateTime)
}

/// 建立 waitable timer 設到 `due`（UTC FILETIME，正數＝絕對時間），開一條小執行緒等它或取消事件。
fn arm(due: i64, waker: Waker, fired: Arc<AtomicBool>) -> Option<Armed> {
    unsafe {
        let timer = Owned(CreateWaitableTimerW(None, true, PCWSTR::null()).ok()?);
        let cancel = Arc::new(Owned(CreateEventW(None, true, false, PCWSTR::null()).ok()?));
        SetWaitableTimer(timer.0, &due, 0, None, None, false).ok()?;
        let theirs = cancel.clone();
        std::thread::Builder::new()
            .stack_size(32 * 1024)
            .spawn(move || {
                // 整個搬進來，執行緒結束時才關閉
                let (timer, cancel) = (timer, theirs);
                if WaitForMultipleObjects(&[timer.0, cancel.0], false, INFINITE) == WAIT_OBJECT_0 {
                    fired.store(true, Ordering::Relaxed);
                    waker.wake();
                }
            })
            .ok()?;
        Some(Armed { cancel })
    }
}

impl Module for Alarm {
    fn id(&self) -> &'static str {
        "alarm"
    }

    fn size(&self) -> Size {
        Size { w: W, h: H }
    }

    fn configure(&mut self, table: &Table) -> Result<(), String> {
        let times = logic::parse_times(&table.str_array("times")?.unwrap_or_default())?;
        let sound = table.bool("sound")?.unwrap_or(true);
        self.sound = sound;
        if times != self.times || self.chips.len() != times.len() {
            self.chips = times
                .iter()
                .map(|&t| {
                    let mut s = String::with_capacity(8);
                    logic::write_hhmm(t, &mut s);
                    s
                })
                .collect();
            self.times = times;
            // 第一個事件之前還沒有 waker，等第一個事件再排
            self.schedule();
        }
        Ok(())
    }

    fn event(&mut self, event: Event, cx: &mut dyn Context) {
        if self.waker.is_none() {
            // 第一個事件（啟動時的 Hidden）：拿到 waker 就排鬧鐘，收合時也會響
            self.waker = Some(cx.waker());
            self.schedule();
        }
        match event {
            Event::Shown | Event::Timer(MIDNIGHT) => self.refresh_day(cx),
            Event::Wake if self.fired.swap(false, Ordering::Relaxed) => self.ring(cx),
            _ => {}
        }
    }

    fn tooltip(&self, x: f32, y: f32) -> Option<&str> {
        let n = self.chips.len();
        (0..n).any(|i| logic::chip(i, n).contains(x, y)).then_some("每天響的時間；在設定視窗的「模組選項」修改")
    }

    fn draw(&mut self, c: &mut Canvas) {
        let Size { w, h } = c.size();
        c.fill(Rect::new(0.0, 0.0, w, h), Color::Surface, 14.0);
        let style = if self.next_index.is_some() { TextStyle::Display } else { TextStyle::Title };
        // 沒設時間時下面沒有時間標籤，兩行字往下移到正中間
        let top = if self.chips.is_empty() { 17.0 } else { 0.0 };
        c.text(&self.big, Rect::new(PAD, 4.0 + top, w - 2.0 * PAD, 50.0), style, Color::Text, Align::Center);
        c.text(&self.status, Rect::new(PAD, 50.0 + top, w - 2.0 * PAD, 18.0), TextStyle::Small, Color::TextDim, Align::Center);
        let n = self.chips.len();
        for (i, s) in self.chips.iter().enumerate() {
            let r = logic::chip(i, n);
            let next = self.next_index == Some(i);
            c.fill(r, if next { Color::Accent } else { Color::Background }, r.h / 2.0);
            c.text(s, r, TextStyle::Small, if next { Color::Background } else { Color::Text }, Align::Center);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Cx {
        redraw: bool,
        timer: Option<(u8, u32)>,
    }
    impl Context for Cx {
        fn request_redraw(&mut self) {
            self.redraw = true;
        }
        fn set_timer(&mut self, id: u8, ms: u32) -> bool {
            self.timer = Some((id, ms));
            true
        }
        fn kill_timer(&mut self, _: u8) {}
        fn waker(&self) -> Waker {
            Waker::new(windows::Win32::Foundation::HWND::default(), 0, 0)
        }
        fn show_activity(&mut self, _: &str, _: Color, _: u32) {}
        fn set_badge(&mut self, _: &str) {}
        fn show_rich_activity(&mut self, _: u32, _: ovelo_api::Placement) {}
    }

    /// 昨晚寫的「明天」，隔天打開面板或過了午夜要變成「今天」。
    #[test]
    fn day_label_is_refreshed_when_shown() {
        for event in [Event::Shown, Event::Timer(MIDNIGHT)] {
            let mut cx = Cx::default();
            let mut a = Alarm::new();
            a.waker = Some(cx.waker()); // 已經收過第一個事件
            a.times = vec![0, 1439];
            // 23:59 之前，下一個一定是今天 23:59；最後那一分鐘不測
            let now = unsafe { GetLocalTime() };
            if (now.wHour, now.wMinute) == (23, 59) {
                return;
            }
            a.refresh_text(Some((0, true)));
            assert!(a.status.ends_with("明天"));
            a.event(event, &mut cx);
            assert_eq!((a.big.as_str(), a.status.as_str(), a.next_index), ("23:59", "下一個鬧鐘・今天", Some(1)));
            assert!(cx.redraw && cx.timer.is_some_and(|(id, ms)| id == MIDNIGHT && ms <= 86_400_100));
        }
    }

    #[test]
    fn configure_validates_all_or_nothing() {
        let mut a = Alarm::new();
        let ok = ovelo_api::config::parse("times = [\"13:00\", \"7:30\"]\nsound = false").unwrap();
        a.configure(&ok).unwrap();
        assert_eq!(a.times, vec![450, 780]);
        assert_eq!(a.chips, vec!["07:30", "13:00"]);
        assert!(!a.sound);
        let bad = ovelo_api::config::parse("times = [\"25:00\"]").unwrap();
        assert!(a.configure(&bad).is_err());
        assert_eq!(a.times, vec![450, 780], "錯誤時保留原本的設定");
        let wrong_type = ovelo_api::config::parse("sound = 1").unwrap();
        assert!(a.configure(&wrong_type).is_err());
    }

    #[test]
    fn due_time_is_in_the_future() {
        let now = unsafe { GetLocalTime() };
        let now_utc = ft_to_i64(unsafe { windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() });
        let tomorrow = due_utc(&now, 0, true).unwrap();
        assert!(tomorrow > now_utc && tomorrow - now_utc <= DAY_100NS + 3600 * 10_000_000);
    }

    /// 鬧鐘響過、背景執行緒結束之後，主執行緒才丟掉 Armed：那時取消事件必須還是有效的 handle。
    #[test]
    fn cancel_handle_outlives_the_thread() {
        let waker = Waker::new(windows::Win32::Foundation::HWND::default(), 0, 0);
        let fired = Arc::new(AtomicBool::new(false));
        let past = ft_to_i64(unsafe { windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() }) - 1;
        let armed = arm(past, waker, fired.clone()).unwrap();
        // 執行緒結束時會放掉它那一份
        let start = std::time::Instant::now();
        while Arc::strong_count(&armed.cancel) > 1 {
            assert!(start.elapsed().as_secs() < 10, "執行緒沒有結束");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(fired.load(Ordering::Relaxed));
        assert!(unsafe { SetEvent(armed.cancel.0) }.is_ok());
    }
}
