//! 按鈕提示（tooltip）：Windows 內建的 tooltip 控制項，用「追蹤」模式由我們決定何時、在哪裡顯示。
//!
//! - 第一次要顯示時才載入 comctl32 並建立 tooltip 視窗，從沒停在按鈕上就完全不花資源。
//! - 不用計時器輪詢：呼叫端在滑鼠移動時判斷停在哪個按鈕上，文字變了才重新計時（停留 [`DELAY_MS`] 才顯示）。
//! - 執行檔的 manifest（app/assets/ovelo.manifest）指定 Common Controls 6，外觀才會是現代樣式。
//!
//! 本體與設定視窗共用（設定程式用 `#[path]` 引入）。

use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::LoadLibraryW;
use windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DestroyWindow, SendMessageW, WINDOW_STYLE, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{HRESULT, PCWSTR, PWSTR, w};

// uxtheme.h；windows crate 要開 Win32_UI_Controls 才有，這裡只用這一個函式
windows::core::link!("uxtheme.dll" "system" fn SetWindowTheme(hwnd: HWND, app: PCWSTR, ids: PCWSTR) -> HRESULT);

/// 停留多久才顯示。
pub const DELAY_MS: u32 = 450;

/// 最多顯示幾個字：再長會蓋住一大片畫面，幾千字時 Windows 乾脆不顯示。
const MAX_CHARS: usize = 300;

// commctrl.h；windows crate 要開 Win32_UI_Controls 才有，這裡只用到幾個
const TTS_ALWAYSTIP: u32 = 0x01;
const TTS_NOPREFIX: u32 = 0x02;
const TTF_TRACK: u32 = 0x0020;
const TTF_ABSOLUTE: u32 = 0x0080;
const WM_USER: u32 = 0x0400;
const TTM_TRACKACTIVATE: u32 = WM_USER + 17;
const TTM_TRACKPOSITION: u32 = WM_USER + 18;
const TTM_SETMAXTIPWIDTH: u32 = WM_USER + 24;
const TTM_ADDTOOLW: u32 = WM_USER + 50;
const TTM_UPDATETIPTEXTW: u32 = WM_USER + 57;

/// TTTOOLINFOW（commctrl.h）。
#[repr(C)]
struct ToolInfo {
    cb_size: u32,
    flags: u32,
    hwnd: HWND,
    id: usize,
    rect: RECT,
    hinst: isize,
    text: PWSTR,
    lparam: isize,
    reserved: *mut core::ffi::c_void,
}

pub struct Tooltip {
    owner: HWND,
    hwnd: Option<HWND>,
    /// 目前（或等待顯示）的文字；空字串代表沒有。
    text: String,
    wide: Vec<u16>,
    visible: bool,
    /// 目前套用深色還是淺色；None = 還沒套用。
    dark: Option<bool>,
}

/// 底色（0xRRGGBB）是不是深色：用相對亮度的加權平均判斷。
fn is_dark(rgb: u32) -> bool {
    let [_, r, g, b] = rgb.to_be_bytes().map(u32::from);
    r * 299 + g * 587 + b * 114 < 128_000
}

impl Tooltip {
    pub fn new(owner: HWND) -> Self {
        Tooltip { owner, hwnd: None, text: String::new(), wide: Vec::new(), visible: false, dark: None }
    }

    /// 滑鼠停在 `text` 上（None = 沒停在按鈕上）。文字變了回傳 true：呼叫端要重設計時器
    /// （有文字就 [`DELAY_MS`] 後呼叫 [`Tooltip::show_at`]，沒有就停掉計時器）。
    pub fn hover(&mut self, text: Option<&str>) -> bool {
        let text = text.unwrap_or("");
        let (text, more) = match text.char_indices().nth(MAX_CHARS) {
            Some((end, _)) => (&text[..end], "…"),
            None => (text, ""),
        };
        if self.text.strip_suffix(more) == Some(text) {
            return false;
        }
        self.hide();
        self.text.clear();
        self.text.push_str(text);
        self.text.push_str(more);
        true
    }

    pub fn current(&self) -> &str {
        &self.text
    }

    pub fn pending(&self) -> bool {
        !self.text.is_empty()
    }

