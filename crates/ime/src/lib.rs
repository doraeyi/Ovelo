//! 輸入法中／英指示：在收合膠囊右側顯示前景程式目前是「中」還是「英」，
//! 讓使用者把工作列設成自動隱藏後，仍然知道注音現在打的是中文還是英文。
//!
//! 怎麼讀（實測見 docs/decisions.md「輸入法中／英指示」）：
//! 前景視窗的焦點視窗 → `ImmGetDefaultIMEWnd` → `SendMessageTimeoutW(WM_IME_CONTROL, …)`。
//!
//! 效能重點：
//! - **事件驅動。** 背景執行緒用 `SetWinEventHook` 只聽「切換前景程式」與「焦點改變」，
//!   沒事件時 `GetMessageW` 完全睡著。按 Shift 切中英時系統沒有事件可接，
//!   所以那種切換要等下一次切換程式或換輸入框才會更新（已知限制，使用者同意）。
//! - **不阻塞主執行緒。** 讀取要對別的程式送訊息（最多等 200 ms），一律在背景執行緒做；
//!   結果只有改變時才喚醒主執行緒。
//! - **合併連續事件。** 切換程式時會連續來好幾個事件，而且焦點剛切過去時常讀到暫時的錯誤值，
//!   所以收到事件後等事件停 60 ms（最多 300 ms）才讀一次。這只在事件之後短暫等待，不是輪詢。

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use ovelo_api::{Align, Canvas, Color, Context, Event, Module, Rect, Size, Table, TextStyle, Waker};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::Ime::ImmGetDefaultIMEWnd;
use windows::Win32::UI::WindowsAndMessaging::*;

// winuser.h
const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
const EVENT_OBJECT_FOCUS: u32 = 0x8005;
const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
const WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;
// imm.h
const WM_IME_CONTROL: u32 = 0x0283;
const IMC_GETCONVERSIONMODE: usize = 0x0001;
const IMC_GETOPENSTATUS: usize = 0x0005;
const IME_CMODE_NATIVE: usize = 0x0001;

/// 對別的程式送訊息最多等多久。對方忙碌時寧可這次讀不到（保留舊值），也不要卡住。
const READ_TIMEOUT_MS: u32 = 200;
/// 事件停多久才讀。
const SETTLE: Duration = Duration::from_millis(60);
/// 事件一直來時，最晚多久要讀一次。
const SETTLE_MAX: Duration = Duration::from_millis(300);

/// 輸入法模式。用 u8 存在 AtomicU8 裡在執行緒間傳遞。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Mode {
    Unknown = 0,
    Chinese = 1,
    English = 2,
}

impl Mode {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Mode::Chinese,
            2 => Mode::English,
            _ => Mode::Unknown,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Mode::Chinese => "中",
            Mode::English => "英",
            Mode::Unknown => "",
        }
    }
}

/// 從 `IMC_GETOPENSTATUS`、`IMC_GETCONVERSIONMODE` 的結果判斷模式（`None` 代表那次讀取失敗或逾時）。
/// 回傳 `None` 表示讀不出結論，呼叫端應保留舊值。
fn classify(open: Option<usize>, conv: Option<usize>) -> Option<Mode> {
    match (open, conv) {
        (Some(0), _) => Some(Mode::English),
        (Some(_), Some(c)) if c & IME_CMODE_NATIVE != 0 => Some(Mode::Chinese),
        (Some(_), Some(_)) => Some(Mode::English),
        _ => None,
    }
}

/// 讀前景程式焦點視窗的輸入法模式。會對別的程式送訊息，只能在背景執行緒呼叫。
fn read_mode() -> Option<Mode> {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return None;
        }
        let tid = GetWindowThreadProcessId(fg, None);
        let mut gti = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        // 一定要讀焦點視窗：頂層視窗常回報「輸入法關閉」，裡面的編輯框才是真的狀態
        if GetGUIThreadInfo(tid, &mut gti).is_err() || gti.hwndFocus.0.is_null() {
            return None;
        }
        let ime = ImmGetDefaultIMEWnd(gti.hwndFocus);
        if ime.0.is_null() {
            return None;
        }
        let ask = |what: usize| {
            let mut out = 0usize;
            let ok = SendMessageTimeoutW(
                ime,
                WM_IME_CONTROL,
                WPARAM(what),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                READ_TIMEOUT_MS,
                Some(&mut out),
            );
            (ok.0 != 0).then_some(out)
        };
        let open = ask(IMC_GETOPENSTATUS);
        let conv = if open == Some(0) { None } else { ask(IMC_GETCONVERSIONMODE) };
        classify(open, conv)
    }
}

