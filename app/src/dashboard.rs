//! 副螢幕儀表板（`[dashboard]`）：把一個模式的模組放大鋪滿另一個螢幕的工作區域，一直顯示。
//! 適合 Corsair Xeneon Edge（2560×720 觸控長條螢幕）這類放在主螢幕下方的小螢幕：時間、音樂、通知一直看得到，用手點就能操作。
//!
//! - 視窗：`WS_POPUP`，`TOOLWINDOW | NOACTIVATE | NOREDIRECTIONBITMAP`，**不置頂**（使用者把其他視窗拖過去時照常蓋住它）；
//!   點擊不搶焦點。觸控點一下由系統轉成滑鼠左鍵訊息，不需要另外處理觸控。
//! - 內容：每個模組一個 DirectComposition visual，用放大後的 DPI 畫（向量繪製，放大不會糊）；背景是 1×1 的 surface 縮放鋪滿。
//! - 開著時這些模組一直算「看得到」：計時器照常、內容改變就畫（核心在 main.rs 處理）。沒開就完全不存在。

use ovelo_api::{Rect, Size};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, HWND_BOTTOM, IDC_ARROW,
    LoadCursorW, MA_NOACTIVATE, PostMessageW, RegisterClassExW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEWHEEL, WNDCLASSEXW, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{Result, w};

/// 模組之間、與螢幕邊緣的最小間距（放大前的 DIP）。
const GAP: f32 = 16.0;
/// 最多放大幾倍：再大的話封面這類點陣圖會糊。
const MAX_ZOOM: f32 = 3.0;
const MIN_ZOOM: f32 = 0.5;

/// 儀表板的排版結果。
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    /// 繪製用的 DPI（螢幕 DPI × 放大倍數）。模組照原本的 DIP 大小畫，看起來就放大了。
    pub dpi: u32,
    /// 各模組在儀表板裡的位置（以 `dpi` 換算的 DIP）。
    pub rects: Vec<Rect>,
}

/// 純計算：在 `w_px × h_px` 的區域裡，以螢幕 `dpi` 為基準，把各模組等比例放大到剛好放得下，橫向平均分布、垂直置中。
pub fn plan(w_px: i32, h_px: i32, dpi: u32, sizes: &[Size]) -> Plan {
    if sizes.is_empty() || w_px <= 0 || h_px <= 0 {
        return Plan { dpi, rects: Vec::new() };
    }
    let base = dpi as f32 / 96.0;
    let n = sizes.len() as f32;
    let need_w = sizes.iter().map(|s| s.w).sum::<f32>() + GAP * (n + 1.0);
    let need_h = sizes.iter().map(|s| s.h).fold(0.0, f32::max) + GAP * 2.0;
    let zoom = (w_px as f32 / (need_w * base)).min(h_px as f32 / (need_h * base)).clamp(MIN_ZOOM, MAX_ZOOM);
    let dpi = ((dpi as f32) * zoom).floor().max(48.0) as u32;
    let s = dpi as f32 / 96.0;
    let (area_w, area_h) = (w_px as f32 / s, h_px as f32 / s);
    // 橫向：剩下的空間平均分給 n+1 個間隔（長條螢幕上不會全擠在中間）
    let gap = ((area_w - sizes.iter().map(|s| s.w).sum::<f32>()) / (n + 1.0)).max(0.0);
    let mut x = gap;
    let rects = sizes
        .iter()
        .map(|sz| {
            let r = Rect::new(x.round(), ((area_h - sz.h) / 2.0).max(0.0).round(), sz.w, sz.h);
            x += sz.w + gap;
            r
        })
        .collect();
    Plan { dpi, rects }
}

const CLASS: windows::core::PCWSTR = w!("OveloDashboard");

pub fn register() -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&class);
        Ok(())
    }
}

static CLICK_MSG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static WHEEL_MSG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// 建立儀表板視窗並放在 `area`（像素）。點擊時對 `owner` 送 `click_msg`（lParam 是視窗內座標），
/// 滾輪送 `wheel_msg`（wParam、lParam 原封不動）。
pub fn create(area: RECT, owner: HWND, click_msg: u32, wheel_msg: u32) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
            CLASS,
            w!("Ovelo 儀表板"),
            WS_POPUP,
            area.left,
            area.top,
            area.right - area.left,
            area.bottom - area.top,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, owner.0 as isize);
        CLICK_MSG.store(click_msg, std::sync::atomic::Ordering::Relaxed);
        WHEEL_MSG.store(wheel_msg, std::sync::atomic::Ordering::Relaxed);
        // 放在其他視窗下面、桌面上面：像桌面小工具，不會蓋住使用者拖過去的視窗
        let _ = SetWindowPos(hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOACTIVATE | windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        Ok(hwnd)
    }
}

pub fn destroy(hwnd: HWND) {
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let forward = |m: &std::sync::atomic::AtomicU32, wp: WPARAM, lp: LPARAM| {
            let owner = HWND(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as _);
            let m = m.load(std::sync::atomic::Ordering::Relaxed);
            if !owner.is_invalid() && m != 0 {
                let _ = PostMessageW(Some(owner), m, wp, lp);
            }
        };
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_LBUTTONUP => {
                forward(&CLICK_MSG, WPARAM(0), lp);
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                forward(&WHEEL_MSG, wp, lp);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLOCK: Size = Size { w: 168.0, h: 84.0 };
    const MEDIA: Size = Size { w: 340.0, h: 150.0 };

    #[test]
    fn xeneon_edge_strip_scales_by_height_and_spreads_out() {
        // 2560×720、100% 縮放：高度決定放大倍數（720 / (150+32) ≈ 3.96，上限 3）
        let p = plan(2560, 720, 96, &[CLOCK, MEDIA]);
        assert_eq!(p.dpi, 288);
        let s = p.dpi as f32 / 96.0;
        let right = p.rects.iter().map(|r| (r.x + r.w) * s).fold(0.0, f32::max);
        assert!(right <= 2560.0, "超出右邊：{right}");
        let bottom = p.rects.iter().map(|r| (r.y + r.h) * s).fold(0.0, f32::max);
        assert!(bottom <= 720.0, "超出下緣：{bottom}");
        // 平均分布：左邊留白與兩者之間的間隔差不多
        let gap = p.rects[1].x - (p.rects[0].x + p.rects[0].w);
        assert!((gap - p.rects[0].x).abs() <= 1.0);
    }

    #[test]
    fn many_modules_on_a_narrow_screen_shrink_to_fit_width() {
        let p = plan(1280, 720, 96, &[MEDIA, MEDIA, MEDIA, MEDIA]);
        let s = p.dpi as f32 / 96.0;
        let right = (p.rects[3].x + p.rects[3].w) * s;
        assert!(right <= 1280.0);
        assert!(p.dpi < 96, "要縮小才放得下");
    }

    #[test]
    fn empty_is_harmless() {
        assert!(plan(2560, 720, 96, &[]).rects.is_empty());
    }
}
