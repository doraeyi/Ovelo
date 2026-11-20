//! 繪製管線：D3D11 → Direct2D → DirectComposition。
//!
//! 所有裝置資源（brush、text format、動畫物件）都在這裡一次建好、重複使用，
//! 繪製路徑不配置任何記憶體（CLAUDE.md 第 2 節第 4 點）。

use windows::Win32::Foundation::{HMODULE, HWND, POINT};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1Device, ID2D1DeviceContext,
    ID2D1Factory1, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice2, IDCompositionAnimation, IDCompositionDesktopDevice, IDCompositionRectangleClip,
    IDCompositionSurface, IDCompositionTarget, IDCompositionVisual2,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::core::{Interface, Result, w};

use crate::layout::Layout;
use crate::trace;

const fn rgb(r: u8, g: u8, b: u8) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a: 1.0 }
}

const PANEL: D2D1_COLOR_F = rgb(0x0E, 0x0E, 0x12);
const TEXT: D2D1_COLOR_F = rgb(0xF4, 0xF4, 0xF6);
const TEXT_DIM: D2D1_COLOR_F = rgb(0x9A, 0x9A, 0xA6);
const ACCENT: D2D1_COLOR_F = rgb(0x34, 0xD3, 0x99);

/// 文字內容在啟動時編碼成 UTF-16 一次，之後重繪不再配置。
struct Strings {
    brand: Vec<u16>,
    title: Vec<u16>,
    subtitle: Vec<u16>,
    hint: Vec<u16>,
}

impl Strings {
    fn new() -> Self {
        let enc = |s: &str| s.encode_utf16().collect();
        Strings {
            brand: enc("Ovelo"),
            title: enc("第 1 階段原型"),
            subtitle: enc("事件驅動・GPU 合成動畫・零輪詢"),
            hint: enc("滑鼠移開即收合・按右鍵結束"),
        }
    }
}

/// 隨 DPI 改變的文字樣式。
struct TextFormats {
    brand: IDWriteTextFormat,
    title: IDWriteTextFormat,
    body: IDWriteTextFormat,
    small: IDWriteTextFormat,
}

pub struct Gfx {
    // 保留 D3D 與 D2D 裝置的參考：DirectComposition surface 依賴它們存活。
    _d3d: ID3D11Device,
    _d2d: ID2D1Device,
    dwrite: IDWriteFactory,
    pub dcomp: IDCompositionDesktopDevice,
    _target: IDCompositionTarget,
    pub visual: IDCompositionVisual2,
    pub clip: IDCompositionRectangleClip,
    /// 四條動畫：左緣、右緣、下緣、圓角。建立一次，每次動畫 Reset 後重用。
    pub anim_left: IDCompositionAnimation,
    pub anim_right: IDCompositionAnimation,
    pub anim_bottom: IDCompositionAnimation,
    pub anim_radius: IDCompositionAnimation,
    surface: Option<IDCompositionSurface>,
    brush_panel: ID2D1SolidColorBrush,
    brush_text: ID2D1SolidColorBrush,
    brush_dim: ID2D1SolidColorBrush,
    brush_accent: ID2D1SolidColorBrush,
    formats: Option<TextFormats>,
    strings: Strings,
}