    /// 在螢幕座標 `(x, y)`（通常是游標下方）顯示目前的文字。`background` 是面板底色，提示跟著用深色或淺色。
    pub fn show_at(&mut self, x: i32, y: i32, background: u32) {
        if self.text.is_empty() {
            return;
        }
        let Some(hwnd) = self.ensure() else { return };
        let dark = is_dark(background);
        if self.dark != Some(dark) {
            // Windows 內建的深色樣式；舊版 Windows 10 沒有時維持原本的白色
            let theme = if dark { w!("DarkMode_Explorer") } else { w!("Explorer") };
            unsafe {
                let _ = SetWindowTheme(hwnd, theme, PCWSTR::null());
            }
            self.dark = Some(dark);
        }
        self.wide.clear();
        self.wide.extend(self.text.encode_utf16());
        self.wide.push(0);
        let mut info = self.info(hwnd);
        info.text = PWSTR(self.wide.as_mut_ptr());
        unsafe {
            SendMessageW(hwnd, TTM_UPDATETIPTEXTW, None, Some(LPARAM(&info as *const _ as isize)));
            let pos = (x as u16 as u32) | ((y as u16 as u32) << 16);
            SendMessageW(hwnd, TTM_TRACKPOSITION, None, Some(LPARAM(pos as isize)));
            SendMessageW(hwnd, TTM_TRACKACTIVATE, Some(WPARAM(1)), Some(LPARAM(&info as *const _ as isize)));
        }
        self.visible = true;
    }

    /// 收起提示並忘掉文字（滑鼠離開、面板收合、點擊時）。
    pub fn clear(&mut self) {
        self.hide();
        self.text.clear();
    }

    fn hide(&mut self) {
        if let (true, Some(hwnd)) = (self.visible, self.hwnd) {
            let info = self.info(hwnd);
            unsafe {
                SendMessageW(hwnd, TTM_TRACKACTIVATE, Some(WPARAM(0)), Some(LPARAM(&info as *const _ as isize)));
            }
        }
        self.visible = false;
    }

    fn info(&self, _tip: HWND) -> ToolInfo {
        ToolInfo {
            cb_size: size_of::<ToolInfo>() as u32,
            flags: TTF_TRACK | TTF_ABSOLUTE,
            hwnd: self.owner,
            id: 1,
            rect: RECT::default(),
            hinst: 0,
            text: PWSTR::null(),
            lparam: 0,
            reserved: core::ptr::null_mut(),
        }
    }

    fn ensure(&mut self) -> Option<HWND> {
        if self.hwnd.is_none() {
            unsafe {
                // 載入後 comctl32 會註冊 tooltips_class32
                LoadLibraryW(w!("comctl32.dll")).ok()?;
                let hwnd = CreateWindowExW(
                    WS_EX_TOPMOST,
                    w!("tooltips_class32"),
                    None,
                    WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX),
                    CW_USEDEFAULT,
                    CW_USEDEFAULT,
                    CW_USEDEFAULT,
                    CW_USEDEFAULT,
                    Some(self.owner),
                    None,
                    None,
                    None,
                )
                .ok()?;
                let mut info = self.info(hwnd);
                let mut empty = [0u16];
                info.text = PWSTR(empty.as_mut_ptr());
                SendMessageW(hwnd, TTM_ADDTOOLW, None, Some(LPARAM(&info as *const _ as isize)));
                SendMessageW(hwnd, TTM_SETMAXTIPWIDTH, None, Some(LPARAM(420)));
                self.hwnd = Some(hwnd);
            }
        }
        self.hwnd
    }
}

impl Drop for Tooltip {
    fn drop(&mut self) {
        if let Some(hwnd) = self.hwnd.take() {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_CHARS, Tooltip, is_dark};
    use windows::Win32::Foundation::HWND;

    #[test]
    fn long_text_is_cut_and_only_new_text_restarts_the_delay() {
        let mut tip = Tooltip::new(HWND::default());
        let long = "字".repeat(MAX_CHARS + 1);
        assert!(tip.hover(Some(&long)) && !tip.hover(Some(&long)));
        assert_eq!(tip.current().chars().count(), MAX_CHARS + 1);
        assert!(tip.current().ends_with("字…"));
        let fits = &long[..long.len() - "字".len()];
        assert!(tip.hover(Some(fits)) && !tip.hover(Some(fits)));
        assert_eq!(tip.current(), fits);
        assert!(tip.hover(None) && !tip.hover(None));
        assert!(!tip.pending());
    }

    #[test]
    fn dark_and_light_backgrounds() {
        assert!(is_dark(0x0E0E12));
        assert!(is_dark(0x0000FF));
        assert!(!is_dark(0xFFFFFF));
        assert!(!is_dark(0xF4F4F6));
        assert!(!is_dark(0xFFFF00));
    }
}
