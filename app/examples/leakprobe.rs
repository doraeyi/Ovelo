//! 實驗：重複建立、丟棄繪製管線的各層元件，看哪一層會洩漏 handle 或記憶體。
//! 用法：cargo run --example leakprobe -- <d3d|d2d|dcomp|surface|target|target-nocleanup|target-wait|factory>
//!
//! 結論（2026-11-20）：只有「對同一個視窗重複建立 composition target」會洩漏（每次約 25 個 handle），
//! 清理與等待都無效；改用 surface factory、target 只建一次後完全不洩漏。見 docs/decisions.md。

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct2D::{D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1CreateFactory, ID2D1Factory1};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice};
use windows::Win32::Graphics::DirectComposition::{DCompositionCreateDevice2, IDCompositionDesktopDevice};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::core::Interface;

fn handles() -> u32 {
    let mut n = 0;
    unsafe {
        let _ = windows::Win32::System::Threading::GetProcessHandleCount(GetCurrentProcess(), &mut n);
    }
    n
}

fn once(level: &str) {
    unsafe {
        let mut device = None;
        D3D11CreateDevice(None, D3D_DRIVER_TYPE_WARP, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, None).unwrap();
        let d3d = device.unwrap();
        if level == "d3d" {
            return;
        }
        let dxgi: IDXGIDevice = d3d.cast().unwrap();
        let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap();
        let d2d = factory.CreateDevice(&dxgi).unwrap();
        if level == "d2d" {
            return;
        }
        let dcomp: IDCompositionDesktopDevice = DCompositionCreateDevice2(&d2d).unwrap();
        if level == "dcomp" {
            return;
        }
        let surface = dcomp.CreateSurface(500, 200, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED).unwrap();
        dcomp.Commit().unwrap();
        if level == "surface" {
            return;
        }
        // 接到視窗上
        let hwnd = HWND_ONCE.with(|h| *h);
        let target = dcomp.CreateTargetForHwnd(hwnd, true).unwrap();
        let visual = dcomp.CreateVisual().unwrap();
        visual.SetContent(&surface).unwrap();
        target.SetRoot(&visual).unwrap();
        dcomp.Commit().unwrap();
        if level == "target-nocleanup" {
            return;
        }
        target.SetRoot(None).unwrap();
        visual.SetContent(None).unwrap();
        dcomp.Commit().unwrap();
        if level == "target-wait" {
            dcomp.WaitForCommitCompletion().unwrap();
        }
    }
}

thread_local! {
    static HWND_ONCE: windows::Win32::Foundation::HWND = unsafe {
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::core::w;
        extern "system" fn proc_(h: windows::Win32::Foundation::HWND, m: u32, w: windows::Win32::Foundation::WPARAM, l: windows::Win32::Foundation::LPARAM) -> windows::Win32::Foundation::LRESULT {
            unsafe { DefWindowProcW(h, m, w, l) }
        }
        let inst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap();
        let wc = WNDCLASSEXW { cbSize: size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(proc_), hInstance: inst.into(), lpszClassName: w!("LeakProbe"), ..Default::default() };
        RegisterClassExW(&wc);
        CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW, w!("LeakProbe"), w!(""), WS_POPUP, 0, 0, 100, 100, None, None, Some(inst.into()), None).unwrap()
    };
}

thread_local! {
    /// factory 模式：合成裝置與 target 只建立一次，重複建立的只有繪圖裝置與 surface。
    static COMP: (IDCompositionDesktopDevice, windows::Win32::Graphics::DirectComposition::IDCompositionTarget, windows::Win32::Graphics::DirectComposition::IDCompositionVisual2) = unsafe {
        let dcomp: IDCompositionDesktopDevice = DCompositionCreateDevice2(None).unwrap();
        let target = dcomp.CreateTargetForHwnd(HWND_ONCE.with(|h| *h), true).unwrap();
        let visual = dcomp.CreateVisual().unwrap();
        target.SetRoot(&visual).unwrap();
        (dcomp, target, visual)
    };
}

fn once_factory() {
    unsafe {
        let mut device = None;
        D3D11CreateDevice(None, D3D_DRIVER_TYPE_WARP, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, None).unwrap();
        let dxgi: IDXGIDevice = device.unwrap().cast().unwrap();
        let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap();
        let d2d = factory.CreateDevice(&dxgi).unwrap();
        COMP.with(|(dcomp, _, visual)| {
            let sf = dcomp.CreateSurfaceFactory(&d2d).unwrap();
            let surface = sf.CreateSurface(500, 200, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED).unwrap();
            let mut off = windows::Win32::Foundation::POINT::default();
            let _dc: windows::Win32::Graphics::Direct2D::ID2D1DeviceContext = surface.BeginDraw(None, &mut off).unwrap();
            surface.EndDraw().unwrap();
            visual.SetContent(&surface).unwrap();
            dcomp.Commit().unwrap();
            visual.SetContent(None).unwrap();
            dcomp.Commit().unwrap();
        });
    }
}

fn main() {
    let level = std::env::args().nth(1).unwrap_or_else(|| "d3d".into());
    if level == "factory" {
        once_factory();
        let base = handles();
        for i in 1..=30 {
            once_factory();
            if i % 10 == 0 {
                println!("factory  第 {i:2} 次後 handle 增加 {}", handles() as i64 - base as i64);
            }
        }
        // 直接結束：thread_local 裡的合成物件在行程結束時解構會卡住
        std::process::exit(0);
    }
    once(&level); // 第一次會載入 DLL，不算
    let base = handles();
    for i in 1..=30 {
        once(&level);
        if i % 10 == 0 {
            println!("{level:<8} 第 {i:2} 次後 handle 增加 {}", handles() as i64 - base as i64);
        }
    }
}
