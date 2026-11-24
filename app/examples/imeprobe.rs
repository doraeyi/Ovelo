//! 原型：跨程式讀取前景程式的輸入法中／英模式，並驗證有沒有事件可接（不輪詢）。
//!
//! 用法：
//!   cargo run --release --example imeprobe -- watch <秒數>
//!       掛 WinEvent hook，只在事件發生時讀一次狀態並印出；結束時印出本行程 CPU 時間。
//!   cargo run --release --example imeprobe -- toggle <視窗標題片段>
//!       把該視窗叫到前景，讀狀態 → 模擬按一次 Shift → 讀狀態，同時記錄期間收到的事件。
//!   參數最後加 `noime` 會先呼叫 ImmDisableIME(u32::MAX)，模擬 Ovelo 本體的環境。

use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::Ime::{ImmDisableIME, ImmGetDefaultIMEWnd};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PWSTR};

// winuser.h：windows crate 要開 Win32_UI_Accessibility 才有，原型直接宣告。
const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
const EVENT_OBJECT_FOCUS: u32 = 0x8005;
const EVENT_OBJECT_IME_SHOW: u32 = 0x8027;
const EVENT_OBJECT_IME_HIDE: u32 = 0x8028;
const EVENT_OBJECT_IME_CHANGE: u32 = 0x8029;
const WINEVENT_OUTOFCONTEXT: u32 = 0;
const WINEVENT_SKIPOWNPROCESS: u32 = 2;
// imm.h
const WM_IME_CONTROL: u32 = 0x0283;
const IMC_GETCONVERSIONMODE: usize = 0x0001;
const IMC_GETOPENSTATUS: usize = 0x0005;
const IME_CMODE_NATIVE: usize = 0x0001;

type WinEventProc = unsafe extern "system" fn(isize, u32, HWND, i32, i32, u32, u32);
#[link(name = "user32")]
unsafe extern "system" {
    fn SetWinEventHook(min: u32, max: u32, hmod: isize, f: WinEventProc, pid: u32, tid: u32, flags: u32) -> isize;
    fn UnhookWinEvent(h: isize) -> BOOL;
}

static mut T0: Option<Instant> = None;

fn ms() -> u128 {
    unsafe { (*std::ptr::addr_of!(T0)).unwrap().elapsed().as_millis() }
}

fn event_name(e: u32) -> &'static str {
    match e {
        EVENT_SYSTEM_FOREGROUND => "FOREGROUND",
        EVENT_OBJECT_FOCUS => "FOCUS",
        EVENT_OBJECT_IME_SHOW => "IME_SHOW",
        EVENT_OBJECT_IME_HIDE => "IME_HIDE",
        EVENT_OBJECT_IME_CHANGE => "IME_CHANGE",
        _ => "?",
    }
}

fn exe_of(pid: u32) -> String {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return "?".into() };
        let mut buf = [0u16; 260];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(h);
        if !ok { return "?".into(); }
        let s = String::from_utf16_lossy(&buf[..n as usize]);
        s.rsplit('\\').next().unwrap_or("?").to_string()
    }
}

fn class_of(h: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n as usize])
}

/// 讀前景程式目前焦點視窗的輸入法狀態。回傳一行描述。
fn read_state() -> String {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() { return "（沒有前景視窗）".into(); }
        let mut pid = 0;
        let tid = GetWindowThreadProcessId(fg, Some(&mut pid));
        let mut gti = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        let target = if GetGUIThreadInfo(tid, &mut gti).is_ok() && !gti.hwndFocus.0.is_null() { gti.hwndFocus } else { fg };
        let hkl = GetKeyboardLayout(tid).0 as usize & 0xffff;
        let ime = ImmGetDefaultIMEWnd(target);
        let (open, conv) = if ime.0.is_null() {
            (None, None)
        } else {
            let mut r1 = 0usize;
            let mut r2 = 0usize;
            let a = SendMessageTimeoutW(ime, WM_IME_CONTROL, WPARAM(IMC_GETOPENSTATUS), LPARAM(0), SMTO_ABORTIFHUNG, 200, Some(&mut r1));
            let b = SendMessageTimeoutW(ime, WM_IME_CONTROL, WPARAM(IMC_GETCONVERSIONMODE), LPARAM(0), SMTO_ABORTIFHUNG, 200, Some(&mut r2));
            ((a.0 != 0).then_some(r1), (b.0 != 0).then_some(r2))
        };
        let verdict = match (open, conv) {
            (Some(0), _) => "英（輸入法關閉）",
            (Some(_), Some(c)) if c & IME_CMODE_NATIVE != 0 => "中",
            (Some(_), Some(_)) => "英",
            _ => "讀不到",
        };
        format!(
            "{verdict:<8} exe={} class={} lang={hkl:04x} open={open:?} conv={:?}",
            exe_of(pid),
            class_of(target),
            conv.map(|c| format!("{c:#x}"))
        )
    }
}