fn create_d3d_device(driver: D3D_DRIVER_TYPE) -> Result<ID3D11Device> {
    let mut device = None;
    unsafe {
        D3D11CreateDevice(
            None,
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
    }
    Ok(device.expect("D3D11CreateDevice 成功但沒有回傳裝置"))
}

impl Gfx {
    pub fn new(hwnd: HWND) -> Result<Self> {
        unsafe {
            // 預設用 WARP（CPU 繪製）：我們的內容很少變動，動畫由 DWM 自己的 GPU 執行，
            // 不需要載入顯示卡驅動。OVELO_RENDERER=hardware 可強制改用 GPU（效能比較用）。
            let hardware = std::env::var_os("OVELO_RENDERER").is_some_and(|v| v == "hardware");
            let d3d = if hardware {
                create_d3d_device(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| create_d3d_device(D3D_DRIVER_TYPE_WARP))?
            } else {
                create_d3d_device(D3D_DRIVER_TYPE_WARP)?
            };
            trace::mark("建立 D3D11 裝置");
            let dxgi: IDXGIDevice = d3d.cast()?;
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d = factory.CreateDevice(&dxgi)?;
            trace::mark("建立 Direct2D 裝置");
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            trace::mark("建立 DirectWrite factory");

            let dcomp: IDCompositionDesktopDevice = DCompositionCreateDevice2(&d2d)?;
            let target = dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual = dcomp.CreateVisual()?;
            let clip = dcomp.CreateRectangleClip()?;
            visual.SetClip(&clip)?;
            target.SetRoot(&visual)?;

            // 用一個獨立的 device context 建立 brush；同一個 D2D 裝置底下的所有 context 都能共用。
            let dc = d2d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            let brush = |c: D2D1_COLOR_F| dc.CreateSolidColorBrush(&c, None);
            trace::mark("建立 DirectComposition 與 brush");

            Ok(Gfx {
                anim_left: dcomp.CreateAnimation()?,
                anim_right: dcomp.CreateAnimation()?,
                anim_bottom: dcomp.CreateAnimation()?,
                anim_radius: dcomp.CreateAnimation()?,
                brush_panel: brush(PANEL)?,
                brush_text: brush(TEXT)?,
                brush_dim: brush(TEXT_DIM)?,
                brush_accent: brush(ACCENT)?,
                _d3d: d3d,
                _d2d: d2d,
                dwrite,
                dcomp,
                _target: target,
                visual,
                clip,
                surface: None,
                formats: None,
                strings: Strings::new(),
            })
        }
    }

    fn text_format(&self, size: f32, weight: DWRITE_FONT_WEIGHT, align: DWRITE_TEXT_ALIGNMENT) -> Result<IDWriteTextFormat> {
        unsafe {
            let f = self.dwrite.CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("zh-TW"),
            )?;
            f.SetTextAlignment(align)?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            Ok(f)
        }
    }

    /// DPI 或螢幕改變時呼叫：重建 surface 與文字樣式，並畫一次靜態內容。
    /// 內容是靜態的，平常完全不重繪；展開收合只靠 clip 動畫。
    pub fn rebuild(&mut self, l: &Layout) -> Result<()> {
        let s = l.scale;
        self.formats = Some(TextFormats {
            brand: self.text_format(13.0 * s, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER)?,
            title: self.text_format(20.0 * s, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
            body: self.text_format(13.0 * s, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
            small: self.text_format(12.0 * s, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        });
        trace::mark("建立文字樣式");
        unsafe {
            let surface =
                self.dcomp.CreateSurface(l.surf_w, l.surf_h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED)?;
            self.visual.SetContent(&surface)?;
            self.visual.SetOffsetY2(l.top_gap)?;
            self.surface = Some(surface);
        }
        trace::mark("建立 surface");
        self.draw(l)?;
        trace::mark("繪製內容（含文字排版）");
        Ok(())
    }

    fn draw(&self, l: &Layout) -> Result<()> {
        let (Some(surface), Some(fmt)) = (&self.surface, &self.formats) else {
            return Ok(());
        };
        let s = l.scale;
        let st = &self.strings;
        unsafe {
            let mut offset = POINT::default();
            let dc: ID2D1DeviceContext = surface.BeginDraw(None, &mut offset)?;
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            // BeginDraw 給的是共用圖集裡的一塊，要自己加上 offset；不能用 Clear（會清到整張圖集）。
            let (ox, oy) = (offset.x as f32, offset.y as f32);
            let rect = |x0: f32, y0: f32, x1: f32, y1: f32| D2D_RECT_F {
                left: ox + x0,
                top: oy + y0,
                right: ox + x1,
                bottom: oy + y1,
            };

            // 整塊填滿面板底色（包含回彈用的邊距），形狀交給 clip 決定。
            dc.FillRectangle(&rect(0.0, 0.0, l.surf_w as f32, l.surf_h as f32), &self.brush_panel);

            // 收合時看得到的部分：綠點 + 品牌名，置中在膠囊裡。
            let c = &l.collapsed;
            let dot = 7.0 * s;
            let dot_x = c.left + 16.0 * s;
            let dot_y = (c.bottom - dot) / 2.0;
            dc.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: rect(dot_x, dot_y, dot_x + dot, dot_y + dot), radiusX: dot / 2.0, radiusY: dot / 2.0 },
                &self.brush_accent,
            );
            let text_flags = D2D1_DRAW_TEXT_OPTIONS_NONE;
            let mode = DWRITE_MEASURING_MODE_NATURAL;
            dc.DrawText(&st.brand, &fmt.brand, &rect(c.left, 0.0, c.right, c.bottom), &self.brush_text, text_flags, mode);

            // 展開後才看得到的部分。
            let e = &l.expanded;
            let x0 = e.left + 24.0 * s;
            let x1 = e.right - 24.0 * s;
            dc.DrawText(&st.title, &fmt.title, &rect(x0, 52.0 * s, x1, 84.0 * s), &self.brush_text, text_flags, mode);
            dc.DrawText(&st.subtitle, &fmt.body, &rect(x0, 86.0 * s, x1, 108.0 * s), &self.brush_dim, text_flags, mode);
            dc.DrawText(&st.hint, &fmt.small, &rect(x0, e.bottom - 40.0 * s, x1, e.bottom - 16.0 * s), &self.brush_dim, text_flags, mode);

            surface.EndDraw()?;
        }
        Ok(())
    }
}
