//! 背景執行緒：聽「最前面的視窗換了」與「鎖定／解鎖」，其他時候停在 `GetMessageW`，不會自己醒來。
//!
//! 切換視窗時，中間會閃過工作列、Alt+Tab 之類的視窗，所以事件之後等 [`SETTLE_MS`] 才看一次最前面是誰；
//! 計時器是一次性的，沒有事件就沒有計時器。

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use ovelo_api::Waker;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::RemoteDesktop::{NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use crate::call::{self, App};
use crate::logic::{Cue, Tracker, Win};

// winuser.h
const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
const WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;
// winuser.h（windows crate 沒有放在 WindowsAndMessaging）
const SESSION_LOCK: usize = 0x7;
const SESSION_UNLOCK: usize = 0x8;

const TIMER: usize = 1;
const SETTLE_MS: u32 = 300;
/// 解鎖的通知可能比「原本的視窗回到最前面」早到，等桌面穩定再看，免得提醒使用者回到眼前的視窗。
const TIMER_UNLOCK: usize = 2;
const UNLOCK_SETTLE_MS: u32 = 2000;

#[derive(Default)]
pub struct State {
    pub tracker: Tracker,
    pub cue: Option<Cue>,
}

#[derive(Default)]
pub struct Shared {
    state: Mutex<State>,
    /// 面板看得到時，清單變了才需要喚醒主執行緒。
    pub visible: AtomicBool,
    /// 0 = 還沒啟動；結束時用來送 WM_QUIT。
    thread: AtomicU32,
}

impl Shared {
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn stop(&self) {
        let id = self.thread.load(Ordering::Acquire);
        if id != 0 {
            unsafe {
                let _ = PostThreadMessageW(id, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
    }
}

thread_local! {
    static WINDOW: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    /// 目前最前面的視窗是哪個程式。關掉後行程可能已經結束，所以先記著。
    static APP: RefCell<Option<(Win, Option<App>)>> = const { RefCell::new(None) };
    static LINK: RefCell<Option<(Arc<Shared>, Waker)>> = const { RefCell::new(None) };
}

pub fn spawn(shared: Arc<Shared>, waker: Waker) -> std::io::Result<()> {
    std::thread::Builder::new().name("ovelo-resume".into()).stack_size(64 * 1024).spawn(move || run(shared, waker))?;
    Ok(())
}

fn run(shared: Arc<Shared>, waker: Waker) {
    unsafe {
        // 先有訊息佇列再公開執行緒編號，stop 的訊息才一定送得到
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        shared.thread.store(GetCurrentThreadId(), Ordering::Release);

        let Ok(instance) = GetModuleHandleW(None) else { return };
        let class = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: instance.into(), lpszClassName: w!("OveloResume"), ..Default::default() };
        RegisterClassW(&class); // 模組重新加入時已經註冊過，失敗沒關係
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("OveloResume"),
            None,
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance.into()),
            None,
        ) else {
            return;
        };
        WINDOW.set(hwnd);
        LINK.set(Some((shared, waker)));
        let session = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION).is_ok();
        let hook = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(on_foreground),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        update();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
        let _ = UnhookWinEvent(hook);
        if session {
            let _ = WTSUnRegisterSessionNotification(hwnd);
        }
        let _ = DestroyWindow(hwnd);
        LINK.set(None);
    }
}

unsafe extern "system" fn on_foreground(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    unsafe {
        SetTimer(Some(WINDOW.get()), TIMER, SETTLE_MS, None);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            unsafe {
                let _ = KillTimer(Some(hwnd), wp.0);
            }
            if wp.0 == TIMER_UNLOCK {
                with(|s, now| s.tracker.unlock(now, front(), alive));
            } else {
                update();
            }
        }
        WM_WTSSESSION_CHANGE if wp.0 == SESSION_LOCK => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_UNLOCK); // 剛解鎖又鎖上：算同一次離開
            }
            with(|s, now| {
                let title = s.tracker.front().map(title);
                s.tracker.lock(now, title);
                None
            });
        }
        WM_WTSSESSION_CHANGE if wp.0 == SESSION_UNLOCK => unsafe {
            SetTimer(Some(hwnd), TIMER_UNLOCK, UNLOCK_SETTLE_MS, None);
        },
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
    LRESULT(0)
}

