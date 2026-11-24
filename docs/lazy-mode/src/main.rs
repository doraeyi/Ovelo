//! 偷懶模式原型：用 DWM 縮圖把「正在播放媒體的視窗」顯示在一個 Ovelo 風格的視窗裡。
//!
//! 用法：
//!   thumbprobe list                     列出目前媒體與可對應的視窗
//!   thumbprobe show <variant> <秒數>    顯示縮圖並在結束時印出本行程 CPU 時間
//!     variant: plain（DComp 圓角裁切、縮圖鋪滿）、rgn（再加 SetWindowRgn 圓角）、inset（縮圖內縮）

use std::ffi::c_void;

use windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager as Manager;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const W: i32 = 520;
const H: i32 = 300;
const RADIUS: f32 = 28.0;

struct Candidate {
    hwnd: HWND,
    title: String,
    exe: String,
    iconic: bool,
    cloaked: bool,
}

fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn exe_of(hwnd: HWND) -> String {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit('\\').next().unwrap_or_default().to_owned()
    }
}

fn cloaked(hwnd: HWND) -> bool {
    let mut v: u32 = 0;
    unsafe {
        DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut v as *mut u32 as *mut c_void, 4).is_ok() && v != 0
    }
}

unsafe extern "system" fn enum_cb(hwnd: HWND, lp: LPARAM) -> BOOL {
    let list = unsafe { &mut *(lp.0 as *mut Vec<Candidate>) };
    if unsafe { IsWindowVisible(hwnd) }.as_bool() {
        let title = window_title(hwnd);
        if !title.is_empty() {
            list.push(Candidate {
                hwnd,
                exe: exe_of(hwnd),
                iconic: unsafe { IsIconic(hwnd) }.as_bool(),
                cloaked: cloaked(hwnd),
                title,
            });
        }
    }
    TRUE
}

fn windows_list() -> Vec<Candidate> {
    let mut list = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut list as *mut _ as isize));
    }
    list
}

/// (標題, AUMID)
fn current_media() -> Option<(String, String)> {
    let m = Manager::RequestAsync().ok()?.join().ok()?;
    let s = m.GetCurrentSession().ok()?;
    let aumid = s.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default();
    let p = s.TryGetMediaPropertiesAsync().ok()?.join().ok()?;
    Some((p.Title().ok()?.to_string(), aumid))
}

fn find_source() -> Option<Candidate> {
    let (title, aumid) = current_media()?;
    println!("媒體：{title}  AUMID={aumid}");
    windows_list().into_iter().find(|c| c.title.contains(&title))
}

fn cpu_ms() -> f64 {
    let (mut a, mut b, mut k, mut u) = Default::default();
    unsafe {
        let _ = GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u);
    }
    let t = |f: FILETIME| ((u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime)) as f64 / 10_000.0;
    t(k) + t(u)
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_TIMER => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}


fn main() -> Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("list") => {
            match current_media() {
                Some((t, a)) => println!("媒體：{t}  AUMID={a}"),
                None => println!("沒有媒體工作階段"),
            }
            let media = current_media().map(|m| m.0).unwrap_or_default();
            for c in windows_list() {
                let hit = !media.is_empty() && c.title.contains(&media);
                let e = c.exe.to_lowercase();
                if hit || e.contains("chrome") || e.contains("msedge") || e.contains("claude") {
                    println!(
                        "{} {:?} exe={} iconic={} cloaked={} title={}",
                        if hit { "★" } else { " " },
                        c.hwnd.0,
                        c.exe,
                        c.iconic,
                        c.cloaked,
                        c.title
                    );
                }
            }
            Ok(())
        }
        Some("show") => {
            let variant = args.get(2).cloned().unwrap_or_else(|| "plain".into());
            let secs: u32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(10);
            let forced = args.get(4).and_then(|h| isize::from_str_radix(h.trim_start_matches("0x"), 16).ok());
            let src = match forced {
                Some(h) => {
                    let hwnd = HWND(h as *mut c_void);
                    Some(Candidate { hwnd, title: window_title(hwnd), exe: exe_of(hwnd), iconic: unsafe { IsIconic(hwnd) }.as_bool(), cloaked: cloaked(hwnd) })
                }
                None => find_source(),
            };
            let Some(src) = src else {
                println!("找不到對應的視窗（偷懶模式不可用）");
                return Ok(());
            };
            println!("來源：{:?} {} iconic={} cloaked={}", src.hwnd.0, src.title, src.iconic, src.cloaked);
            show(src.hwnd, &variant, secs)
        }
        _ => {
            println!("用法：thumbprobe list | show <plain|rgn|inset> <秒數>");
            Ok(())
        }
    }
}

