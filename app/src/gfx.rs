//! 繪製管線：D3D11（WARP）→ Direct2D → DirectComposition。
//!
//! visual 結構：
//! ```text
//! root（外層 clip = 膠囊形狀）
//! ├─ border：1×1 的邊框色 surface，放大鋪滿整個 root（幾乎不佔記憶體）
//! └─ content（內層 clip = 膠囊形狀內縮一個邊框寬度）
//!    ├─ 背景 surface：底色、品牌列、空狀態提示、錯誤訊息
//!    ├─ 模組 1 visual + surface
//!    ├─ 模組 2 visual + surface …
//!    └─ 即時活動 visual（只在有活動時掛上）
//! ```
//! 外層與內層 clip 用同一組彈簧軌道、差一個邊框寬度，邊框就會跟著動畫一起變形。
//! 每個模組有自己的 surface，某個模組要求重繪時只重畫那一塊（CLAUDE.md 第 2 節第 2 點）。

use ovelo_api::{Align, Canvas, Color, Module, Rect, Resources, Size, TextStyle, Theme};
use windows::Win32::Foundation::{HMODULE, HWND, POINT};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::{
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
    D2D1CreateFactory, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectComposition::{
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, DCOMPOSITION_BORDER_MODE_HARD, DCompositionCreateDevice2,
    IDCompositionAnimation, IDCompositionDesktopDevice, IDCompositionRectangleClip, IDCompositionScaleTransform,
    IDCompositionEffectGroup, IDCompositionSurface, IDCompositionSurfaceFactory, IDCompositionTarget,
    IDCompositionVisual2,
};
use windows::Win32::Graphics::DirectWrite::{DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::core::{Interface, Result};

use crate::layout::{Layout, Shape};
use crate::spring::Track;
use crate::trace;

/// 繪圖層：D3D、D2D、文字樣式與 brush，以及建立 surface 的工廠。
/// 顯示卡驅動重置時只要重建這一層；合成層（target、visual、動畫）完全不動。
struct Renderer {
    d3d: ID3D11Device,
    _d2d: ID2D1Device,
    /// 只用來建立 brush 等裝置資源。
    dc: ID2D1DeviceContext,
    res: Resources,
    /// 所有 surface 都從這裡建立，綁定在這個繪圖裝置上。
    factory: IDCompositionSurfaceFactory,
}

impl Renderer {
    fn new(dcomp: &IDCompositionDesktopDevice, theme: &Theme) -> Result<Self> {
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
            let d2d_factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d = d2d_factory.CreateDevice(&dxgi)?;
            let dc = d2d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            let factory = dcomp.CreateSurfaceFactory(&d2d)?;
            trace::mark("建立 Direct2D 裝置");
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let res = Resources::new(&dc, &dwrite, theme)?;
            trace::mark("建立文字樣式與 brush");
            Ok(Renderer { d3d, _d2d: d2d, dc, res, factory })
        }
    }

    fn surface(&self, w: u32, h: u32) -> Result<IDCompositionSurface> {
        unsafe { self.factory.CreateSurface(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED) }
    }
}

pub struct Gfx {
    r: Renderer,
    dcomp: IDCompositionDesktopDevice,
    /// 一個視窗同時只能有一個 composition target。注意：對同一個視窗重複建立 target 會洩漏
    /// （實測每次約 25 個 handle），所以裝置遺失時只重建繪圖層，不重建 target。
    target: Option<IDCompositionTarget>,
    root: IDCompositionVisual2,
    content: IDCompositionVisual2,
    border: IDCompositionVisual2,
    border_surface: Option<IDCompositionSurface>,
    border_scale: IDCompositionScaleTransform,
    clip_outer: IDCompositionRectangleClip,
    clip_inner: IDCompositionRectangleClip,
    /// 外層、內層各四條動畫（左緣、右緣、下緣、圓角）。建立一次，每次動畫 Reset 後重用。
    anims: [IDCompositionAnimation; 8],
    background: Option<IDCompositionSurface>,
    activity: SlotVisual,
    activity_attached: bool,
    /// 活動的透明度效果與閃爍動畫（面板展開時收到通知，閃兩下吸引注意）。由 DWM 執行，不佔 CPU。
    activity_fx: IDCompositionEffectGroup,
    activity_blink: IDCompositionAnimation,
    /// 文字轉 UTF-16 用的共用緩衝區，長到夠大之後就不再配置。
    scratch: Vec<u16>,
    /// 子母畫面的底與控制列，蓋在模組上面。只在偷懶模式時存在，結束就釋放。
    pip: Option<SlotVisual>,
}

/// 子母畫面控制列要顯示的內容。
pub struct PipView<'a> {
    pub pinned: bool,
    /// 偷懶模式期間收到的即時活動，顯示在控制列中間。
    pub notice: Option<(&'a str, Color)>,
}

/// 子母畫面控制列上的按鈕寬度（DIP）。核心用同樣的數字判斷點到哪個按鈕。
pub const PIP_BUTTON_W: f32 = 76.0;

/// 一個模組（或即時活動）在畫面上的位置與 surface。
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
            // 合成裝置不綁定繪圖裝置，surface 改由 Renderer 的 surface factory 建立
            let dcomp: IDCompositionDesktopDevice = DCompositionCreateDevice2(None)?;
            let r = Renderer::new(&dcomp, theme)?;
            let target = dcomp.CreateTargetForHwnd(hwnd, true)?;
            let root = dcomp.CreateVisual()?;
            let clip_outer = dcomp.CreateRectangleClip()?;
            root.SetClip(&clip_outer)?;

            // 邊框：1×1 的單色 surface 用縮放鋪滿，不用配置整張圖的記憶體
            let border = dcomp.CreateVisual()?;
            let border_scale = dcomp.CreateScaleTransform()?;
            border.SetTransform(&border_scale)?;
            border.SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR)?;
            border.SetBorderMode(DCOMPOSITION_BORDER_MODE_HARD)?;
            root.AddVisual(&border, false, None)?;

            let content = dcomp.CreateVisual()?;
            let clip_inner = dcomp.CreateRectangleClip()?;
            content.SetClip(&clip_inner)?;
            root.AddVisual(&content, true, &border)?;
            target.SetRoot(&root)?;

            let activity = SlotVisual { visual: dcomp.CreateVisual()?, surface: None, size: Size::default() };
            let activity_fx = dcomp.CreateEffectGroup()?;
            activity_fx.SetOpacity2(1.0)?;
            activity.visual.SetEffect(&activity_fx)?;
            let activity_blink = dcomp.CreateAnimation()?;
            let anims = [
                dcomp.CreateAnimation()?,
                dcomp.CreateAnimation()?,
                dcomp.CreateAnimation()?,
                dcomp.CreateAnimation()?,
                dcomp.CreateAnimation()?,
                dcomp.CreateAnimation()?,
                dcomp.CreateAnimation()?,
                dcomp.CreateAnimation()?,
            ];
            trace::mark("建立 DirectComposition");

            let mut gfx = Gfx {
                r,
                dcomp,
                target: Some(target),
                root,
                content,
                border,
                border_surface: None,
                border_scale,
                clip_outer,
                clip_inner,
                anims,
                background: None,
                activity,
                activity_attached: false,
                activity_fx,
                activity_blink,
                scratch: Vec::with_capacity(128),
                pip: None,
            };
            gfx.draw_border_color(theme.border)?;
            Ok(gfx)
        }
    }

    /// 繪圖裝置是否已失效（顯示卡驅動重置等）。只是讀一個狀態，幾乎沒有成本。
    pub fn is_lost(&self) -> bool {
        unsafe { self.r.d3d.GetDeviceRemovedReason().is_err() }
    }

    /// 只重建繪圖層。之後要呼叫端重新排版（重建背景、模組、活動的 surface）。
    pub fn recreate_renderer(&mut self, theme: &Theme) -> Result<()> {
        let old = std::mem::replace(&mut self.r, Renderer::new(&self.dcomp, theme)?);
        // 舊 surface 綁在舊裝置上，全部換掉
        self.background = None;
        self.activity.surface = None;
        self.border_surface = None;
        if let Some(pip) = &mut self.pip {
            pip.surface = None;
        }
        self.draw_border_color(theme.border)?;
        unsafe {
            if let Ok(ctx) = old.d3d.GetImmediateContext() {
                ctx.ClearState();
                ctx.Flush();
            }
        }
        Ok(())
    }

    /// 重建前呼叫：釋放這個視窗的 composition target，新的 Gfx 才能建立自己的。
    pub fn release_target(&mut self) {
        if let Some(target) = self.target.take() {
            unsafe {
                let _ = target.SetRoot(None);
                let _ = self.dcomp.Commit();
            }
        }
    }

    /// 整條管線（含合成層）都要換掉時，丟棄前盡量清理。只用在繪圖層重建也救不回來的情況
    /// （例如 DWM 重新啟動後合成裝置失效）。對同一個視窗重建 target 仍會洩漏約 25 個 handle，
    /// 但這種情況極少發生。
    pub fn dispose(mut self) {
        self.release_target();
        unsafe {
            let _ = self.content.RemoveAllVisuals();
            let _ = self.root.RemoveAllVisuals();
            let _ = self.content.SetContent(None);
            let _ = self.root.SetContent(None);
            let _ = self.root.SetClip(None);
            let _ = self.content.SetClip(None);
            self.background = None;
            self.activity.surface = None;
            let _ = self.dcomp.Commit();
            if let Ok(ctx) = self.r.d3d.GetImmediateContext() {
                ctx.ClearState();
                ctx.Flush();
            }
        }
    }

    pub fn set_theme(&mut self, theme: &Theme) -> Result<()> {
        self.r.res.set_theme(&self.r.dc, theme)?;
        self.draw_border_color(theme.border)
    }

    fn draw_border_color(&mut self, color: u32) -> Result<()> {
        if self.border_surface.is_none() {
            let surface = self.r.surface(1, 1)?;
            unsafe { self.border.SetContent(&surface)? };
            self.border_surface = Some(surface);
        }
        let surface = self.border_surface.as_ref().expect("剛建立");
        unsafe {
            let mut offset = POINT::default();
            let dc: ID2D1DeviceContext = surface.BeginDraw(None, &mut offset)?;
            dc.SetDpi(96.0, 96.0);
            let brush = dc.CreateSolidColorBrush(&ovelo_api::rgb(color), None)?;
            let (x, y) = (offset.x as f32, offset.y as f32);
            dc.FillRectangle(&D2D_RECT_F { left: x, top: y, right: x + 1.0, bottom: y + 1.0 }, &brush);
            surface.EndDraw()
        }
    }

    pub fn commit(&self) -> Result<()> {
        unsafe { self.dcomp.Commit() }
    }

    // ── 膠囊形狀 ──────────────────────────────────────────

    /// 直接把外層與內層 clip 設成指定形狀（不播動畫）。
    pub fn set_shape(&self, s: Shape, border: f32) -> Result<()> {
        set_clip_static(&self.clip_outer, s, 0.0)?;
        set_clip_static(&self.clip_inner, s, border)
    }

    /// 用四條軌道（左、右、下、圓角）播放動畫；內層自動內縮一個邊框寬度。
    pub fn animate_shape(&self, tracks: &[Track; 4], border: f32) -> Result<()> {
        let b = border;
        let offsets = [0.0, 0.0, 0.0, 0.0, b, -b, -b, -b];
        for (i, anim) in self.anims.iter().enumerate() {
            tracks[i % 4].write_to(anim, offsets[i])?;
        }
        unsafe {
            for (clip, a, top) in [(&self.clip_outer, &self.anims[0..4], 0.0), (&self.clip_inner, &self.anims[4..8], b)] {
                clip.SetTop2(top)?;
                clip.SetLeft(&a[0])?;
                clip.SetRight(&a[1])?;
                clip.SetBottom(&a[2])?;
                let r = &a[3];
                clip.SetTopLeftRadiusX(r)?;
                clip.SetTopLeftRadiusY(r)?;
                clip.SetTopRightRadiusX(r)?;
                clip.SetTopRightRadiusY(r)?;
                clip.SetBottomLeftRadiusX(r)?;
                clip.SetBottomLeftRadiusY(r)?;
                clip.SetBottomRightRadiusX(r)?;
                clip.SetBottomRightRadiusY(r)?;
            }
        }
        Ok(())
    }

    // ── 模組 ──────────────────────────────────────────────

    /// 為模組建立一個子 visual（疊在背景上面）。
    pub fn add_slot(&self) -> Result<SlotVisual> {
        unsafe {
            let visual = self.dcomp.CreateVisual()?;
            self.content.AddVisual(&visual, true, None)?;
            Ok(SlotVisual { visual, surface: None, size: Size::default() })
        }
    }

    pub fn remove_slot(&self, slot: &SlotVisual) {
        unsafe {
            let _ = self.content.RemoveVisual(&slot.visual);
        }
    }

    /// 依新版面重建模組的 surface 與位置。內容要另外呼叫 `draw_slot`。
    pub fn place_slot(&self, slot: &mut SlotVisual, l: &Layout, rect: Rect) -> Result<()> {
        let (x, y, w, h) = l.to_px(rect);
        unsafe {
            let surface = self.r.surface(w, h)?;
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
        let Some(surface) = slot.surface.clone() else { return Ok(()) };
        let size = slot.size;
        self.with_canvas(&surface, l, size, |canvas| {
            canvas.fill(Rect::new(0.0, 0.0, size.w, size.h), Color::Background, 0.0);
            module.draw(canvas);
        })
    }

    // ── 即時活動 ──────────────────────────────────────────

    /// 依版面建立活動的 surface（內容另外畫）。
    pub fn place_activity(&mut self, l: &Layout) -> Result<()> {
        let mut slot = SlotVisual { visual: self.activity.visual.clone(), surface: None, size: Size::default() };
        self.place_slot(&mut slot, l, l.activity_dip())?;
        self.activity = slot;
        Ok(())
    }

    /// 畫活動內容。`prominent`：面板展開時用醒目的標籤樣式（彩色外框的膠囊），
    /// 否則（收合時膠囊本身就拉長了）用簡潔樣式。
    pub fn draw_activity(&mut self, l: &Layout, text: &str, dot: Color, prominent: bool) -> Result<()> {
        let Some(surface) = self.activity.surface.clone() else { return Ok(()) };
        let size = self.activity.size;
        self.with_canvas(&surface, l, size, |c| {
            c.fill(Rect::new(0.0, 0.0, size.w, size.h), Color::Background, 0.0);
            if prominent {
                let (x, y, h) = (6.0, 4.0, size.h - 8.0);
                let w = size.w - 12.0;
                c.fill(Rect::new(x, y, w, h), dot, h / 2.0);
                c.fill(Rect::new(x + 1.5, y + 1.5, w - 3.0, h - 3.0), Color::Surface, (h - 3.0) / 2.0);
            }
            let d = 7.0;
            c.fill(Rect::new(16.0, (size.h - d) / 2.0, d, d), dot, d / 2.0);
            c.text(text, Rect::new(32.0, 0.0, size.w - 48.0, size.h), TextStyle::Label, Color::Text, Align::Leading);
        })
    }

    /// 活動閃兩下（透明度 0.2 ↔ 1），約 0.6 秒，由 DWM 執行。不提交。
    pub fn blink_activity(&self) -> Result<()> {
        let a = &self.activity_blink;
        let (lo, hi, step) = (0.2f32, 1.0f32, 0.15f64);
        let slope = (hi - lo) / step as f32;
        unsafe {
            a.Reset()?;
            a.AddCubic(0.0, hi, -slope, 0.0, 0.0)?;
            a.AddCubic(step, lo, slope, 0.0, 0.0)?;
            a.AddCubic(step * 2.0, hi, -slope, 0.0, 0.0)?;
            a.AddCubic(step * 3.0, lo, slope, 0.0, 0.0)?;
            a.End(step * 4.0, hi)?;
            self.activity_fx.SetOpacity(a)
        }
    }

    /// 掛上或拿掉活動 visual（不提交）。
    pub fn show_activity(&mut self, show: bool) -> Result<()> {
        if show == self.activity_attached {
            return Ok(());
        }
        unsafe {
            if show {
                self.content.AddVisual(&self.activity.visual, true, None)?;
            } else {
                self.content.RemoveVisual(&self.activity.visual)?;
            }
        }
        self.activity_attached = show;
        Ok(())
    }

    // ── 子母畫面 ──────────────────────────────────────────

    /// 依版面建立（或重建）子母畫面的底，疊在所有模組與即時活動上面。內容另外畫。不提交。
    pub fn place_pip(&mut self, l: &Layout) -> Result<()> {
        let Some(p) = l.pip else { return Ok(()) };
        if self.pip.is_none() {
            let visual = unsafe { self.dcomp.CreateVisual()? };
            unsafe { self.content.AddVisual(&visual, true, None)? };
            self.pip = Some(SlotVisual { visual, surface: None, size: Size::default() });
        }
        let mut slot = self.pip.take().expect("剛確認過");
        let result = self.place_slot(&mut slot, l, p.panel);
        self.pip = Some(slot);
        result
    }

    /// 畫子母畫面的底（影片由 DWM 縮圖蓋在上面）與下方的控制列。不提交。
    pub fn draw_pip(&mut self, l: &Layout, view: &PipView) -> Result<()> {
        let (Some(p), Some(slot)) = (l.pip, &self.pip) else { return Ok(()) };
        let Some(surface) = slot.surface.clone() else { return Ok(()) };
        let size = slot.size;
        // 控制列相對於底的位置
        let bar = Rect::new(p.bar.x - p.panel.x, p.bar.y - p.panel.y, p.bar.w, p.bar.h);
        self.with_canvas(&surface, l, size, |c| {
            c.fill(Rect::new(0.0, 0.0, size.w, size.h), Color::Background, 0.0);
            let left = Rect::new(bar.x, bar.y, PIP_BUTTON_W, bar.h);
            let right = Rect::new(bar.x + bar.w - PIP_BUTTON_W, bar.y, PIP_BUTTON_W, bar.h);
            c.text("重新框選", left, TextStyle::Small, Color::TextDim, Align::Leading);
            c.text("關閉", right, TextStyle::Small, Color::TextDim, Align::Trailing);
            let middle = Rect::new(left.x + left.w, bar.y, bar.w - 2.0 * PIP_BUTTON_W, bar.h);
            match view.notice {
                Some((text, dot)) => {
                    let d = 7.0;
                    c.fill(Rect::new(middle.x, middle.y + (middle.h - d) / 2.0, d, d), dot, d / 2.0);
                    let t = Rect::new(middle.x + 14.0, middle.y, middle.w - 14.0, middle.h);
                    c.text(text, t, TextStyle::Label, Color::Text, Align::Leading);
                }
                None => {
                    let hint = if view.pinned { "已固定・再點一下回到動態島" } else { "點一下畫面固定" };
                    c.text(hint, middle, TextStyle::Small, Color::TextDim, Align::Center);
                }
            }
        })
    }

    /// 拿掉子母畫面的底並釋放 surface。不提交。
    pub fn remove_pip(&mut self) {
        if let Some(slot) = self.pip.take() {
            unsafe {
                let _ = self.content.RemoveVisual(&slot.visual);
            }
        }
    }

    // ── 背景 ──────────────────────────────────────────────

    /// 背景：底色、品牌列、空狀態提示、錯誤訊息；並更新邊框大小。只在排版或設定改變時重畫。
    pub fn draw_background(&mut self, l: &Layout, empty: bool, error: Option<&str>) -> Result<()> {
        let surface = unsafe {
            let surface = self.r.surface(l.surf_w, l.surf_h)?;
            self.content.SetContent(&surface)?;
            self.root.SetOffsetY2(l.top_gap)?;
            self.border_scale.SetScaleX2(l.surf_w as f32)?;
            self.border_scale.SetScaleY2(l.surf_h as f32)?;
            surface
        };
        self.background = Some(surface.clone());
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
                Canvas::new(&dc, &self.r.res, offset.x as f32 / l.scale, offset.y as f32 / l.scale, size, &mut self.scratch);
            f(&mut canvas);
            surface.EndDraw()
        }
    }
}

fn set_clip_static(clip: &IDCompositionRectangleClip, s: Shape, inset: f32) -> Result<()> {
    let r = (s.radius - inset).max(0.0);
    unsafe {
        clip.SetTop2(inset)?;
        clip.SetLeft2(s.left + inset)?;
        clip.SetRight2(s.right - inset)?;
        clip.SetBottom2(s.bottom - inset)?;
        clip.SetTopLeftRadiusX2(r)?;
        clip.SetTopLeftRadiusY2(r)?;
        clip.SetTopRightRadiusX2(r)?;
        clip.SetTopRightRadiusY2(r)?;
        clip.SetBottomLeftRadiusX2(r)?;
        clip.SetBottomLeftRadiusY2(r)?;
        clip.SetBottomRightRadiusX2(r)?;
        clip.SetBottomRightRadiusY2(r)?;
    }
    Ok(())
}
