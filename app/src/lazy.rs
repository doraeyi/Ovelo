//! 偷懶模式（子母畫面）的系統部分：DWM 縮圖、來源視窗監看、框選視窗、記住的影片範圍。
//!
//! - 影片畫面用 `DwmRegisterThumbnail`：每一幀由 DWM 合成，Ovelo 不碰影格，顯示期間本行程 CPU 為 0。
//!   縮圖不受 DirectComposition clip 或 SetWindowRgn 裁切，所以影片內縮放在圓角底裡（見 docs/lazy-mode/README.md）。
//! - 來源視窗用 `SetWinEventHook` 監看（只看那個程式的「移動／縮放結束」到「縮到最小」這段系統事件），
//!   只在偷懶模式期間掛著。不監看物件事件：瀏覽器的物件事件很多，會一直喚醒。
//! - 框選視窗只在框選時建立，結束就銷毀。用 GDI 畫（只有一個框和一行字，不值得建立一套繪製管線）。
//! - 記住的範圍存在 `%APPDATA%\Ovelo\lazy-regions.txt`，不寫進使用者手動編輯的 config.toml。

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::Mutex;

use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS, GdiFlush, GetDC, ReleaseDC,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DwmRegisterThumbnail, DwmUnregisterThumbnail,
    DwmUpdateThumbnailProperties,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleBitmap, CreateCompatibleDC,
    CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DT_CENTER, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject,
    DrawTextW, EndPaint, FillRect, FrameRect, HFONT, InvalidateRect, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SRCCOPY,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Result, w};

use ovelo_api::Size;

/// 子母畫面的影片最大尺寸（DIP）。依框選範圍的長寬比縮放到放得進這個框。
const PIP_MAX: Size = Size { w: 480.0, h: 270.0 };
/// 長寬比很極端時（例如框成細長條）至少保留這麼大，控制列才放得下。
const PIP_MIN_W: f32 = 280.0;
const PIP_MIN_H: f32 = 120.0;
/// 拖曳小於這個大小（像素）視為「直接點一下」：用整個畫面。
const MIN_DRAG_PX: i32 = 16;
const REGIONS_FILE: &str = "lazy-regions.txt";

/// 影片在來源視窗內容區裡的範圍，以比例（0～1）表示：x、y、寬、高。
/// 用比例而不是像素，來源視窗改變大小後大致還對得上。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Region(pub [f32; 4]);

impl Region {
    pub const FULL: Region = Region([0.0, 0.0, 1.0, 1.0]);

    /// 換算成來源視窗內容區的像素。
    fn to_px(self, client: (i32, i32)) -> RECT {
        let [x, y, w, h] = self.0;
        let (cw, ch) = (client.0 as f32, client.1 as f32);
        RECT {
            left: (x * cw).round() as i32,
            top: (y * ch).round() as i32,
            right: ((x + w) * cw).round() as i32,
            bottom: ((y + h) * ch).round() as i32,
        }
    }
}

/// 來源視窗內容區的大小（像素）。視窗已關閉時回傳 None。
pub fn client_size(src: HWND) -> Option<(i32, i32)> {
    let mut rc = RECT::default();
    unsafe { GetClientRect(src, &mut rc).ok()? };
    (rc.right > 0 && rc.bottom > 0).then_some((rc.right, rc.bottom))
}

/// 子母畫面影片的大小（DIP）：維持框選範圍的長寬比，放進 PIP_MAX。
pub fn pip_size(src: HWND, region: Region) -> Size {
    let aspect = match client_size(src) {
        Some((cw, ch)) => (region.0[2] * cw as f32) / (region.0[3] * ch as f32).max(1.0),
        None => 16.0 / 9.0,
    };
    let aspect = if aspect.is_finite() && aspect > 0.0 { aspect } else { 16.0 / 9.0 };
    let (w, h) = if aspect >= PIP_MAX.w / PIP_MAX.h { (PIP_MAX.w, PIP_MAX.w / aspect) } else { (PIP_MAX.h * aspect, PIP_MAX.h) };
    Size { w: w.max(PIP_MIN_W).round(), h: h.max(PIP_MIN_H).round() }
}

// ── DWM 縮圖 ──────────────────────────────────────────────

