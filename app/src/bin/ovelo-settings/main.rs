// 不開主控台視窗
#![windows_subsystem = "windows"]

//! ovelo-settings：Ovelo 的設定視窗（獨立程式，參考 PowerToys 的做法）。
//!
//! - 從系統匣「設定…」或面板的齒輪開啟；只在打開時執行，關掉就整個結束，Ovelo 本體不常駐它的任何資源。
//! - 用 Direct2D 自己畫（不用 GUI 框架），文字樣式與顏色和面板共用 `ovelo_api` 的 `Canvas`／`Theme`。
//!   用 Direct2D 的 HWND render target，和本體一樣用 CPU 畫。
//! - 改的設定寫回 `config.toml`（只換掉改動的值，註解保留），本體靠檔案變更事件自己套用。
//!
//! 第一版：視窗、側邊導覽（模式／瀏海／關於）、目前設定的檢視。編輯、拖曳、預覽在之後的版本加入。

#[allow(dead_code)] // 預覽只用 format
#[path = "../../clock.rs"]
mod clock;
#[allow(dead_code)]
#[path = "../../config.rs"]
mod config;
#[allow(dead_code)] // config.rs 用它驗證快捷鍵
#[path = "../../hotkey.rs"]
mod hotkey;
#[allow(dead_code)]
#[path = "../../modules.rs"]
mod modules;
#[allow(dead_code)] // 只用 list
#[path = "../../monitors.rs"]
mod monitors;

#[allow(dead_code)] // current 只有本體用
#[path = "../../tooltip.rs"]
mod tooltip;

#[allow(dead_code)] // 只用到 Layout::compute 與幾個位置
#[path = "../../layout.rs"]
mod layout;