thread_local! {
    /// hook 回呼（在背景執行緒的訊息迴圈裡被呼叫）用來告訴迴圈「有事件，稍後要讀」。
    static PENDING: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "system" fn on_win_event(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    PENDING.with(|p| p.set(true));
}

/// 背景執行緒：掛 hook、等事件、讀取，只在結果改變時喚醒主執行緒。收到 WM_QUIT 結束。
fn watch(shared: Arc<AtomicU8>, thread_id: Arc<AtomicU32>, waker: Waker) {
    unsafe {
        // 先建立訊息佇列再公開執行緒 id，Drop 時的 PostThreadMessage 才一定送得到
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        thread_id.store(GetCurrentThreadId(), Ordering::Release);

        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let hooks = [
            SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_win_event), 0, 0, flags),
            SetWinEventHook(EVENT_OBJECT_FOCUS, EVENT_OBJECT_FOCUS, None, Some(on_win_event), 0, 0, flags),
        ];

        let publish = |m: Option<Mode>| {
            if let Some(m) = m
                && shared.swap(m as u8, Ordering::AcqRel) != m as u8
            {
                waker.wake();
            }
        };
        publish(read_mode());

        // 第一個還沒處理的事件是什麼時候來的
        let mut since: Option<Instant> = None;
        'outer: loop {
            if PENDING.with(|p| p.replace(false)) {
                since.get_or_insert_with(Instant::now);
            }
            let Some(t) = since else {
                // 沒有待處理的事件：一直睡到下一則訊息（hook 事件也是訊息）
                if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    break;
                }
                DispatchMessageW(&msg);
                continue;
            };
            // 有事件：等事件停下來（最多 SETTLE_MAX）再讀一次
            let wait = SETTLE.min(SETTLE_MAX.saturating_sub(t.elapsed()));
            MsgWaitForMultipleObjects(None, false, wait.as_millis() as u32, QS_ALLINPUT);
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    break 'outer;
                }
                DispatchMessageW(&msg);
            }
            if PENDING.with(|p| p.replace(false)) && t.elapsed() < SETTLE_MAX {
                continue; // 還有新事件，繼續等
            }
            since = None;
            publish(read_mode());
        }
        for h in hooks {
            let _ = UnhookWinEvent(h);
        }
    }
}

pub struct Ime {
    /// 是否在收合膠囊上顯示。
    badge: bool,
    /// 背景執行緒寫入的最新模式。
    shared: Arc<AtomicU8>,
    /// 背景執行緒的 id（0 = 還沒啟動），結束時用來送 WM_QUIT。
    thread_id: Arc<AtomicU32>,
    started: bool,
    /// 改設定時用來叫醒自己，讓標記馬上更新。
    waker: Option<Waker>,
    mode: Mode,
}

impl Default for Ime {
    fn default() -> Self {
        Self::new()
    }
}

impl Ime {
    pub fn new() -> Self {
        Ime {
            badge: true,
            shared: Arc::new(AtomicU8::new(Mode::Unknown as u8)),
            thread_id: Arc::new(AtomicU32::new(0)),
            started: false,
            waker: None,
            mode: Mode::Unknown,
        }
    }

    fn start(&mut self, cx: &mut dyn Context) {
        if self.started {
            return;
        }
        self.started = true;
        self.waker = Some(cx.waker());
        let (shared, tid, waker) = (self.shared.clone(), self.thread_id.clone(), cx.waker());
        let _ = std::thread::Builder::new()
            .name("ovelo-ime".into())
            .stack_size(64 * 1024)
            .spawn(move || watch(shared, tid, waker));
    }

    fn apply(&self, cx: &mut dyn Context) {
        cx.set_badge(if self.badge { self.mode.label() } else { "" });
    }
}

impl Drop for Ime {
    fn drop(&mut self) {
        let tid = self.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
    }
}

impl Module for Ime {
    fn id(&self) -> &'static str {
        "ime"
    }

    fn size(&self) -> Size {
        Size { w: 96.0, h: 84.0 }
    }

    fn configure(&mut self, table: &Table) -> Result<(), String> {
        let badge = table.bool("badge")?.unwrap_or(true);
        if badge != self.badge {
            self.badge = badge;
            // 這裡不能改標記：醒來時再套用
            if let Some(w) = self.waker {
                w.wake();
            }
        }
        Ok(())
    }

    fn event(&mut self, event: Event, cx: &mut dyn Context) {
        match event {
            // 第一個事件（啟動時是 Hidden）就開始監聽；設定改了也在這裡重新套用到標記
            Event::Hidden | Event::Shown => {
                self.start(cx);
                self.apply(cx);
            }
            Event::Wake => {
                self.mode = Mode::from_u8(self.shared.load(Ordering::Acquire));
                self.apply(cx);
                cx.request_redraw();
            }
            _ => {}
        }
    }

    fn draw(&mut self, c: &mut Canvas) {
        let Size { w, h } = c.size();
        c.fill(Rect::new(0.0, 0.0, w, h), Color::Surface, 14.0);
        let label = match self.mode {
            Mode::Unknown => "—",
            m => m.label(),
        };
        c.text(label, Rect::new(0.0, 8.0, w, 48.0), TextStyle::Display, Color::Text, Align::Center);
        c.text("輸入法", Rect::new(0.0, 56.0, w, 20.0), TextStyle::Small, Color::TextDim, Align::Center);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_modes() {
        assert_eq!(classify(Some(0), None), Some(Mode::English), "輸入法關閉＝英");
        assert_eq!(classify(Some(1), Some(0x1)), Some(Mode::Chinese));
        assert_eq!(classify(Some(1), Some(0x9)), Some(Mode::Chinese), "其他位元不影響");
        assert_eq!(classify(Some(1), Some(0x0)), Some(Mode::English));
        assert_eq!(classify(None, None), None, "逾時保留舊值");
        assert_eq!(classify(Some(1), None), None);
    }

    #[test]
    fn mode_round_trips_through_u8() {
        for m in [Mode::Unknown, Mode::Chinese, Mode::English] {
            assert_eq!(Mode::from_u8(m as u8), m);
        }
    }

    #[test]
    fn configure_rejects_bad_types_and_keeps_old_values() {
        let mut ime = Ime::new();
        ime.configure(&ovelo_api::config::parse("badge = false").unwrap()).unwrap();
        assert!(!ime.badge);
        assert!(ime.configure(&ovelo_api::config::parse("badge = \"yes\"").unwrap()).is_err());
        assert!(!ime.badge, "設定有錯時不應套用");
    }
}