/// 一個 DWM 縮圖。Drop 時取消註冊。
pub struct Thumb(isize);

impl Thumb {
    pub fn register(dest: HWND, src: HWND) -> Result<Self> {
        Ok(Thumb(unsafe { DwmRegisterThumbnail(dest, src)? }))
    }

    /// 更新位置：`dest` 是 Ovelo 視窗裡的位置（像素），來源取框選範圍。
    /// 來源視窗大小改變後也要呼叫（範圍是比例，要重新換算成像素）。
    pub fn update(&self, src: HWND, dest: RECT, region: Region) -> Result<()> {
        let client = client_size(src).ok_or_else(windows::core::Error::from_thread)?;
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION
                | DWM_TNP_RECTSOURCE
                | DWM_TNP_VISIBLE
                | DWM_TNP_SOURCECLIENTAREAONLY
                | DWM_TNP_OPACITY,
            rcDestination: dest,
            rcSource: region.to_px(client),
            opacity: 255,
            fVisible: true.into(),
            fSourceClientAreaOnly: true.into(),
        };
        unsafe { DwmUpdateThumbnailProperties(self.0, &props) }
    }
}

impl Drop for Thumb {
    fn drop(&mut self) {
        unsafe {
            let _ = DwmUnregisterThumbnail(self.0);
        }
    }
}

// ── 來源視窗監看 ──────────────────────────────────────────

/// 來源視窗發生的事，透過 PostMessage(wParam) 送回主視窗。
pub const SOURCE_MOVED: usize = 1;
pub const SOURCE_MINIMIZED: usize = 2;

// WinEvent 常數（windows crate 放在 Accessibility 以外的模組，直接定義，值見 WinUser.h）
const EVENT_SYSTEM_MOVESIZEEND: u32 = 0x000B;
const EVENT_SYSTEM_MINIMIZESTART: u32 = 0x0016;
const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
const WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;
const OBJID_WINDOW: i32 = 0;

thread_local! {
    /// (主視窗, 來源視窗, 訊息)。WinEvent 回呼在主執行緒的訊息迴圈裡執行，用 thread_local 就夠了。
    static WATCH: Cell<(isize, isize, u32)> = const { Cell::new((0, 0, 0)) };
}

/// 監看來源視窗；Drop 時停止。
pub struct SourceWatch(HWINEVENTHOOK);

pub fn watch_source(core: HWND, src: HWND, msg: u32) -> Option<SourceWatch> {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(src, Some(&mut pid)) };
    if pid == 0 {
        return None;
    }
    WATCH.with(|w| w.set((core.0 as isize, src.0 as isize, msg)));
    let hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_MOVESIZEEND,
            EVENT_SYSTEM_MINIMIZESTART,
            None,
            Some(watch_cb),
            pid,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };
    (!hook.is_invalid()).then_some(SourceWatch(hook))
}

unsafe extern "system" fn watch_cb(_: HWINEVENTHOOK, event: u32, hwnd: HWND, id_object: i32, _: i32, _: u32, _: u32) {
    let (core, src, msg) = WATCH.with(Cell::get);
    if hwnd.0 as isize != src || id_object != OBJID_WINDOW {
        return;
    }
    let what = match event {
        EVENT_SYSTEM_MOVESIZEEND => SOURCE_MOVED,
        EVENT_SYSTEM_MINIMIZESTART => SOURCE_MINIMIZED,
        _ => return,
    };
    unsafe {
        let _ = PostMessageW(Some(HWND(core as _)), msg, WPARAM(what), LPARAM(0));
    }
}

impl Drop for SourceWatch {
    fn drop(&mut self) {
        unsafe {
            let _ = UnhookWinEvent(self.0);
        }
        WATCH.with(|w| w.set((0, 0, 0)));
    }
}

// ── 記住的範圍 ────────────────────────────────────────────

fn regions_path() -> PathBuf {
    crate::config::dir().join(REGIONS_FILE)
}

/// 每行一筆：`x y 寬 高<Tab>來源名稱`。檔案很小，只在開始偷懶模式時讀一次。
pub fn load_region(key: &str) -> Option<Region> {
    let text = std::fs::read_to_string(regions_path()).ok()?;
    text.lines().find_map(|line| parse_line(line).filter(|(k, _)| *k == key).map(|(_, r)| r))
}