mod autostart;
mod claude_link;
mod edit;
mod preview;
mod view;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_SIZE_U, D2D1_ALPHA_MODE_UNKNOWN, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1CreateFactory, ID2D1DeviceContext, ID2D1Factory1, ID2D1HwndRenderTarget,
};
use windows::Win32::Graphics::DirectWrite::{DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, EndPaint, HBRUSH, HDC, HFONT, HGDIOBJ, InvalidateRect,
    PAINTSTRUCT, SetBkColor, SetTextColor,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VIRTUAL_KEY, VK_CONTROL,
    VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::Ime::{HIMC, ImmAssociateContext};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::Win32::Foundation::COLORREF;
use windows::core::{Interface, Result, w};

use ovelo_api::{Canvas, Resources, Size};

const CLASS: windows::core::PCWSTR = w!("OveloSettings");
/// 按鈕提示的停留計時器。
const TIMER_TIP: usize = 1;
/// winuser.h；windows crate 的 WM_MOUSELEAVE 要另外開 feature，這裡直接定義。
const WM_MOUSELEAVE: u32 = 0x02A3;
/// 視窗預設大小（DIP）。
const WIDTH: f32 = 1000.0;
const HEIGHT: f32 = 680.0;
/// 視窗最小的大小（DIP）：再小，兩欄的文字和按鈕就會疊在一起。
pub const MIN_WIDTH: f32 = 940.0;
pub const MIN_HEIGHT: f32 = 640.0;

struct App {
    hwnd: HWND,
    factory: ID2D1Factory1,
    dwrite: IDWriteFactory,
    /// 裝置遺失時丟掉，下次繪製重建。
    target: Option<(ID2D1HwndRenderTarget, ID2D1DeviceContext, Resources)>,
    view: view::View,
    scratch: Vec<u16>,
    /// 模式名稱的輸入框（Windows 內建的 EDIT，打字與輸入法都交給系統）。
    edit: HWND,
    /// 輸入框目前在編輯什麼，和當時實際的名稱。其中一個變了才重設內容，打字中不會被蓋掉。
    /// 只看第幾個模式不夠：刪掉前面的模式後，同一個位置會變成別的模式。
    edit_key: Option<(view::EditKey, String)>,
    font: HFONT,
    /// 輸入框底色（WM_CTLCOLOREDIT 用）。
    edit_bg: HBRUSH,
    /// 上面那個筆刷的顏色。
    edit_rgb: u32,
    /// 目前繪圖資源用的主題。
    theme: ovelo_api::Theme,
    tip: tooltip::Tooltip,
    /// 預覽頁的模組；第一次打開預覽頁才建立。
    preview: preview::Preview,
    /// 已經要求 WM_MOUSELEAVE（滑鼠離開視窗時收起提示）。
    tracking: bool,
}

impl App {
    fn scale(&self) -> f32 {
        unsafe { GetDpiForWindow(self.hwnd) as f32 / 96.0 }
    }

    fn client_px(&self) -> (u32, u32) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        ((rc.right - rc.left).max(1) as u32, (rc.bottom - rc.top).max(1) as u32)
    }

    fn ensure_target(&mut self) -> Result<()> {
        if self.target.is_some() {
            return Ok(());
        }
        let (w, h) = self.client_px();
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            // 用 CPU 畫：不用載入顯示卡驅動，開得比較快、記憶體也少很多（數據見 docs/decisions.md）
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_UNKNOWN, alphaMode: D2D1_ALPHA_MODE_UNKNOWN },
            dpiX: 0.0,
            dpiY: 0.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd: self.hwnd,
            pixelSize: D2D_SIZE_U { width: w, height: h },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        unsafe {
            let rt = self.factory.CreateHwndRenderTarget(&props, &hwnd_props)?;
            let dc: ID2D1DeviceContext = rt.cast()?;
            let res = Resources::new(&dc, &self.dwrite, &self.view.theme())?;
            self.target = Some((rt, dc, res));
        }
        Ok(())
    }

    fn paint(&mut self) -> Result<()> {
        self.ensure_target()?;
        let scale = self.scale();
        let (w, h) = self.client_px();
        let size = Size { w: w as f32 / scale, h: h as f32 / scale };
        let (rt, dc, res) = self.target.as_ref().expect("剛建立");
        unsafe {
            dc.SetDpi(96.0 * scale, 96.0 * scale);
            rt.BeginDraw();
            let mut canvas = Canvas::new(dc, res, 0.0, 0.0, size, &mut self.scratch);
            self.view.draw(&mut canvas);
            if let Some((page, area)) = self.view.preview_area(size) {
                self.preview.ensure(self.view.config());
                self.preview.draw(&mut canvas, self.view.config(), page, area);
            }
            if rt.EndDraw(None, None).is_err() {
                // 裝置遺失（顯示卡驅動重置等）：下次重建
                self.target = None;
            }
        }
        Ok(())
    }

    fn size_dip(&self) -> Size {
        let scale = self.scale();
        let (w, h) = self.client_px();
        Size { w: w as f32 / scale, h: h as f32 / scale }
    }

    fn point(&self, lp: LPARAM) -> (f32, f32) {
        let scale = self.scale();
        ((lp.0 & 0xFFFF) as i16 as f32 / scale, ((lp.0 >> 16) & 0xFFFF) as i16 as f32 / scale)
    }

    /// 依畫面擺好名稱輸入框；換了模式才重設內容。
    fn place_edit(&mut self) {
        let scale = self.scale();
        unsafe {
            match self.view.edit_box(self.size_dip()) {
                Some((r, label, key)) => {
                    let rgb = self.view.edit_background(key);
                    if rgb != self.edit_rgb {
                        self.set_edit_bg(rgb);
                    }
                    let pad = 8.0;
                    let _ = SetWindowPos(
                        self.edit,
                        None,
                        ((r.x + pad) * scale) as i32,
                        ((r.y + 7.0) * scale) as i32,
                        ((r.w - 2.0 * pad) * scale) as i32,
                        ((r.h - 12.0) * scale) as i32,
                        SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                    let now = Some((key, label));
                    if self.edit_key != now {
                        let text = windows::core::HSTRING::from(now.as_ref().map_or("", |(_, label)| label));
                        self.edit_key = now;
                        let _ = SetWindowTextW(self.edit, &text);
                    }
                }
                None => {
                    let _ = ShowWindow(self.edit, SW_HIDE);
                    self.edit_key = None;
                }
            }
        }
    }

    /// 換輸入框的底色：兩頁的輸入框畫在不同顏色的底上。
    fn set_edit_bg(&mut self, rgb: u32) {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(self.edit_bg.0));
            self.edit_bg = CreateSolidBrush(colorref(rgb));
            self.edit_rgb = rgb;
            let _ = InvalidateRect(Some(self.edit), None, true);
        }
    }

    /// 輸入框失去焦點（點了別的地方或按 Enter）：存下內容。
    fn commit_name(&mut self) {
        let Some((key, _)) = self.edit_key else { return };
        // 手寫的設定檔可以比輸入框的上限長：照實際長度讀，才不會沒改就被截短存回去
        let mut buf = vec![0u16; unsafe { GetWindowTextLengthW(self.edit) } as usize + 1];
        let n = unsafe { GetWindowTextW(self.edit, &mut buf) } as usize;
        let text = String::from_utf16_lossy(&buf[..n]);
        if self.view.commit_text(key, &text) {
            self.edit_key = None; // 重新讀取後的內容
            self.after_change();
        } else {
            // 沒有改（例如模式名稱不可以是空的）：輸入框放回實際的名稱，不要留著沒存的內容
            self.edit_key = None;
            self.place_edit();
        }
    }

    fn after_change(&mut self) {
        if self.view.take_reloaded() {
            self.edit_key = None; // 輸入框換成重新讀取後的內容，免得把舊名稱存回去
        }
        // 主題改了：重建繪圖資源（顏色）與輸入框底色，設定視窗自己也跟著換
        let theme = self.view.theme();
        if theme != self.theme {
            self.theme = theme;
            self.target = None;
            set_title_bar(self.hwnd, &theme);
            unsafe {
                let _ = InvalidateRect(Some(self.edit), None, true);
            }
        }
        // 視窗變高、或內容變短：捲動位置拉回範圍內，底部才不會留下空白
        self.view.wheel(0.0, self.size_dip());
        self.place_edit();
        self.redraw();
    }

    fn resize(&mut self) {
        let (w, h) = self.client_px();
        if let Some((rt, _, _)) = &self.target {
            unsafe {
                let _ = rt.Resize(&D2D_SIZE_U { width: w, height: h });
            }
        }
    }

    /// 換到不同縮放的螢幕：輸入框的字型是照像素建立的，要重建一個，文字才會和畫面其他地方一樣大。
    fn rescale_edit(&mut self) {
        let font = edit_font(self.scale());
        unsafe {
            SendMessageW(self.edit, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
            let _ = DeleteObject(HGDIOBJ(self.font.0));
        }
        self.font = font;
        self.place_edit();
    }

    fn redraw(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// 捲動長頁面，`notches` 是滾輪格數（往上為正）。
    fn scroll(&mut self, notches: f32) {
        if self.view.wheel(notches, self.size_dip()) {
            self.hide_tip();
            // 瀏海頁的輸入框跟著捲動
            self.place_edit();
            self.redraw();
        }
    }

    /// 放棄正在打的內容：放回實際的名稱，再讓輸入框失去焦點。
    fn cancel_edit(&mut self) {
        self.edit_key = None;
        self.place_edit();
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
        }
    }

    /// 鍵盤操作（規則見 view/focus.rs）。回傳有沒有用到這個鍵。
    fn key(&mut self, key: view::Key) -> bool {
        let did = self.view.key(key, self.size_dip());
        if did == view::Did::Nothing {
            return false;
        }
        self.hide_tip();
        unsafe {
            // 離開輸入框：失去焦點時會存下內容。要在擺輸入框之前，捲到外面時它會被藏起來、內容就丟了
            if did != view::Did::Edit && GetFocus() == self.edit {
                let _ = SetFocus(Some(self.hwnd));
            }
        }
        if did == view::Did::Changed {
            self.after_change();
        } else {
            // 焦點可能讓頁面捲動，輸入框跟著移動
            self.place_edit();
            self.redraw();
        }
        if did == view::Did::Edit {
            // EM_SETSEL（winuser.h；windows crate 放在 Win32_UI_Controls）
            const EM_SETSEL: u32 = 0x00B1;
            unsafe {
                let _ = SetFocus(Some(self.edit));
                // 和 Windows 的對話框一樣，移進來就全選，可以直接打新的
                SendMessageW(self.edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            }
        }
        true
    }

    fn mouse_down(&mut self, lp: LPARAM) {
        self.hide_tip();
        if self.view.clear_focus() {
            self.redraw();
        }
        // 點到輸入框以外的地方：讓輸入框失去焦點，名稱就會存下
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
        }
        let (x, y) = self.point(lp);
        if self.view.mouse_down(x, y, self.size_dip()) {
            unsafe { SetCapture(self.hwnd) };
        }
    }

    fn mouse_move(&mut self, lp: LPARAM) {
        let (x, y) = self.point(lp);
        if self.view.mouse_move(x, y) {
            self.redraw();
        }
        if !self.tracking {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            self.tracking = unsafe { TrackMouseEvent(&mut tme) }.is_ok();
        }
        let text = self.view.tooltip(x, y, self.size_dip());
        if self.tip.hover(text.as_deref()) {
            unsafe {
                if self.tip.pending() {
                    SetTimer(Some(self.hwnd), TIMER_TIP, tooltip::DELAY_MS, None);
                } else {
                    let _ = KillTimer(Some(self.hwnd), TIMER_TIP);
                }
            }
        }
    }

    fn hide_tip(&mut self) {
        self.tip.clear();
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_TIP);
        }
    }

    fn show_tip(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_TIP);
            let mut pt = windows::Win32::Foundation::POINT::default();
            let _ = GetCursorPos(&mut pt);
            self.tip.show_at(pt.x, pt.y + (22.0 * self.scale()) as i32, self.theme.background);
        }
    }

    fn mouse_up(&mut self, lp: LPARAM) {
        unsafe {
            let _ = ReleaseCapture();
        }
        let (x, y) = self.point(lp);
        if self.view.mouse_up(x, y, self.size_dip()) {
            self.after_change();
        }
    }
}