fn update() {
    with(|s, now| {
        let new = match foreground() {
            Front::Work(win) => Some((win, title(win))),
            // 工作列、開始功能表之類：原本的視窗還在就當作沒離開
            Front::Other if s.tracker.front().is_none_or(alive) => return None,
            Front::Other => None,
        };
        let front = s.tracker.front();
        let old = front.filter(|w| alive(*w)).map(title);
        let call = front.is_some_and(|w| old.is_none() && was_call(w));
        s.tracker.switch(now, new, old, call, alive)
    });
}

/// 剛關掉的視窗是不是通話或會議。
fn was_call(win: Win) -> bool {
    APP.with_borrow(|a| matches!(a, Some((w, Some(app))) if *w == win && call::used_microphone(app)))
}

/// 記住現在最前面的是哪個程式。
fn remember(front: Option<Win>) {
    APP.with_borrow_mut(|a| {
        if a.as_ref().map(|(w, _)| *w) != front {
            *a = front.map(|w| (w, call::app_of(w.pid)));
        }
    });
}

fn with(f: impl FnOnce(&mut State, u64) -> Option<Cue>) {
    LINK.with_borrow(|link| {
        let Some((shared, waker)) = link else { return };
        let mut state = shared.state();
        let cue = f(&mut state, unsafe { GetTickCount64() });
        remember(state.tracker.front());
        let wake = cue.is_some() || shared.visible.load(Ordering::Acquire);
        if cue.is_some() {
            state.cue = cue;
        }
        drop(state);
        if wake {
            waker.wake();
        }
    });
}

// ── 視窗 ────────────────────────────────────────────────

enum Front {
    Work(Win),
    Other,
}

fn front() -> Option<(Win, String)> {
    match foreground() {
        Front::Work(w) => Some((w, title(w))),
        Front::Other => None,
    }
}

/// 最前面的視窗。對話方塊算在它所屬的主視窗上。
fn foreground() -> Front {
    unsafe {
        let hwnd = GetAncestor(GetForegroundWindow(), GA_ROOTOWNER);
        if hwnd.is_invalid() || hwnd == GetShellWindow() || !IsWindowVisible(hwnd).as_bool() {
            return Front::Other;
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if ex & WS_EX_APPWINDOW.0 == 0 && ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 {
            return Front::Other;
        }
        // 自己的對話方塊不算；而且讀自己行程的標題要等主執行緒回應，主執行緒又可能在等這裡的鎖
        let pid = pid(hwnd);
        if pid == GetCurrentProcessId() {
            return Front::Other;
        }
        let mut cloaked = 0u32;
        let ok = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), size_of::<u32>() as u32);
        if (ok.is_ok() && cloaked != 0) || GetWindowTextLengthW(hwnd) == 0 {
            return Front::Other;
        }
        Front::Work(Win { hwnd: hwnd.0 as isize, pid })
    }
}

fn pid(hwnd: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// 視窗還開著（最小化、在別的虛擬桌面都算），而且沒有被別的程式拿去用。
pub fn alive(win: Win) -> bool {
    let hwnd = HWND(win.hwnd as _);
    unsafe { IsWindowVisible(hwnd).as_bool() && pid(hwnd) == win.pid }
}

/// 對別的程式的視窗，系統直接回傳保存的標題，不會等對方回應。
fn title(win: Win) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(HWND(win.hwnd as _), &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// 回到視窗。在使用者點 Ovelo 的當下呼叫，系統才允許切換前景。
/// 回傳視窗是否還在；系統不讓切換時會自己閃工作列按鈕，不當成視窗關掉。
pub fn activate(win: Win) -> bool {
    if !alive(win) {
        return false;
    }
    let hwnd = HWND(win.hwnd as _);
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindowAsync(hwnd, SW_RESTORE);
        }
        // 有對話方塊開著時，要切到對話方塊才能操作
        let popup = GetLastActivePopup(hwnd);
        let _ = SetForegroundWindow(if IsWindowVisible(popup).as_bool() { popup } else { hwnd });
    }
    true
}

pub fn now() -> u64 {
    unsafe { GetTickCount64() }
}
