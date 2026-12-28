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
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetMessageExtraInfo, GetWindowLongPtrW, HWND_BOTTOM, IDC_ARROW,
    LoadCursorW, MA_NOACTIVATE, PostMessageW, RegisterClassExW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, WM_APP, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WNDCLASSEXW, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{Result, w};

// winuser.h；windows crate 把它放在 Win32_UI_Controls
const WM_MOUSELEAVE: u32 = 0x02A3;

/// 模組之間、與螢幕邊緣的最小間距（放大前的 DIP）。
const GAP: f32 = 16.0;
/// 最多放大幾倍：再大的話封面這類點陣圖會糊。
const MAX_ZOOM: f32 = 3.0;
const MIN_ZOOM: f32 = 0.5;
/// 模式裡沒有模組時，說明文字佔的大小（DIP）。和模組一樣放大，但寬一點，字才不會大得突兀。
pub const HINT: Size = Size { w: 960.0, h: 80.0 };

/// 儀表板的排版結果。
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    /// 繪製用的 DPI（螢幕 DPI × 放大倍數）。模組照原本的 DIP 大小畫，看起來就放大了。
    pub dpi: u32,
    /// 各模組在儀表板裡的位置（以 `dpi` 換算的 DIP）。
    pub rects: Vec<Rect>,
}

/// 多排一列時，至少要放大這麼多才值得：差不多大的話，一列看起來比較整齊。
const ROW_BONUS: f32 = 1.15;

/// 一種分列方式：`breaks` 的第 i 位元是 1，代表第 i 個模組後面換列。回傳每一列的模組範圍。
fn rows(breaks: u32, n: usize) -> impl Iterator<Item = std::ops::Range<usize>> {
    let mut start = 0;
    (0..n).filter(move |&i| i + 1 == n || breaks >> i & 1 == 1).map(move |i| {
        let row = start..i + 1;
        start = i + 1;
        row
    })
}

fn row_size(sizes: &[Size]) -> Size {
    Size { w: sizes.iter().map(|s| s.w).sum(), h: sizes.iter().map(|s| s.h).fold(0.0, f32::max) }
}

/// 這種分列方式最多能放大幾倍（還沒套上下限）。
fn zoom(breaks: u32, sizes: &[Size], area: Size) -> f32 {
    let (mut w, mut h) = (0.0f32, GAP);
    for row in rows(breaks, sizes.len()) {
        let size = row_size(&sizes[row.clone()]);
        w = w.max(size.w + GAP * (row.len() as f32 + 1.0));
        h += size.h + GAP;
    }
    (area.w / w).min(area.h / h)
}

/// 純計算：在 `w_px × h_px` 的區域裡，以螢幕 `dpi` 為基準，把各模組等比例放大到剛好放得下。
/// 依設定的順序排成一列或多列，選能放得最大的；長條螢幕是一列，一般比例的螢幕通常是兩列。每一列橫向平均分布。
pub fn plan(w_px: i32, h_px: i32, dpi: u32, sizes: &[Size]) -> Plan {
    if sizes.is_empty() || w_px <= 0 || h_px <= 0 {
        return Plan { dpi, rects: Vec::new() };
    }
    let base = dpi as f32 / 96.0;
    let area = Size { w: w_px as f32 / base, h: h_px as f32 / base };
    // 一頁最多 4 個模組，最多 8 種分法；依列數由少到多試，差不多大時留下列數少的
    let mut ways: Vec<u32> = (0..1 << (sizes.len().min(8) - 1)).collect();
    ways.sort_by_key(|b| b.count_ones());
    let (mut breaks, mut best) = (0u32, zoom(0, sizes, area).min(MAX_ZOOM));
    for way in ways {
        let z = zoom(way, sizes, area).min(MAX_ZOOM);
        let more_rows = way.count_ones() > breaks.count_ones();
        if z > best * if more_rows { ROW_BONUS } else { 1.0 } {
            (breaks, best) = (way, z);
        }
    }
    let dpi = ((dpi as f32) * best.clamp(MIN_ZOOM, MAX_ZOOM)).floor().max(48.0) as u32;
    let s = dpi as f32 / 96.0;
    let (area_w, area_h) = (w_px as f32 / s, h_px as f32 / s);
    // 剩下的空間平均分給間隔（長條螢幕上不會全擠在中間）
    let share = |free: f32, count: usize| (free / (count as f32 + 1.0)).max(0.0);
    let used_h: f32 = rows(breaks, sizes.len()).map(|r| row_size(&sizes[r]).h).sum();
    let gap_y = share(area_h - used_h, rows(breaks, sizes.len()).count());
    let mut rects = Vec::with_capacity(sizes.len());
    let mut y = gap_y;
    for row in rows(breaks, sizes.len()) {
        let row = &sizes[row];
        let size = row_size(row);
        let gap_x = share(area_w - size.w, row.len());
        let mut x = gap_x;
        for sz in row {
            rects.push(Rect::new(x.round(), (y + (size.h - sz.h) / 2.0).round(), sz.w, sz.h));
            x += sz.w + gap_x;
        }
        y += size.h + gap_y;
    }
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
/// 滑鼠移動時送給擁有者（wParam 1，lParam 是視窗內座標；離開視窗時 wParam 是 0）。
/// 編號要和 main.rs 的 `WM_APP_*` 錯開。
pub const HOVER_MSG: u32 = WM_APP + 11;
/// 正在等 WM_MOUSELEAVE。
static TRACKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 建立儀表板視窗並放在 `area`（像素）。點擊時對 `owner` 送 `click_msg`（lParam 是視窗內座標），
/// 滾輪送 `wheel_msg`（wParam、lParam 原封不動），滑鼠移動送 [`HOVER_MSG`]。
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
        TRACKING.store(false, std::sync::atomic::Ordering::Relaxed);
        // 放在其他視窗下面、桌面上面：像桌面小工具，不會蓋住使用者拖過去的視窗
        let _ = SetWindowPos(hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOACTIVATE | windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        Ok(hwnd)
    }
}