/// 讓 DWM 不顯示（或恢復顯示）視窗；藏著時照樣能繪製和取得焦點。
fn cloak(hwnd: HWND, on: bool) {
    use windows::Win32::Graphics::Dwm::DWMWA_CLOAK;
    let on = i32::from(on);
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, (&raw const on).cast(), size_of::<i32>() as u32);
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let app = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
        if app.is_null() {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(hwnd, &mut ps);
                let _ = (*app).paint();
                let _ = EndPaint(hwnd, &ps);
            }
            // 整個畫面都由 Direct2D 畫，不讓系統先塗白底（避免閃一下）
            WM_ERASEBKGND => return LRESULT(1),
            WM_SIZE => {
                (*app).resize();
                (*app).after_change();
            }
            WM_GETMINMAXINFO => {
                // 系統已經填好這個螢幕放得下的大小（ptMaxSize）；螢幕比最小值還小時以螢幕為準
                let m = &mut *(lp.0 as *mut MINMAXINFO);
                let scale = (*app).scale();
                m.ptMinTrackSize.x = ((MIN_WIDTH * scale) as i32).min(m.ptMaxSize.x);
                m.ptMinTrackSize.y = ((MIN_HEIGHT * scale) as i32).min(m.ptMaxSize.y);
            }
            WM_DPICHANGED => {
                // 系統建議的新位置與大小（換到不同 DPI 的螢幕時）
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                (*app).rescale_edit();
                (*app).redraw();
            }
            // 切回設定視窗：使用者可能剛用記事本改過設定檔
            WM_ACTIVATE => {
                if wp.0 & 0xFFFF != 0 && (*app).view.refresh_if_changed() {
                    (*app).after_change();
                }
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            WM_LBUTTONDOWN => (*app).mouse_down(lp),
            WM_MOUSEMOVE => (*app).mouse_move(lp),
            WM_MOUSELEAVE => {
                (*app).tracking = false;
                (*app).hide_tip();
            }
            WM_TIMER if wp.0 == TIMER_TIP => (*app).show_tip(),
            WM_TIMER if wp.0 >= preview::TIMER_BASE => {
                if (*app).preview.timer(wp.0) {
                    (*app).redraw();
                }
            }
            preview::WM_APP_WAKE => {
                if (*app).preview.wake(wp.0) {
                    (*app).redraw();
                }
            }
            WM_LBUTTONUP => (*app).mouse_up(lp),
            WM_MOUSEWHEEL => {
                (*app).scroll(((wp.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0);
            }
            // 沒有滾輪時用鍵盤捲動：一格 60，一頁大約是看得到的高度
            WM_KEYDOWN => {
                use view::Key;
                let page = ((*app).size_dip().h / 60.0 - 3.0).max(1.0);
                let vk = VIRTUAL_KEY(wp.0 as u16);
                let ctrl = GetKeyState(VK_CONTROL.0.into()) < 0;
                let key = match vk {
                    VK_TAB if ctrl => None,
                    VK_TAB if GetKeyState(VK_SHIFT.0.into()) < 0 => Some(Key::BackTab),
                    VK_TAB => Some(Key::Tab),
                    VK_LEFT => Some(if ctrl { Key::MoveLeft } else { Key::Left }),
                    VK_RIGHT => Some(if ctrl { Key::MoveRight } else { Key::Right }),
                    VK_UP => Some(Key::Up),
                    VK_DOWN => Some(Key::Down),
                    // 按住不放只算一次，開關才不會一直跳
                    VK_RETURN | VK_SPACE if lp.0 & (1 << 30) == 0 => Some(Key::Press),
                    VK_DELETE if lp.0 & (1 << 30) == 0 => Some(Key::Delete),
                    _ => None,
                };
                if key.is_some_and(|k| (*app).key(k)) {
                    return LRESULT(0);
                }
                match vk {
                    VK_UP => (*app).scroll(1.0),
                    VK_DOWN => (*app).scroll(-1.0),
                    VK_PRIOR => (*app).scroll(page),
                    VK_NEXT => (*app).scroll(-page),
                    VK_HOME => (*app).scroll(1e6),
                    VK_END => (*app).scroll(-1e6),
                    _ => return DefWindowProcW(hwnd, msg, wp, lp),
                }
            }
            // 輸入框失去焦點（EN_KILLFOCUS）：存下名稱
            WM_COMMAND if (wp.0 >> 16) & 0xFFFF == 0x0200 && HWND(lp.0 as _) == (*app).edit => (*app).commit_name(),
            // 輸入框配色：文字用主題的顏色，底色和畫在它後面的方框一樣
            WM_CTLCOLOREDIT => {
                let hdc = HDC(wp.0 as _);
                let theme = (*app).view.theme();
                SetTextColor(hdc, colorref(theme.text));
                SetBkColor(hdc, colorref((*app).edit_rgb));
                return LRESULT((*app).edit_bg.0 as isize);
            }
            WM_DESTROY => {
                let _ = DeleteObject(HGDIOBJ((*app).font.0));
                let _ = DeleteObject(HGDIOBJ((*app).edit_bg.0));
                PostQuitMessage(0);
            }
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        LRESULT(0)
    }
}

/// 標題列跟著主題用深色或淺色，和內容一致。
fn set_title_bar(hwnd: HWND, theme: &ovelo_api::Theme) {
    let dark = i32::from(!theme.is_light());
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (&raw const dark).cast(), size_of::<i32>() as u32);
    }
}

