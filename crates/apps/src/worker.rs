//! 背景執行緒：接收 Shell hook 通知，並在展開時讀取視窗圖示。
//!
//! - 用一個看不見的視窗 `RegisterShellHookWindow`。Explorer 只在「工作列層級」的事件通知它：
//!   程式視窗開啟、關閉、切到前景、標題改變。系統閒置時完全不會喚醒（為什麼不用 SetWinEventHook 見 docs/decisions.md）。
//! - 面板收起時只把 `dirty` 設起來，不喚醒主執行緒；展開時主執行緒看到 dirty 才重新列舉。
//! - 圖示：`WM_GETICON` 要等對方程式回應，放在這裡用 `SendMessageTimeout`，程式沒回應也不會卡住 Ovelo。
//!   取得的 HICON 用 WIC 轉成 premultiplied BGRA，只把像素交給主執行緒。

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use ovelo_api::Waker;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory, IWICPalette,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
};
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DispatchMessageW, GCLP_HICON, GetClassLongPtrW, GetClassNameW,
    GetMessageW, GetWindowThreadProcessId, HICON, ICON_BIG, ICON_SMALL2, MSG, PostThreadMessageW, RegisterClassW,
    RegisterShellHookWindow, RegisterWindowMessageW, SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, WM_APP,
    WM_GETICON, WM_QUIT, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{PWSTR, w};

/// 圖示最大邊長（像素）。圖示畫成 28 DIP，200% 縮放時約 56 px。
const ICON_MAX_PX: u32 = 64;
/// 等對方程式回應 WM_GETICON 的上限。
const ICON_TIMEOUT_MS: u32 = 100;
const WM_LOAD_ICONS: u32 = WM_APP + 1;

// Shell hook 的通知種類（winuser.h）。高位元 0x8000 是「Rude」變體，先遮掉。
const HSHELL_WINDOWCREATED: usize = 1;
const HSHELL_WINDOWDESTROYED: usize = 2;
const HSHELL_WINDOWACTIVATED: usize = 4;
const HSHELL_REDRAW: usize = 6;
const HSHELL_WINDOWREPLACED: usize = 13;

pub struct Icon {
    pub hwnd: isize,
    pub size: u32,
    /// None：拿不到圖示（例如商店 App），用通用圖示。
    pub pixels: Option<Vec<u8>>,
}

#[derive(Default)]
pub struct Shared {
    /// 視窗清單或前景視窗可能變了，下次顯示要重新列舉。
    pub dirty: AtomicBool,
    /// 面板展開中：有變動時要喚醒主執行緒。
    pub visible: AtomicBool,
    pub requests: Mutex<Vec<isize>>,
    pub icons: Mutex<Vec<Icon>>,
    thread_id: AtomicU32,
}

impl Shared {
    /// 請背景執行緒讀這些視窗的圖示（讀完會喚醒主執行緒）。
    pub fn request_icons(&self, hwnds: &[isize]) {
        if hwnds.is_empty() {
            return;
        }
        if let Ok(mut r) = self.requests.lock() {
            r.extend_from_slice(hwnds);
        }
        let tid = self.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_LOAD_ICONS, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn stop(&self) {
        let tid = self.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
    }
}

struct Hook {
    shared: Arc<Shared>,
    waker: Waker,
    msg: u32,
}

thread_local! {
    static HOOK: std::cell::OnceCell<Hook> = const { std::cell::OnceCell::new() };
}

pub fn spawn(shared: Arc<Shared>, waker: Waker) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("ovelo-apps".into())
        // WIC 轉換比一般工作深一些；堆疊是保留位址，實際用到才配置
        .stack_size(256 * 1024)
        .spawn(move || run(shared, waker))
        .map(|_| ())
}