/// 這則滑鼠訊息是觸控或觸控筆轉換來的（微軟文件「Distinguishing Pen Input from Mouse and Touch」）。
fn from_touch(extra: isize) -> bool {
    extra as u32 & 0xFFFF_FF00 == 0xFF51_5700
}

pub fn destroy(hwnd: HWND) {
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let forward = |m: u32, wp: WPARAM, lp: LPARAM| {
            let owner = HWND(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as _);
            if !owner.is_invalid() && m != 0 {
                let _ = PostMessageW(Some(owner), m, wp, lp);
            }
        };
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_LBUTTONUP => {
                forward(CLICK_MSG.load(std::sync::atomic::Ordering::Relaxed), WPARAM(0), lp);
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                forward(WHEEL_MSG.load(std::sync::atomic::Ordering::Relaxed), wp, lp);
                LRESULT(0)
            }
            // 給按鈕提示用。手指點一下也會產生移動，那時不要跳提示
            WM_MOUSEMOVE if !from_touch(GetMessageExtraInfo().0) => {
                if !TRACKING.load(std::sync::atomic::Ordering::Relaxed) {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    TRACKING.store(TrackMouseEvent(&mut tme).is_ok(), std::sync::atomic::Ordering::Relaxed);
                }
                forward(HOVER_MSG, WPARAM(1), lp);
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                TRACKING.store(false, std::sync::atomic::Ordering::Relaxed);
                forward(HOVER_MSG, WPARAM(0), lp);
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

    const MEMO: Size = Size { w: 280.0, h: 162.0 };
    const TIMER: Size = Size { w: 260.0, h: 120.0 };

    /// 每個模組都在畫面裡，而且彼此不重疊。
    fn assert_fits(p: &Plan, w: f32, h: f32) {
        let s = p.dpi as f32 / 96.0;
        for (i, r) in p.rects.iter().enumerate() {
            assert!(r.x >= 0.0 && r.y >= 0.0 && (r.x + r.w) * s <= w + 1.0 && (r.y + r.h) * s <= h + 1.0, "{p:?}");
            for q in &p.rects[..i] {
                assert!(r.x >= q.x + q.w || q.x >= r.x + r.w || r.y >= q.y + q.h || q.y >= r.y + r.h, "{p:?}");
            }
        }
    }

    #[test]
    fn a_regular_screen_uses_two_rows_and_grows() {
        let sizes = [CLOCK, MEDIA, MEMO, TIMER];
        let p = plan(1920, 1032, 96, &sizes);
        assert_fits(&p, 1920.0, 1032.0);
        // 順序不變：前面的在上面那一列
        assert!(p.rects[1].y < p.rects[2].y);
        // 只排一列時寬度只夠放大約 1.7 倍
        assert!(p.dpi > 96 * 5 / 2, "{}", p.dpi);
    }

    #[test]
    fn a_strip_keeps_one_row() {
        let p = plan(2560, 720, 96, &[CLOCK, MEDIA, MEMO, TIMER]);
        assert_fits(&p, 2560.0, 720.0);
        let middle: Vec<f32> = p.rects.iter().map(|r| r.y + r.h / 2.0).collect();
        assert!(middle.iter().all(|m| (m - middle[0]).abs() <= 1.0), "{p:?}");
    }

    #[test]
    fn portrait_and_small_screens_still_fit() {
        for (w, h) in [(1080, 1920), (1280, 720), (800, 480), (480, 800)] {
            for n in 1..=4 {
                assert_fits(&plan(w, h, 96, &[MEDIA, CLOCK, MEMO, MEDIA][..n]), w as f32, h as f32);
            }
        }
    }

    #[test]
    fn touch_is_told_apart_from_the_mouse() {
        assert!(!from_touch(0));
        assert!(from_touch(0xFF51_5780u32 as i32 as isize), "觸控");
        assert!(from_touch(0xFF51_5702), "觸控筆");
    }

    #[test]
    fn empty_is_harmless() {
        assert!(plan(2560, 720, 96, &[]).rects.is_empty());
        // 沒有模組時的說明：橫的、直的螢幕都放得下
        for (w, h) in [(2560, 720), (1920, 1032), (1080, 1880), (720, 2560)] {
            let p = plan(w, h, 96, &[HINT]);
            assert_fits(&p, w as f32, h as f32);
        }
    }
}
