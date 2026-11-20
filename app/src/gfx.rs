//! 繪製管線：D3D11（WARP）→ Direct2D → DirectComposition。
//!
//! visual 結構：
//! ```text
//! root（clip 動畫 = 膠囊形狀）
//! ├─ 背景 surface：底色、品牌列、錯誤訊息
//! ├─ 模組 1 visual + surface
//! └─ 模組 2 visual + surface …
//! ```
//! 每個模組有自己的 surface，某個模組要求重繪時只重畫那一塊（CLAUDE.md 第 2 節第 2 點）。

use ovelo_api::{Align, Canvas, Color, Module, Rect, Resources, Size, TextStyle, Theme};
use windows::Win32::Foundation::{HMODULE, HWND, POINT};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
    D2D1CreateFactory, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice2, IDCompositionAnimation, IDCompositionDesktopDevice, IDCompositionRectangleClip,
    IDCompositionSurface, IDCompositionTarget, IDCompositionVisual2,
};
use windows::Win32::Graphics::DirectWrite::{DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::core::{Interface, Result};

use crate::layout::Layout;
use crate::trace;

pub struct Gfx {
    // 保留 D3D 與 D2D 裝置的參考：DirectComposition surface 依賴它們存活。
    _d3d: ID3D11Device,
    _d2d: ID2D1Device,
    /// 只用來建立 brush 等裝置資源。
    dc: ID2D1DeviceContext,
    pub res: Resources,
    pub dcomp: IDCompositionDesktopDevice,
    _target: IDCompositionTarget,
    root: IDCompositionVisual2,
    pub clip: IDCompositionRectangleClip,
    /// 四條動畫：左緣、右緣、下緣、圓角。建立一次，每次動畫 Reset 後重用。
    pub anim_left: IDCompositionAnimation,
    pub anim_right: IDCompositionAnimation,
    pub anim_bottom: IDCompositionAnimation,
    pub anim_radius: IDCompositionAnimation,
    background: Option<IDCompositionSurface>,
    /// 文字轉 UTF-16 用的共用緩衝區，長到夠大之後就不再配置。
    scratch: Vec<u16>,
}

/// 一個模組在畫面上的位置與 surface。
pub struct SlotVisual {
    visual: IDCompositionVisual2,
    surface: Option<IDCompositionSurface>,
    size: Size,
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
    pub fn new(hwnd: HWND, theme: &Theme) -> Result<Self> {
        unsafe {
            // 預設用 WARP（CPU 繪製）：內容很少變動，動畫由 DWM 自己的 GPU 執行，
            // 不需要載入顯示卡驅動。OVELO_RENDERER=hardware 可強制改用 GPU（效能比較用）。
            // 理由與實測數據見 docs/decisions.md。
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
            let dc = d2d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            trace::mark("建立 Direct2D 裝置");
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let res = Resources::new(&dc, &dwrite, theme)?;
            trace::mark("建立文字樣式與 brush");

            let dcomp: IDCompositionDesktopDevice = DCompositionCreateDevice2(&d2d)?;
            let target = dcomp.CreateTargetForHwnd(hwnd, true)?;
            let root = dcomp.CreateVisual()?;
            let clip = dcomp.CreateRectangleClip()?;
            root.SetClip(&clip)?;
            target.SetRoot(&root)?;
            trace::mark("建立 DirectComposition");

            Ok(Gfx {
                anim_left: dcomp.CreateAnimation()?,
                anim_right: dcomp.CreateAnimation()?,
                anim_bottom: dcomp.CreateAnimation()?,
                anim_radius: dcomp.CreateAnimation()?,
                _d3d: d3d,
                _d2d: d2d,
                dc,
                res,
                dcomp,
                _target: target,
                root,
                clip,
                background: None,
                scratch: Vec::with_capacity(128),
            })
        }
    }

    pub fn set_theme(&mut self, theme: &Theme) -> Result<()> {
        self.res.set_theme(&self.dc, theme)
    }

    pub fn commit(&self) -> Result<()> {
        unsafe { self.dcomp.Commit() }
    }

    /// 為模組建立一個子 visual（疊在背景上面）。
    pub fn add_slot(&self) -> Result<SlotVisual> {
        unsafe {
            let visual = self.dcomp.CreateVisual()?;
            self.root.AddVisual(&visual, true, None)?;
            Ok(SlotVisual { visual, surface: None, size: Size::default() })
        }
    }

    pub fn remove_slot(&self, slot: &SlotVisual) {
        unsafe {
            let _ = self.root.RemoveVisual(&slot.visual);
        }
    }

    /// 依新版面重建模組的 surface 與位置。內容要另外呼叫 `draw_slot`。
    pub fn place_slot(&self, slot: &mut SlotVisual, l: &Layout, rect: Rect) -> Result<()> {
        let (x, y, w, h) = l.to_px(rect);
        unsafe {
            let surface = self.dcomp.CreateSurface(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED)?;
            slot.visual.SetContent(&surface)?;
            slot.visual.SetOffsetX2(x)?;
            slot.visual.SetOffsetY2(y)?;
            slot.surface = Some(surface);
        }
        // 用實際像素大小換回 DIP：surface 因無條件進位可能比 rect 大不到 1 DIP，
        // 若只填 rect 大小，邊緣會留下一條未初始化的像素。
        slot.size = Size { w: w as f32 / l.scale, h: h as f32 / l.scale };
        Ok(())
    }

    /// 呼叫模組的 draw。Canvas 已填好背景色。
    pub fn draw_slot(&mut self, slot: &SlotVisual, l: &Layout, module: &mut dyn Module) -> Result<()> {
        let Some(surface) = &slot.surface else { return Ok(()) };
        let size = slot.size;
        self.with_canvas(surface, l, size, |canvas| {
            canvas.fill(Rect::new(0.0, 0.0, size.w, size.h), Color::Background, 0.0);
            module.draw(canvas);
        })
    }

    /// 根 visual 的背景：底色、品牌列、空狀態提示、錯誤訊息。只在排版或設定改變時重畫。
    pub fn draw_background(&mut self, l: &Layout, empty: bool, error: Option<&str>) -> Result<()> {
        unsafe {
            let surface =
                self.dcomp.CreateSurface(l.surf_w, l.surf_h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED)?;
            self.root.SetContent(&surface)?;
            self.root.SetOffsetY2(l.top_gap)?;
            self.background = Some(surface);
        }
        let surface = self.background.clone().expect("剛建立");
        let size = Size { w: l.surf_w as f32 / l.scale, h: l.surf_h as f32 / l.scale };
        let cap = l.collapsed_dip();
        let (content, footer) = (l.content, l.footer);
        self.with_canvas(&surface, l, size, |c| {
            // 整塊填滿底色（包含回彈用的邊距），形狀交給 clip 決定。
            c.fill(Rect::new(0.0, 0.0, size.w, size.h), Color::Background, 0.0);
            // 收合時看得到的部分：綠點 + 品牌名，置中在膠囊裡。
            let dot = 7.0;
            c.fill(Rect::new(cap.x + 16.0, (cap.h - dot) / 2.0, dot, dot), Color::Accent, dot / 2.0);
            c.text("Ovelo", cap, TextStyle::Label, Color::Text, Align::Center);
            if empty {
                c.text("沒有啟用任何模組：在設定檔的 [modules] enabled 加入模組", content, TextStyle::Small, Color::TextDim, Align::Center);
            }
            if let (Some(f), Some(msg)) = (footer, error) {
                c.text(msg, f, TextStyle::Small, Color::Danger, Align::Leading);
            }
        })
    }

    fn with_canvas(&mut self, surface: &IDCompositionSurface, l: &Layout, size: Size, f: impl FnOnce(&mut Canvas)) -> Result<()> {
        unsafe {
            let mut offset = POINT::default();
            let dc: ID2D1DeviceContext = surface.BeginDraw(None, &mut offset)?;
            // 設定 DPI 後，Direct2D 的單位就是 DIP；BeginDraw 給的 offset 是像素，要換算。
            let dpi = l.dpi as f32;
            dc.SetDpi(dpi, dpi);
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let mut canvas =
                Canvas::new(&dc, &self.res, offset.x as f32 / l.scale, offset.y as f32 / l.scale, size, &mut self.scratch);
            f(&mut canvas);
            surface.EndDraw()
        }
    }
}