fn parse_line(line: &str) -> Option<(&str, Region)> {
    let (nums, key) = line.split_once('\t')?;
    let mut v = [0.0f32; 4];
    let mut it = nums.split_whitespace();
    for slot in &mut v {
        *slot = it.next()?.parse().ok()?;
    }
    let ok = v.iter().all(|n| (0.0..=1.0).contains(n)) && v[2] > 0.0 && v[3] > 0.0;
    ok.then_some((key, Region(v)))
}

pub fn save_region(key: &str, region: Region) {
    let path = regions_path();
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    let mut out = String::from("# Ovelo 偷懶模式記住的影片範圍（自動產生）。每行：x y 寬 高（0～1 的比例）<Tab>來源\n");
    for line in old.lines() {
        if parse_line(line).is_some_and(|(k, _)| k != key) {
            out.push_str(line);
            out.push('\n');
        }
    }
    let [x, y, w, h] = region.0;
    out.push_str(&format!("{x:.4} {y:.4} {w:.4} {h:.4}\t{key}\n"));
    let _ = std::fs::create_dir_all(crate::config::dir());
    let _ = std::fs::write(path, out);
}

// ── 框選視窗 ──────────────────────────────────────────────

/// 框選視窗的透明色：這個顏色的像素完全透明，選取範圍就畫成這個顏色，看得到底下的影片。
const KEY_COLOR: u32 = 0x00FF_00FF;
const HINT: &str = "拖曳框出影片範圍　・　直接點一下＝整個畫面　・　Esc 或右鍵取消";

struct Picker {
    core: HWND,
    msg: u32,
    font: HFONT,
    start: Option<POINT>,
    current: POINT,
}

thread_local! {
    static PICKER: RefCell<Option<Picker>> = const { RefCell::new(None) };
}

/// 框選或自動偵測的結果：外層 Some 代表有結果可取，內層 None 代表取消或找不到。
/// 自動偵測在背景執行緒完成，所以用 Mutex。
static PICKED: Mutex<Option<Option<Region>>> = Mutex::new(None);

fn set_picked(r: Option<Region>) {
    if let Ok(mut p) = PICKED.lock() {
        *p = Some(r);
    }
}

/// 取出框選或偵測結果（收到完成訊息後呼叫）。None 代表取消或找不到。
pub fn take_picked() -> Option<Region> {
    PICKED.lock().ok().and_then(|mut p| p.take()).flatten()
}

// ── 自動找影片位置 ────────────────────────────────────────

/// 比對的格子大小（像素）與張數、間隔。只在按下偷懶模式時做一次，約 0.3 秒。
const CELL: i32 = 8;
const FRAMES: usize = 3;
const FRAME_GAP_MS: u64 = 120;
/// 格子平均亮度變化超過這個值（0～255）算「有在動」。
const MOTION_THRESHOLD: f32 = 2.5;
/// 會動的區域小於內容區的這個比例，視為找不到（例如只有游標或載入圖示在動）。
const MIN_AREA: f32 = 0.02;
const PW_CLIENTONLY_RENDERFULLCONTENT: u32 = 0x1 | 0x2;

/// 在背景執行緒抓來源視窗幾張畫面，找出一直在變動的那塊（影片），完成後 PostMessage(`msg`) 給 `core`，
/// 結果用 take_picked 取。抓畫面用 PrintWindow（被其他視窗蓋住也抓得到），每張只換算成格子平均亮度，
/// 不保留整張圖。
pub fn detect_region(core: HWND, src: HWND, msg: u32) {
    let (core, src) = (core.0 as isize, src.0 as isize);
    let spawned = std::thread::Builder::new().name("lazy-detect".into()).stack_size(256 * 1024).spawn(move || {
        let r = detect(HWND(src as _));
        set_picked(r);
        unsafe {
            let _ = PostMessageW(Some(HWND(core as _)), msg, WPARAM(0), LPARAM(0));
        }
    });
    if spawned.is_err() {
        set_picked(None);
        unsafe {
            let _ = PostMessageW(Some(HWND(core as _)), msg, WPARAM(0), LPARAM(0));
        }
    }
}

