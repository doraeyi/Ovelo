//! 實驗：量測不同視窗樣式下 CreateWindowExW 的耗時，找出啟動瓶頸。
//! 用法：cargo run --release --example winprobe -- <variant>
//! 每個 variant 都要開新行程量測，因為只有「行程裡第一個視窗」會觸發初始化成本。

use std::time::Instant;

use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::Ime::ImmDisableIME;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

extern "system" fn wndproc(h: windows::Win32::Foundation::HWND, m: u32, w: windows::Win32::Foundation::WPARAM, l: windows::Win32::Foundation::LPARAM) -> windows::Win32::Foundation::LRESULT {
    unsafe { DefWindowProcW(h, m, w, l) }
}

fn main() {
    let variant = std::env::args().nth(1).unwrap_or_default();
    unsafe {
        if variant.contains("noime") {
            let _ = ImmDisableIME(u32::MAX);
        }
        let inst = GetModuleHandleW(None).unwrap();
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: inst.into(),
            lpszClassName: w!("Probe"),
            ..Default::default()
        };
        RegisterClassExW(&class);
        let mut ex = WINDOW_EX_STYLE(0);
        if variant.contains("toolwin") { ex |= WS_EX_TOOLWINDOW; }
        if variant.contains("noact") { ex |= WS_EX_NOACTIVATE; }
        if variant.contains("topmost") { ex |= WS_EX_TOPMOST; }
        if variant.contains("noredir") { ex |= WS_EX_NOREDIRECTIONBITMAP; }
        let style = if variant.contains("overlapped") { WS_OVERLAPPEDWINDOW } else { WS_POPUP };
        let t = Instant::now();
        let _ = CreateWindowExW(ex, w!("Probe"), w!("Probe"), style, 0, 0, 10, 10, None, None, Some(inst.into()), None);
        let first = t.elapsed().as_secs_f64() * 1000.0;
        let t = Instant::now();
        let _ = CreateWindowExW(ex, w!("Probe"), w!("Probe"), style, 0, 0, 10, 10, None, None, Some(inst.into()), None);
        let second = t.elapsed().as_secs_f64() * 1000.0;
        println!("{variant:<40} 第一個視窗 {first:7.1} ms   第二個 {second:5.1} ms");
    }
}