fn run(shared: Arc<Shared>, waker: Waker) {
    unsafe {
        // WIC 需要 COM；核心已經讓 MTA 常駐（見 docs/modules.md），不需要 CoUninitialize
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(module) = GetModuleHandleW(None) else { return };
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: module.into(),
            lpszClassName: w!("OveloAppsShellHook"),
            ..Default::default()
        };
        RegisterClassW(&class);
        // 不能用 message-only 視窗：Shell hook 只通知頂層視窗。WS_POPUP + 工具視窗、從不顯示，不會出現在任何清單裡
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("OveloAppsShellHook"),
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(module.into()),
            None,
        ) else {
            return;
        };
        let msg = RegisterWindowMessageW(w!("SHELLHOOK"));
        HOOK.with(|h| {
            let _ = h.set(Hook { shared: shared.clone(), waker, msg });
        });
        if !RegisterShellHookWindow(hwnd).as_bool() {
            return;
        }
        shared.thread_id.store(GetCurrentThreadId(), Ordering::Release);
        // 面板開著時加入這個模組：圖示的請求可能比這條執行緒早到，那時還沒有地方可以通知
        if shared.requests.lock().is_ok_and(|r| !r.is_empty()) {
            let _ = PostThreadMessageW(GetCurrentThreadId(), WM_LOAD_ICONS, WPARAM(0), LPARAM(0));
        }

        // WIC 第一次讀圖示時才建立：載入 windowscodecs 約佔數 MB，從沒展開過就不必付這個成本
        let mut wic: Option<IWICImagingFactory> = None;
        let mut batch = Vec::new();
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            if m.hwnd.is_invalid() && m.message == WM_LOAD_ICONS {
                if let Ok(mut r) = shared.requests.lock() {
                    std::mem::swap(&mut *r, &mut batch);
                }
                if wic.is_none() {
                    wic = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok();
                }
                let loaded: Vec<Icon> = batch.drain(..).map(|h| load_icon(wic.as_ref(), h)).collect();
                if !loaded.is_empty() {
                    if let Ok(mut out) = shared.icons.lock() {
                        out.extend(loaded);
                    }
                    waker.wake();
                }
                continue;
            }
            DispatchMessageW(&m);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let handled = HOOK.with(|h| {
        let Some(h) = h.get() else { return false };
        if msg != h.msg {
            return false;
        }
        if matches!(
            wp.0 & 0x7FFF,
            HSHELL_WINDOWCREATED | HSHELL_WINDOWDESTROYED | HSHELL_WINDOWACTIVATED | HSHELL_REDRAW | HSHELL_WINDOWREPLACED
        ) {
            h.shared.dirty.store(true, Ordering::Release);
            // 收起時只記 dirty，不喚醒主執行緒
            if h.shared.visible.load(Ordering::Acquire) {
                h.waker.wake();
            }
        }
        true
    });
    if handled { LRESULT(0) } else { unsafe { DefWindowProcW(hwnd, msg, wp, lp) } }
}

fn is_store_app_frame(hwnd: HWND) -> bool {
    let mut buf = [0u16; 32];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) }.max(0) as usize;
    buf[..n] == *"ApplicationFrameWindow".encode_utf16().collect::<Vec<_>>()
}

fn load_icon(wic: Option<&IWICImagingFactory>, hwnd: isize) -> Icon {
    let h = HWND(hwnd as _);
    let mut icon = Icon { hwnd, size: 0, pixels: None };
    let Some(wic) = wic else { return icon };
    // 商店 App 的外框視窗沒有自己的圖示，退回 ApplicationFrameHost.exe 的圖示會誤導，直接用通用圖示
    if is_store_app_frame(h) {
        return icon;
    }
    unsafe {
        // 1. 視窗自己的圖示（不屬於我們，不能 DestroyIcon）
        for kind in [ICON_BIG, ICON_SMALL2] {
            let mut r = 0usize;
            let ok = SendMessageTimeoutW(
                h,
                WM_GETICON,
                WPARAM(kind as usize),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                ICON_TIMEOUT_MS,
                Some(&mut r),
            );
            if ok.0 != 0 && r != 0 && convert(wic, HICON(r as _), &mut icon) {
                return icon;
            }
        }
        // 2. 視窗類別的圖示
        let r = GetClassLongPtrW(h, GCLP_HICON);
        if r != 0 && convert(wic, HICON(r as _), &mut icon) {
            return icon;
        }
        // 3. 程式執行檔的圖示（這個是我們建立的，用完要 DestroyIcon）
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            let mut path = [0u16; 1024];
            let mut len = path.len() as u32;
            let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut len);
            let _ = CloseHandle(process);
            if ok.is_ok() {
                let mut info = SHFILEINFOW::default();
                let found = SHGetFileInfoW(
                    windows::core::PCWSTR(path.as_ptr()),
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    Some(&mut info),
                    size_of::<SHFILEINFOW>() as u32,
                    SHGFI_ICON | SHGFI_LARGEICON,
                );
                if found != 0 && !info.hIcon.is_invalid() {
                    convert(wic, info.hIcon, &mut icon);
                    let _ = DestroyIcon(info.hIcon);
                }
            }
        }
    }
    icon
}

/// HICON → WIC → 最大 ICON_MAX_PX 的 premultiplied BGRA。
fn convert(wic: &IWICImagingFactory, hicon: HICON, out: &mut Icon) -> bool {
    unsafe {
        let Ok(bitmap) = wic.CreateBitmapFromHICON(hicon) else { return false };
        let (mut w, mut h) = (0, 0);
        if bitmap.GetSize(&mut w, &mut h).is_err() || w == 0 || h == 0 {
            return false;
        }
        let side = w.max(h).min(ICON_MAX_PX);
        let Ok(scaler) = wic.CreateBitmapScaler() else { return false };
        if scaler.Initialize(&bitmap, side, side, WICBitmapInterpolationModeFant).is_err() {
            return false;
        }
        let Ok(converter) = wic.CreateFormatConverter() else { return false };
        if converter
            .Initialize(
                &scaler,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None::<&IWICPalette>,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .is_err()
        {
            return false;
        }
        let mut pixels = vec![0u8; (side * side * 4) as usize];
        if converter.CopyPixels(std::ptr::null(), side * 4, &mut pixels).is_err() {
            return false;
        }
        out.size = side;
        out.pixels = Some(pixels);
        true
    }
}