fn detect(src: HWND) -> Option<Region> {
    let (w, h) = client_size(src)?;
    let (cols, rows) = ((w / CELL) as usize, (h / CELL) as usize);
    if cols < 4 || rows < 4 {
        return None;
    }
    let mut prev: Option<Vec<f32>> = None;
    let mut moving = vec![false; cols * rows];
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // 由上而下
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let Ok(bmp) = CreateDIBSection(Some(screen), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            return None;
        };
        let old = SelectObject(mem, bmp.into());
        for i in 0..FRAMES {
            if i > 0 {
                std::thread::sleep(std::time::Duration::from_millis(FRAME_GAP_MS));
            }
            if !PrintWindow(src, mem, PRINT_WINDOW_FLAGS(PW_CLIENTONLY_RENDERFULLCONTENT)).as_bool() {
                break;
            }
            let _ = GdiFlush();
            let px = std::slice::from_raw_parts(bits as *const u32, (w * h) as usize);
            let cur = cell_means(px, w as usize, cols, rows);
            if let Some(p) = &prev {
                for (m, (a, b)) in moving.iter_mut().zip(p.iter().zip(&cur)) {
                    *m |= (a - b).abs() > MOTION_THRESHOLD;
                }
            }
            prev = Some(cur);
        }
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
    }
    let [x, y, cw, ch] = largest_box(&moving, cols, rows)?;
    if (cw * ch) as f32 / ((cols * rows) as f32) < MIN_AREA {
        return None;
    }
    let (fc, fr) = (cols as f32, rows as f32);
    Some(Region([x as f32 / fc, y as f32 / fr, cw as f32 / fc, ch as f32 / fr]))
}

/// 每個格子的平均亮度（每隔一個像素取樣）。
fn cell_means(px: &[u32], stride: usize, cols: usize, rows: usize) -> Vec<f32> {
    let c = CELL as usize;
    let mut out = Vec::with_capacity(cols * rows);
    for r in 0..rows {
        for col in 0..cols {
            let mut sum = 0u32;
            let mut n = 0u32;
            for y in (r * c..r * c + c).step_by(2) {
                let row = &px[y * stride..];
                for x in (col * c..col * c + c).step_by(2) {
                    let p = row[x];
                    sum += ((p >> 16) & 0xFF) * 3 + ((p >> 8) & 0xFF) * 6 + (p & 0xFF);
                    n += 10;
                }
            }
            out.push(sum as f32 / n as f32);
        }
    }
    out
}

/// 會動的格子中最大的一塊（上下左右相連），回傳它的外框（格子座標：x、y、寬、高）。
fn largest_box(moving: &[bool], cols: usize, rows: usize) -> Option<[usize; 4]> {
    let mut seen = vec![false; moving.len()];
    let mut stack = Vec::new();
    let mut best: Option<(usize, [usize; 4])> = None;
    for start in 0..moving.len() {
        if !moving[start] || seen[start] {
            continue;
        }
        seen[start] = true;
        stack.push(start);
        let (mut count, mut x0, mut y0, mut x1, mut y1) = (0, cols, rows, 0, 0);
        while let Some(i) = stack.pop() {
            count += 1;
            let (x, y) = (i % cols, i / cols);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            // 影片的暗場或靜止處可能有少數格子沒動：允許跳過一格相連
            for (dx, dy) in [(-2i32, 0i32), (-1, 0), (1, 0), (2, 0), (0, -2), (0, -1), (0, 1), (0, 2)] {
                let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                if nx < 0 || ny < 0 || nx >= cols as i32 || ny >= rows as i32 {
                    continue;
                }
                let j = ny as usize * cols + nx as usize;
                if moving[j] && !seen[j] {
                    seen[j] = true;
                    stack.push(j);
                }
            }
        }
        if best.is_none_or(|(c, _)| count > c) {
            best = Some((count, [x0, y0, x1 - x0 + 1, y1 - y0 + 1]));
        }
    }
    best.map(|(_, b)| b)
}