fn show(src: HWND, variant: &str, secs: u32) -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = w!("ThumbProbe");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: instance.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        let sx = GetSystemMetrics(SM_CXSCREEN);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
            class,
            w!("thumbprobe"),
            WS_POPUP,
            (sx - W) / 2,
            8,
            W,
            H,
            None,
            None,
            Some(instance.into()),
            None,
        )?;

        // DirectComposition：深色圓角底（模擬膠囊）
        let mut d3d = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut d3d),
            None,
            None,
        )?;
        let d3d = d3d.unwrap();
        let dxgi: IDXGIDevice = d3d.cast()?;
        let f: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let d2d = f.CreateDevice(&dxgi)?;
        let dcomp: IDCompositionDesktopDevice = DCompositionCreateDevice2(&d2d)?;
        let target = dcomp.CreateTargetForHwnd(hwnd, true)?;
        let root = dcomp.CreateVisual()?;
        let surface = dcomp.CreateSurface(W as u32, H as u32, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED)?;
        let mut off = POINT::default();
        let dc: ID2D1DeviceContext = surface.BeginDraw(None, &mut off)?;
        dc.Clear(Some(&D2D1_COLOR_F { r: 0.055, g: 0.055, b: 0.07, a: 1.0 }));
        surface.EndDraw()?;
        root.SetContent(&surface)?;
        let clip = dcomp.CreateRectangleClip()?;
        clip.SetLeft2(0.0)?;
        clip.SetTop2(0.0)?;
        clip.SetRight2(W as f32)?;
        clip.SetBottom2(H as f32)?;
        clip.SetTopLeftRadiusX2(RADIUS)?;
        clip.SetTopLeftRadiusY2(RADIUS)?;
        clip.SetTopRightRadiusX2(RADIUS)?;
        clip.SetTopRightRadiusY2(RADIUS)?;
        clip.SetBottomLeftRadiusX2(RADIUS)?;
        clip.SetBottomLeftRadiusY2(RADIUS)?;
        clip.SetBottomRightRadiusX2(RADIUS)?;
        clip.SetBottomRightRadiusY2(RADIUS)?;
        root.SetClip(&clip)?;
        target.SetRoot(&root)?;
        dcomp.Commit()?;

        if variant == "rgn" {
            let rgn = CreateRoundRectRgn(0, 0, W + 1, H + 1, (RADIUS * 2.0) as i32, (RADIUS * 2.0) as i32);
            SetWindowRgn(hwnd, Some(rgn), true);
        }

        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);

        // DWM 縮圖
        let thumb = DwmRegisterThumbnail(hwnd, src)?;
        let size = DwmQueryThumbnailSourceSize(thumb)?;
        println!("來源大小：{} x {}", size.cx, size.cy);
        let dest = if variant == "inset" { RECT { left: 12, top: 12, right: W - 12, bottom: H - 12 } } else { RECT { left: 0, top: 0, right: W, bottom: H } };
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_SOURCECLIENTAREAONLY | DWM_TNP_OPACITY,
            rcDestination: dest,
            opacity: 255,
            fVisible: TRUE,
            fSourceClientAreaOnly: TRUE,
            ..Default::default()
        };
        DwmUpdateThumbnailProperties(thumb, &props)?;

        let before = cpu_ms();
        SetTimer(Some(hwnd), 1, secs * 1000, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
        let after = cpu_ms();
        println!("顯示 {secs} 秒期間本行程 CPU：{:.1} ms", after - before);
        let _ = DwmUnregisterThumbnail(thumb);
        let _ = DestroyWindow(hwnd);
    }
    Ok(())
}