unsafe extern "system" fn on_event(_h: isize, ev: u32, _hwnd: HWND, _obj: i32, _child: i32, _tid: u32, _t: u32) {
    println!("[{:>6} ms] {:<10} {}", ms(), event_name(ev), read_state());
}

fn pump_for(d: Duration) {
    let end = Instant::now() + d;
    unsafe {
        let mut msg = MSG::default();
        while Instant::now() < end {
            let left = (end - Instant::now()).as_millis() as u32;
            // 用 MsgWaitForMultipleObjects 等訊息，沒事件時執行緒完全睡著。
            MsgWaitForMultipleObjects(None, false, left.max(1), QS_ALLINPUT);
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        }
    }
}

fn cpu_ms() -> u64 {
    unsafe {
        let (mut a, mut b, mut k, mut u) = Default::default();
        let _ = GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u);
        let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
        (t(k) + t(u)) / 10_000
    }
}

fn find_window(needle: &str) -> Option<HWND> {
    struct Ctx { needle: String, found: Option<HWND> }
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(l.0 as *mut Ctx) };
        let mut buf = [0u16; 256];
        let n = unsafe { GetWindowTextW(h, &mut buf) };
        let title = String::from_utf16_lossy(&buf[..n as usize]);
        if unsafe { IsWindowVisible(h) }.as_bool() && title.to_lowercase().contains(&ctx.needle) {
            ctx.found = Some(h);
            return FALSE;
        }
        TRUE
    }
    let mut ctx = Ctx { needle: needle.to_lowercase(), found: None };
    unsafe { let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut _ as isize)); }
    ctx.found
}

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) } as u16, dwFlags: KEYEVENTF_SCANCODE | if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() } },
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    unsafe { T0 = Some(Instant::now()); }
    if args.iter().any(|a| a == "noime") {
        unsafe { let _ = ImmDisableIME(u32::MAX); }
        println!("已呼叫 ImmDisableIME(u32::MAX)");
    }
    let hooks = unsafe {
        [
            SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, 0, on_event, 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS),
            SetWinEventHook(EVENT_OBJECT_FOCUS, EVENT_OBJECT_FOCUS, 0, on_event, 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS),
            SetWinEventHook(EVENT_OBJECT_IME_SHOW, EVENT_OBJECT_IME_CHANGE, 0, on_event, 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS),
        ]
    };
    println!("hooks={hooks:?}");
    let cpu0 = cpu_ms();
    match args.first().map(String::as_str) {
        Some("toggle") => {
            let needle = args.get(1).expect("toggle 需要視窗標題片段");
            let Some(h) = find_window(needle) else { println!("找不到視窗：{needle}"); return };
            unsafe {
                // 先送一個 Alt，取得 SetForegroundWindow 的權限。
                SendInput(&[key(VK_MENU, false), key(VK_MENU, true)], size_of::<INPUT>() as i32);
                let _ = SetForegroundWindow(h);
            }
            pump_for(Duration::from_millis(600));
            println!("--- 切換前：{}", read_state());
            for i in 1..=2 {
                unsafe { SendInput(&[key(VK_SHIFT, false), key(VK_SHIFT, true)], size_of::<INPUT>() as i32); }
                pump_for(Duration::from_millis(500));
                println!("--- 按 Shift 第 {i} 次後：{}", read_state());
            }
        }
        _ => {
            let secs: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(30);
            println!("監看 {secs} 秒…（{}）", read_state());
            pump_for(Duration::from_secs(secs));
        }
    }
    println!("本行程 CPU 時間（hook 期間）：{} ms", cpu_ms() - cpu0);
    unsafe { for h in hooks { let _ = UnhookWinEvent(h); } }
}