/// 輸入框的字型：14 DIP，和旁邊用 DirectWrite 畫的文字相近。
fn edit_font(scale: f32) -> HFONT {
    use windows::Win32::Graphics::Gdi::{CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS};
    let height = -(14.0 * scale) as i32;
    let face = w!("Segoe UI Variable Text");
    unsafe { CreateFontW(height, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, face) }
}

/// 0xRRGGBB → GDI 的 COLORREF（0x00BBGGRR）。
fn colorref(rgb: u32) -> COLORREF {
    COLORREF(((rgb & 0xFF) << 16) | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF))
}

fn main() -> Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // 連點兩下會同時啟動兩個，這時都還沒有視窗：排隊，等前一個的視窗出現再往下（最多等 5 秒）
        use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
        let turn = CreateMutexW(None, false, w!("Local\\OveloSettings")).ok();
        if let Some(turn) = turn {
            WaitForSingleObject(turn, 5000);
        }
        // 已經開著：叫到前面就好，不要開第二個
        if let Ok(existing) = FindWindowW(CLASS, None) {
            if IsIconic(existing).as_bool() {
                let _ = ShowWindow(existing, SW_RESTORE);
            }
            let _ = SetForegroundWindow(existing);
            return Ok(());
        }
        // 還沒開過 Ovelo 就先開設定視窗：一樣先寫出附說明的預設檔，不然存檔後只會有改過的那幾項
        config::ensure_exists();

        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            // 執行檔裡的 Ovelo 圖示（app/build.rs 編進去的資源 1），沒有就用系統預設
            hIcon: LoadIconW(Some(instance.into()), windows::core::PCWSTR(1 as _))
                .or_else(|_| LoadIconW(None, IDI_APPLICATION))?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&class);

        let scale = GetDpiForSystem() as f32 / 96.0;
        let (w, h) = ((WIDTH * scale) as i32, (HEIGHT * scale) as i32);
        // 高縮放的小螢幕放不下預設大小：縮到工作區域內，標題列和底部才不會跑出螢幕
        let mut wa = RECT::default();
        if SystemParametersInfoW(SPI_GETWORKAREA, 0, Some((&raw mut wa).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).is_err() {
            wa = RECT { left: 0, top: 0, right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN) };
        }
        let (w, h) = (w.min(wa.right - wa.left), h.min(wa.bottom - wa.top));
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            w!("Ovelo 設定"),
            // WS_CLIPCHILDREN：Direct2D 畫整個視窗時不要蓋掉輸入框
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            wa.left + (wa.right - wa.left - w) / 2,
            wa.top + (wa.bottom - wa.top - h) / 2,
            w,
            h,
            None,
            None,
            Some(instance.into()),
            None,
        )?;

        // 模式名稱的輸入框：Windows 內建的 EDIT（打字、選字、輸入法都交給系統）
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("EDIT"),
            None,
            WS_CHILD | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            0,
            0,
            10,
            10,
            Some(hwnd),
            None,
            Some(instance.into()),
            None,
        )?;
        // 用視窗所在螢幕的縮放：視窗可能開在和主螢幕縮放不同的螢幕上
        let font = edit_font(GetDpiForWindow(hwnd) as f32 / 96.0);
        SendMessageW(edit, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
        // EM_LIMITTEXT（在 Win32_UI_Controls，為一個常數不開整個 feature）
        const EM_LIMITTEXT: u32 = 0x00C5;
        SendMessageW(edit, EM_LIMITTEXT, Some(WPARAM(30)), None);

        // 主視窗不打字，不接輸入法：不然一顯示就要載入，開啟會慢約 0.25 秒。輸入框有自己的，點進去才載入
        ImmAssociateContext(hwnd, HIMC::default());

        let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let app = Box::into_raw(Box::new(App {
            hwnd,
            factory,
            dwrite,
            target: None,
            view: view::View::load(),
            scratch: Vec::new(),
            edit,
            edit_key: None,
            font,
            edit_bg: HBRUSH::default(),
            edit_rgb: 0,
            theme: ovelo_api::Theme::default(),
            tip: tooltip::Tooltip::new(hwnd),
            preview: preview::Preview::new(hwnd),
            tracking: false,
        }));
        (*app).theme = (*app).view.theme();
        set_title_bar(hwnd, &(*app).theme);
        (*app).set_edit_bg((*app).view.theme().surface);
        (*app).place_edit();
        // 先讓 DWM 藏著：剛顯示的視窗是一片白，等內容畫好再露出來
        cloak(hwnd, true);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, app as isize);
        let _ = ShowWindow(hwnd, SW_SHOW);
        if let Some(turn) = turn {
            let _ = ReleaseMutex(turn);
        }

        let mut msg = MSG::default();
        let _ = windows::Win32::Graphics::Gdi::UpdateWindow(hwnd);
        cloak(hwnd, false);
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            // 在名稱輸入框按 Enter：讓它失去焦點，名稱就會存下
            if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_RETURN.0 as usize && msg.hwnd == edit {
                let _ = SetFocus(Some(hwnd));
                continue;
            }
            // Tab：離開輸入框，移到下一個控制項（單行輸入框本身用不到 Tab）
            if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_TAB.0 as usize && msg.hwnd == edit {
                (*app).view.focus_edit();
                let back = GetKeyState(VK_SHIFT.0.into()) < 0;
                (*app).key(if back { view::Key::BackTab } else { view::Key::Tab });
                continue;
            }
            // 按 Esc：不存，放回原本的名稱
            if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_ESCAPE.0 as usize && msg.hwnd == edit {
                (*app).cancel_edit();
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        drop(Box::from_raw(app));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{GetObjectW, LOGFONTW};

    #[test]
    fn edit_font_follows_the_scale() {
        for (scale, height) in [(1.0, -14), (1.25, -17), (1.5, -21), (2.0, -28)] {
            let font = edit_font(scale);
            let mut lf = LOGFONTW::default();
            unsafe {
                GetObjectW(HGDIOBJ(font.0), size_of::<LOGFONTW>() as i32, Some((&raw mut lf).cast()));
                let _ = DeleteObject(HGDIOBJ(font.0));
            }
            assert_eq!(lf.lfHeight, height, "縮放 {scale}");
        }
    }
}