/// 在來源視窗的內容區上蓋一層半透明的框選視窗。完成或取消後 PostMessage(`msg`) 給 `core`。
pub fn open_picker(core: HWND, src: HWND, msg: u32) -> Result<()> {
    if PICKER.with(|p| p.borrow().is_some()) {
        return Ok(());
    }
    unsafe {
        let mut rc = RECT::default();
        GetClientRect(src, &mut rc)?;
        let mut origin = POINT::default();
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(src, &mut origin);

        let instance = GetModuleHandleW(None)?;
        let class = w!("OveloLazyPicker");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(picker_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_CROSS)?,
            lpszClassName: class,
            ..Default::default()
        };
        // 已經註冊過會失敗，沒關係
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            class,
            w!("Ovelo 框選影片範圍"),
            WS_POPUP,
            origin.x,
            origin.y,
            rc.right,
            rc.bottom,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        SetLayeredWindowAttributes(hwnd, COLORREF(KEY_COLOR), 150, LWA_ALPHA | LWA_COLORKEY)?;
        let dpi = GetDpiForWindow(hwnd).max(96) as i32;
        let font = CreateFontW(
            -(15 * dpi / 96),
            0,
            0,
            0,
            600,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Segoe UI Variable Text"),
        );
        PICKER.with(|p| *p.borrow_mut() = Some(Picker { core, msg, font, start: None, current: POINT::default() }));
        let _ = ShowWindow(hwnd, SW_SHOW);
        // 要拿到鍵盤焦點才收得到 Esc。剛點過 Ovelo，系統通常允許；不允許時還能用右鍵取消。
        let _ = SetForegroundWindow(hwnd);
    }
    Ok(())
}

fn finish(hwnd: HWND, result: Option<Region>) {
    let Some(p) = PICKER.with(|p| p.borrow_mut().take()) else { return };
    set_picked(result);
    unsafe {
        let _ = DeleteObject(p.font.into());
        let _ = DestroyWindow(hwnd);
        let _ = PostMessageW(Some(p.core), p.msg, WPARAM(0), LPARAM(0));
    }
}

fn point(lp: LPARAM) -> POINT {
    POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 }
}

fn selection(a: POINT, b: POINT) -> RECT {
    RECT { left: a.x.min(b.x), top: a.y.min(b.y), right: a.x.max(b.x), bottom: a.y.max(b.y) }
}

/// 拖曳範圍換成比例；太小視為「整個畫面」。
fn to_region(sel: RECT, client: RECT) -> Region {
    let (cw, ch) = (client.right.max(1) as f32, client.bottom.max(1) as f32);
    let sel = RECT {
        left: sel.left.clamp(0, client.right),
        top: sel.top.clamp(0, client.bottom),
        right: sel.right.clamp(0, client.right),
        bottom: sel.bottom.clamp(0, client.bottom),
    };
    if sel.right - sel.left < MIN_DRAG_PX || sel.bottom - sel.top < MIN_DRAG_PX {
        return Region::FULL;
    }
    Region([
        sel.left as f32 / cw,
        sel.top as f32 / ch,
        (sel.right - sel.left) as f32 / cw,
        (sel.bottom - sel.top) as f32 / ch,
    ])
}

extern "system" fn picker_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_LBUTTONDOWN => {
                let pt = point(lp);
                PICKER.with(|p| {
                    if let Some(p) = p.borrow_mut().as_mut() {
                        p.start = Some(pt);
                        p.current = pt;
                    }
                });
                SetCapture(hwnd);
            }
            WM_MOUSEMOVE => {
                let dragging = PICKER.with(|p| match p.borrow_mut().as_mut() {
                    Some(p) if p.start.is_some() => {
                        p.current = point(lp);
                        true
                    }
                    _ => false,
                });
                if dragging {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            WM_LBUTTONUP => {
                let _ = ReleaseCapture();
                let start = PICKER.with(|p| p.borrow().as_ref().and_then(|p| p.start));
                if let Some(start) = start {
                    let mut client = RECT::default();
                    let _ = GetClientRect(hwnd, &mut client);
                    finish(hwnd, Some(to_region(selection(start, point(lp)), client)));
                }
            }
            WM_RBUTTONUP => finish(hwnd, None),
            WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => finish(hwnd, None),
            // 使用者點到別的視窗：當作取消
            WM_ACTIVATE if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE => finish(hwnd, None),
            WM_PAINT => paint(hwnd),
            WM_ERASEBKGND => return LRESULT(1),
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
    LRESULT(0)
}

fn paint(hwnd: HWND) {
    let (font, sel) = PICKER.with(|p| match p.borrow().as_ref() {
        Some(p) => (p.font, p.start.map(|s| selection(s, p.current))),
        None => (HFONT::default(), None),
    });
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        // 先畫在記憶體裡再一次貼上，拖曳時不閃
        let mem = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, rc.right, rc.bottom);
        let old_bmp = SelectObject(mem, bmp.into());
        let dim = CreateSolidBrush(COLORREF(0x0010_1010));
        let hole = CreateSolidBrush(COLORREF(KEY_COLOR));
        let white = CreateSolidBrush(COLORREF(0x00FF_FFFF));
        FillRect(mem, &rc, dim);
        let dpi = GetDpiForWindow(hwnd).max(96) as i32;
        let band = 44 * dpi / 96;
        if let Some(s) = sel {
            FillRect(mem, &s, hole);
            for i in 0..2 {
                let r = RECT { left: s.left - i - 1, top: s.top - i - 1, right: s.right + i + 1, bottom: s.bottom + i + 1 };
                FrameRect(mem, &r, white);
            }
        }
        // 提示列：放在上方；選取範圍蓋到上方時移到下方
        let top = sel.is_some_and(|s| s.top < band);
        let mut text_rc =
            if top { RECT { left: 0, top: rc.bottom - band, right: rc.right, bottom: rc.bottom } } else { RECT { left: 0, top: 0, right: rc.right, bottom: band } };
        let old_font = SelectObject(mem, font.into());
        SetBkMode(mem, TRANSPARENT);
        SetTextColor(mem, COLORREF(0x00FF_FFFF));
        let mut text: Vec<u16> = HINT.encode_utf16().collect();
        DrawTextW(mem, &mut text, &mut text_rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        SelectObject(mem, old_font);
        let _ = BitBlt(hdc, 0, 0, rc.right, rc.bottom, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old_bmp);
        for o in [dim.into(), hole.into(), white.into(), bmp.into()] {
            let _ = DeleteObject(o);
        }
        let _ = DeleteDC(mem);
        let _ = EndPaint(hwnd, &ps);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_round_trip_and_clamp() {
        let client = RECT { left: 0, top: 0, right: 1000, bottom: 500 };
        let r = to_region(RECT { left: 100, top: 50, right: 600, bottom: 450 }, client);
        assert_eq!(r, Region([0.1, 0.1, 0.5, 0.8]));
        assert_eq!(r.to_px((1000, 500)), RECT { left: 100, top: 50, right: 600, bottom: 450 });
        // 太小 = 整個畫面；超出邊界會被夾住
        assert_eq!(to_region(RECT { left: 10, top: 10, right: 15, bottom: 300 }, client), Region::FULL);
        assert_eq!(to_region(RECT { left: -50, top: 0, right: 2000, bottom: 500 }, client), Region::FULL);
        let line = "0.1000 0.1000 0.5000 0.8000\tchrome.exe|YouTube";
        assert_eq!(parse_line(line), Some(("chrome.exe|YouTube", Region([0.1, 0.1, 0.5, 0.8]))));
        assert_eq!(parse_line("# 註解"), None);
        assert_eq!(parse_line("2 0 1 1\tx"), None);
    }

    #[test]
    fn largest_moving_block_wins() {
        // 10×6 格：一塊 6×4 的影片（中間有一格暗場沒動）＋ 角落一格游標
        let (cols, rows) = (10, 6);
        let mut m = vec![false; cols * rows];
        for y in 1..5 {
            for x in 2..8 {
                m[y * cols + x] = true;
            }
        }
        m[2 * cols + 4] = false;
        m[0] = true;
        assert_eq!(largest_box(&m, cols, rows), Some([2, 1, 6, 4]));
        assert_eq!(largest_box(&[false; 4], 2, 2), None);
    }

    #[test]
    fn pip_size_keeps_aspect_within_bounds() {
        // 沒有來源視窗時用 16:9
        let s = pip_size(HWND::default(), Region::FULL);
        assert_eq!((s.w, s.h), (480.0, 270.0));
    }
}
