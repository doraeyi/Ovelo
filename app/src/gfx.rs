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
//!    ├─ 即時活動 visual（只在有活動時掛上）
//!    └─ 大型即時活動（卡片）visual（只在顯示時存在，收回後連 surface 一起釋放）
//! ```
//! 外層與內層 clip 用同一組彈簧軌道、差一個邊框寬度，邊框就會跟著動畫一起變形。
//! 每個模組有自己的 surface，某個模組要求重繪時只重畫那一塊（CLAUDE.md 第 2 節第 2 點）。

use ovelo_api::{Align, Canvas, Color, Intro, Module, Rect, Resources, Size, TextStyle, Theme};
use windows::Win32::Foundation::{HMODULE, HWND, POINT};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::{
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
    D2D1CreateFactory, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectComposition::{
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, DCOMPOSITION_BORDER_MODE_HARD, DCOMPOSITION_BORDER_MODE_SOFT,
    DCompositionCreateDevice2,
    IDCompositionAnimation, IDCompositionDesktopDevice, IDCompositionEffectGroup, IDCompositionRectangleClip,
    IDCompositionScaleTransform, IDCompositionSurface, IDCompositionSurfaceFactory, IDCompositionTarget,
    IDCompositionVisual2,
};
use windows::Win32::Graphics::DirectWrite::{DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::core::{Interface, Result};

use crate::layout::{Layout, NOTICE_PAD, Shape};
use crate::spring::{Spring, Track};
use crate::trace;

/// 繪圖層：D3D、D2D、文字樣式與 brush，以及建立 surface 的工廠。
/// 顯示卡驅動重置時只要重建這一層；合成層（target、visual、動畫）完全不動。
struct Renderer {
    d3d: ID3D11Device,
    d2d: ID2D1Device,
    /// 只用來建立 brush 等裝置資源。
    dc: ID2D1DeviceContext,
    res: Resources,
    /// 所有 surface 都從這裡建立，綁定在這個繪圖裝置上。
    factory: IDCompositionSurfaceFactory,
}

/// 建立繪圖用的 D3D11 裝置。
///
/// 預設用 WARP（CPU 繪製）：內容很少變動，動畫由 DWM 自己的 GPU 執行，
/// 不需要載入顯示卡驅動。OVELO_RENDERER=hardware 可強制改用 GPU（效能比較用）。
/// 理由與實測數據見 docs/decisions.md。
fn renderer_device() -> Result<ID3D11Device> {
    let hardware = std::env::var_os("OVELO_RENDERER").is_some_and(|v| v == "hardware");
    if hardware {
        create_d3d_device(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| create_d3d_device(D3D_DRIVER_TYPE_WARP))
    } else {
        create_d3d_device(D3D_DRIVER_TYPE_WARP)
    }
}

/// 繪圖裝置裡和合成裝置無關的部分：D3D11、Direct2D、文字樣式與 brush。
struct Device {
    d3d: ID3D11Device,
    d2d: ID2D1Device,
    dc: ID2D1DeviceContext,
    res: Resources,
}

impl Device {
    fn new(theme: &Theme) -> Result<Self> {
        Self::build(|| Some(*theme)).and_then(|d| d.ok_or_else(windows::core::Error::empty))
    }

    /// `theme` 在建好 D3D／D2D／DirectWrite 之後才呼叫（背景建立時，這段期間主執行緒在讀設定檔）。
    /// 回傳 None 代表拿不到主題（主執行緒已放棄），直接收工。
    fn build(theme: impl FnOnce() -> Option<Theme>) -> Result<Option<Self>> {
        unsafe {
            let d3d = renderer_device()?;
            trace::mark("建立 D3D11 裝置");
            let dxgi: IDXGIDevice = d3d.cast()?;
            let d2d_factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d = d2d_factory.CreateDevice(&dxgi)?;
            let dc = d2d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            trace::mark("建立 Direct2D 裝置");
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let Some(theme) = theme() else { return Ok(None) };
            let res = Resources::new(&dc, &dwrite, &theme)?;
            trace::mark("建立文字樣式與 brush");
            Ok(Some(Device { d3d, d2d, dc, res }))
        }
    }
}

/// 把 [`Device`] 從背景執行緒交給主執行緒。
struct Handoff(Device);
// SAFETY: 這是所有權移交，不是共用：背景執行緒建好後就不再碰這些物件，主執行緒 join 之後才開始用。
// D3D11 裝置本身可跨執行緒；Direct2D（單執行緒 factory）與 DirectWrite 物件沒有執行緒綁定，
// 只要求同一時間只有一個執行緒使用，移交後只在主執行緒使用。
unsafe impl Send for Handoff {}

/// 啟動時在背景執行緒先建立繪圖裝置（D3D11 WARP、Direct2D、文字樣式，合計約 35 ms），
/// 和讀取設定檔、建立視窗（本機約 60 ms 外部延遲）同時進行。實測見 docs/decisions.md。
/// 主題顏色要等設定檔讀完才知道，用 [`DevicePrefetch::set_theme`] 傳過去，背景建 brush 前才等它。
pub struct DevicePrefetch {
    thread: std::thread::JoinHandle<Option<Handoff>>,
    theme: std::sync::mpsc::SyncSender<Theme>,
}

impl DevicePrefetch {
    pub fn spawn() -> Option<Self> {
        let (theme, rx) = std::sync::mpsc::sync_channel::<Theme>(1);
        std::thread::Builder::new()
            .name("ovelo-device".into())
            .spawn(move || Device::build(|| rx.recv().ok()).ok().flatten().map(Handoff))
            .ok()
            .map(|thread| DevicePrefetch { thread, theme })
    }

    pub fn set_theme(&self, theme: Theme) {
        let _ = self.theme.try_send(theme);
    }

    /// 等背景建好並取回；背景失敗就回傳 None，由呼叫端在主執行緒再建一次。
    fn take(self) -> Option<Device> {
        // 萬一還沒傳主題（不應該發生），關掉通道讓背景收工，不會卡住
        drop(self.theme);
        self.thread.join().ok().flatten().map(|h| h.0)
    }
}

impl Renderer {
    fn new(dcomp: &IDCompositionDesktopDevice, theme: &Theme, prefetched: Option<DevicePrefetch>) -> Result<Self> {
        let Device { d3d, d2d, dc, res } = match prefetched.and_then(DevicePrefetch::take) {
            Some(d) => d,
            None => Device::new(theme)?,
        };
        trace::mark("取得繪圖裝置");
        let factory = unsafe { dcomp.CreateSurfaceFactory(&d2d)? };
        Ok(Renderer { d3d, d2d, dc, res, factory })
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
    /// 收合膠囊右側的標記（輸入法「中／英」等）。獨立的小 surface，改變時只重畫這一塊。
    badge: SlotVisual,
    /// 標記的水平位置（像素）：平常、即時活動顯示時。
    badge_x: (f32, f32),
    activity_right: f32,
    /// 大型即時活動（卡片）。只在顯示期間存在，收回後整個釋放，閒置時不佔 surface 記憶體。
    rich: Option<SlotVisual>,
    rich_layers: Vec<LayerVisual>,
    /// 右下角卡片視窗的合成內容（只在顯示期間存在）。
    corner: Option<CornerGfx>,
    /// 副螢幕儀表板的合成內容（只在 `[dashboard] enabled` 時存在）。
    dash: Option<DashGfx>,
    /// 文字轉 UTF-16 用的共用緩衝區，長到夠大之後就不再配置。
    scratch: Vec<u16>,
}

/// 右下角卡片視窗：自己的 target、圓角 clip、卡片 visual（位移＋透明度動畫，由 DWM 執行）。
struct CornerGfx {
    target: IDCompositionTarget,
    root: IDCompositionVisual2,
    card: IDCompositionVisual2,
    surface: IDCompositionSurface,
    fx: IDCompositionEffectGroup,
    slide: IDCompositionAnimation,
    fade: IDCompositionAnimation,
    size: Size,
    dpi: u32,
    height_px: f32,
    layers: Vec<LayerVisual>,
}

/// 副螢幕儀表板：自己的 target、1×1 底色放大鋪滿、每個模組一個 visual + surface（以放大後的 DPI 畫）。
struct DashGfx {
    target: IDCompositionTarget,
    root: IDCompositionVisual2,
    _bg: IDCompositionSurface,
    _bg_scale: IDCompositionScaleTransform,
    slots: Vec<(IDCompositionSurface, Size)>,
    dpi: u32,
}

/// 卡片上的一個零件（模組的 `activity_layers`）：自己的 visual 與 surface，進場動畫物件留著直到卡片收掉。
struct LayerVisual {
    visual: IDCompositionVisual2,
    _surface: IDCompositionSurface,
    _anims: Vec<windows::core::IUnknown>,
}

/// 一個模組（或即時活動）在畫面上的位置與 surface。
/// 背景上要畫的東西（品牌列、頁面點點、圖釘、提示、錯誤訊息）。
#[derive(Clone, Copy)]
pub struct Backdrop<'a> {
    /// 目前頁面沒有模組：顯示提示文字。
    pub empty: bool,
    pub error: Option<&'a str>,
    pub pinned: bool,
    /// 各頁面點點的顏色（0xRRGGBB）；只有一頁時就是原本的單一綠點。空的就不畫點點。
    pub dots: &'a [u32],
    /// 膠囊中間的文字（設定檔 `[capsule] label`），空字串就不畫。
    pub label: &'a str,
    /// `label` 是模組提供的一行字（歌名）：避開左邊的點點與右邊的標記，用小字、靠左。
    pub caption: bool,
    /// `label` 是時間：放不下就不畫，切成「15…」會看錯。
    pub time: bool,
    /// 目前的標記文字：標記較寬時，膠囊中間的文字要讓位（標記本身由 [`Gfx::draw_badge`] 畫）。
    pub badge: &'a str,
    pub page: usize,
}

pub struct SlotVisual {
    visual: IDCompositionVisual2,
    surface: Option<IDCompositionSurface>,
    size: Size,
    /// 模組區塊的底層 visual（[`ovelo_api::Backdrop`]），只有模組的區塊有；沒有內容時不佔記憶體。
    backdrop: Option<(IDCompositionVisual2, IDCompositionRectangleClip)>,
    /// 底層 visual（整張卡片）的像素大小。
    px: (u32, u32),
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
    /// `prefetched`：啟動時在背景先建好的 D3D11 裝置（見 [`DevicePrefetch`]），沒有就當場建立。
    pub fn new(hwnd: HWND, theme: &Theme, prefetched: Option<DevicePrefetch>) -> Result<Self> {
        unsafe {
            // 合成裝置不綁定繪圖裝置，surface 改由 Renderer 的 surface factory 建立
            let dcomp: IDCompositionDesktopDevice = DCompositionCreateDevice2(None)?;
            let r = Renderer::new(&dcomp, theme, prefetched)?;
            let target = dcomp.CreateTargetForHwnd(hwnd, true)?;
            let root = dcomp.CreateVisual()?;
            let clip_outer = dcomp.CreateRectangleClip()?;
            root.SetClip(&clip_outer)?;
            // 預設的圓角裁切沒有反鋸齒；子 visual 沿用這個設定
            root.SetBorderMode(DCOMPOSITION_BORDER_MODE_SOFT)?;

            // 邊框：1×1 的單色 surface 用縮放鋪滿，不用配置整張圖的記憶體
            let border = dcomp.CreateVisual()?;
            let border_scale = dcomp.CreateScaleTransform()?;
            border.SetTransform(&border_scale)?;
            border.SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR)?;
            root.AddVisual(&border, false, None)?;

            let content = dcomp.CreateVisual()?;
            let clip_inner = dcomp.CreateRectangleClip()?;
            content.SetClip(&clip_inner)?;
            root.AddVisual(&content, true, &border)?;
            target.SetRoot(&root)?;

            let activity = SlotVisual { visual: dcomp.CreateVisual()?, surface: None, size: Size::default(), backdrop: None, px: (0, 0) };
            let activity_fx = dcomp.CreateEffectGroup()?;
            activity_fx.SetOpacity2(1.0)?;
            activity.visual.SetEffect(&activity_fx)?;
            let activity_blink = dcomp.CreateAnimation()?;
            // 標記在建立時就掛上，之後才掛的活動 visual 會疊在它上面（活動拉長時蓋住標記）
            let badge = SlotVisual { visual: dcomp.CreateVisual()?, surface: None, size: Size::default(), backdrop: None, px: (0, 0) };
            content.AddVisual(&badge.visual, true, None)?;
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
                badge,
                badge_x: (0.0, 0.0),
                activity_right: 16.0,
                scratch: Vec::with_capacity(128),
                rich: None,
                rich_layers: Vec::new(),
                corner: None,
                dash: None,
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
        let old = std::mem::replace(&mut self.r, Renderer::new(&self.dcomp, theme, None)?);
        // 舊 surface 綁在舊裝置上，全部換掉
        self.background = None;
        self.activity.surface = None;
        self.badge.surface = None;
        self.border_surface = None;
        self.hide_rich();
        // 卡片視窗的 surface 也綁在舊裝置上：直接收掉（呼叫端負責銷毀視窗）
        self.close_corner();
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
            self.badge.surface = None;
            self.rich = None;
            self.corner = None;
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
            for (clip, a, top) in [(&self.clip_outer, &self.anims[0..4], 0.0), (&self.clip_inner, &self.anims[4..8], b)]
            {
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
            // 底層 visual 放最下面，模組 visual 緊貼在它上面
            let backdrop = self.dcomp.CreateVisual()?;
            self.content.AddVisual(&backdrop, true, None)?;
            let clip = self.dcomp.CreateRectangleClip()?;
            backdrop.SetClip(&clip)?;
            let visual = self.dcomp.CreateVisual()?;
            self.content.AddVisual(&visual, true, &backdrop)?;
            Ok(SlotVisual { visual, surface: None, size: Size::default(), backdrop: Some((backdrop, clip)), px: (0, 0) })
        }
    }

    pub fn remove_slot(&self, slot: &SlotVisual) {
        unsafe {
            let _ = self.content.RemoveVisual(&slot.visual);
            if let Some((b, _)) = &slot.backdrop {
                let _ = self.content.RemoveVisual(b);
            }
        }
    }

    /// 給模組的底層 visual（區塊還沒排版時沒有）。
    pub fn backdrop(&self, slot: &SlotVisual) -> Option<ovelo_api::Backdrop> {
        let (visual, _) = slot.backdrop.as_ref()?;
        if slot.px.0 == 0 {
            return None;
        }
        Some(ovelo_api::Backdrop { device: self.dcomp.clone(), visual: visual.clone(), width: slot.px.0, height: slot.px.1 })
    }

    /// 模組不在目前的頁面：拿掉內容並釋放 surface（不佔記憶體），切回來時 `place_slot` 再建。
    pub fn park_slot(&self, slot: &mut SlotVisual) -> Result<()> {
        unsafe { slot.visual.SetContent(None)? };
        slot.surface = None;
        Ok(())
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

    /// 把模組的底層 visual 放到它的卡片上（`card` 是整張等高卡片，可能比模組高）。
    pub fn place_backdrop(&self, slot: &mut SlotVisual, l: &Layout, card: Rect) -> Result<()> {
        let (x, y, w, h) = l.to_px(card);
        unsafe {
            if let Some((b, clip)) = &slot.backdrop {
                b.SetOffsetX2(x)?;
                b.SetOffsetY2(y)?;
                // 與模組卡片同樣的圓角（14 DIP）
                let r = 14.0 * l.scale;
                clip.SetLeft2(0.0)?;
                clip.SetTop2(0.0)?;
                clip.SetRight2(w as f32)?;
                clip.SetBottom2(h as f32)?;
                clip.SetTopLeftRadiusX2(r)?;
                clip.SetTopLeftRadiusY2(r)?;
                clip.SetTopRightRadiusX2(r)?;
                clip.SetTopRightRadiusY2(r)?;
                clip.SetBottomLeftRadiusX2(r)?;
                clip.SetBottomLeftRadiusY2(r)?;
                clip.SetBottomRightRadiusX2(r)?;
                clip.SetBottomRightRadiusY2(r)?;
            }
        }
        slot.px = (w, h);
        Ok(())
    }

    /// 呼叫模組的 draw。surface 先清成透明：模組底下是背景上的等高卡片（`Layout::cards`），
    /// 模組卡片的圓角與邊緣要透出同色的卡片，不能填面板底色，否則會看到一條接縫。
    pub fn draw_slot(&mut self, slot: &SlotVisual, l: &Layout, module: &mut dyn Module) -> Result<()> {
        let Some(surface) = slot.surface.clone() else {
            return Ok(());
        };
        let size = slot.size;
        self.with_canvas(&surface, l, size, |canvas| {
            unsafe { canvas.d2d().Clear(Some(&windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F::default())) };
            module.draw(canvas);
        })
    }

    // ── 即時活動 ──────────────────────────────────────────

    /// 依版面建立活動的 surface（內容另外畫）。
    pub fn place_activity(&mut self, l: &Layout) -> Result<()> {
        let mut slot = SlotVisual { visual: self.activity.visual.clone(), surface: None, size: Size::default(), backdrop: None, px: (0, 0) };
        self.place_slot(&mut slot, l, l.activity_dip())?;
        self.activity = slot;
        Ok(())
    }

    /// 畫活動內容。`prominent`：面板展開時用醒目的標籤樣式（彩色外框的膠囊），
    /// 否則（收合時膠囊本身就拉長了）用簡潔樣式。
    pub fn draw_activity(&mut self, l: &Layout, text: &str, dot: Color, prominent: bool) -> Result<()> {
        let Some(surface) = self.activity.surface.clone() else {
            return Ok(());
        };
        let size = self.activity.size;
        let right = self.activity_right;
        let inset = if prominent { l.notice_inset() } else { 0.0 };
        self.with_canvas(&surface, l, size, |c| {
            // 右邊讓出來的地方保持透明，才看得到底下的圖釘
            unsafe { c.d2d().Clear(Some(&windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F::default())) };
            let cover = if inset > 0.0 { size.w - inset - NOTICE_PAD } else { size.w };
            c.fill(Rect::new(0.0, 0.0, cover, size.h), Color::Background, 0.0);
            if prominent {
                let (x, y, h) = (NOTICE_PAD + inset, 4.0, size.h - 8.0);
                let w = size.w - 2.0 * x;
                c.fill(Rect::new(x, y, w, h), dot, h / 2.0);
                c.fill(Rect::new(x + 1.5, y + 1.5, w - 3.0, h - 3.0), Color::Surface, (h - 3.0) / 2.0);
            }
            let d = 7.0;
            c.fill(Rect::new(16.0 + inset, (size.h - d) / 2.0, d, d), dot, d / 2.0);
            let w = size.w - 2.0 * inset - 32.0 - right;
            c.text(text, Rect::new(32.0 + inset, 0.0, w, size.h), TextStyle::Label, Color::Text, Align::Leading);
        })?;
        self.badge_x.1 = l.to_px(l.badge_in_activity_dip()).0 - (inset * l.scale).round();
        self.move_badge()
    }

    /// 活動閃兩下（透明度 0.2 ↔ 1），約 0.6 秒，由 DWM 執行。不提交。系統關掉動畫效果時不閃。
    pub fn blink_activity(&self) -> Result<()> {
        if !crate::spring::motion_on() {
            return Ok(());
        }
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
        self.move_badge()
    }

    // ── 大型即時活動（卡片）────────────────────────────────

    /// 顯示（或重畫）卡片：第一次時建立 visual 與 surface，呼叫模組的 `draw_activity`，掛在最上層。不提交。
    pub fn show_rich(&mut self, l: &Layout, module: &mut dyn Module, spring: Spring) -> Result<()> {
        let first = self.rich.is_none();
        if first {
            let mut slot =
                unsafe { SlotVisual { visual: self.dcomp.CreateVisual()?, surface: None, size: Size::default(), backdrop: None, px: (0, 0) } };
            self.place_slot(&mut slot, l, l.rich_dip())?;
            // 沒有參考 visual 時，insertAbove = false 才是放在所有兄弟之上（true 反而是最底層），
            // 卡片要蓋住面板模組與收合膠囊上的標記
            unsafe { self.content.AddVisual(&slot.visual, false, None)? };
            self.rich = Some(slot);
        }
        let slot = self.rich.as_ref().expect("剛建立");
        let parent = slot.visual.clone();
        let (Some(surface), size) = (slot.surface.clone(), slot.size) else {
            return Ok(());
        };
        self.with_canvas(&surface, l, size, |c| {
            c.fill(Rect::new(0.0, 0.0, size.w, size.h), Color::Background, 0.0);
            module.draw_activity(c);
        })?;
        remove_layers(&parent, &mut self.rich_layers);
        self.rich_layers = self.build_layers(&parent, l.dpi, module, first.then_some(spring))?;
        Ok(())
    }

    /// 拿掉卡片並釋放 surface（不提交）。
    pub fn hide_rich(&mut self) {
        self.rich_layers.clear();
        if let Some(slot) = self.rich.take() {
            unsafe {
                let _ = self.content.RemoveVisual(&slot.visual);
            }
        }
    }

    // ── 標記 ──────────────────────────────────────────────

    /// 依版面建立標記的 surface（內容另外畫）。
    pub fn place_badge(&mut self, l: &Layout) -> Result<()> {
        let mut slot = SlotVisual { visual: self.badge.visual.clone(), surface: None, size: Size::default(), backdrop: None, px: (0, 0) };
        self.place_slot(&mut slot, l, l.badge_dip())?;
        self.badge = slot;
        self.badge_x = (l.to_px(l.badge_dip()).0, l.to_px(l.badge_in_activity_dip()).0);
        self.move_badge()
    }

    /// 即時活動顯示時標記在它的最右邊，其他時候在收合膠囊的右側。不提交。
    fn move_badge(&self) -> Result<()> {
        let x = if self.activity_attached { self.badge_x.1 } else { self.badge_x.0 };
        unsafe { self.badge.visual.SetOffsetX2(x)? };
        Ok(())
    }

    /// 即時活動的文字右邊留給標記的寬度（DIP）。改變時活動要重畫。
    pub fn activity_right(&self) -> f32 {
        self.activity_right
    }

    /// 畫標記（不提交）。底色透明：空字串時整塊透明，等於不顯示。
    /// 不能填不透明底色：標記疊在即時活動上面，面板展開時活動標籤會經過這個位置，會被蓋出一塊黑色。
    pub fn draw_badge(&mut self, l: &Layout, text: &str) -> Result<()> {
        let Some(surface) = self.badge.surface.clone() else {
            return Ok(());
        };
        self.activity_right = l.activity_right(text);
        let size = self.badge.size;
        self.with_canvas(&surface, l, size, |c| {
            unsafe { c.d2d().Clear(Some(&windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F::default())) };
            if !text.is_empty() {
                let h = 22.0;
                let w = l.badge_w(text);
                let chip = Rect::new(size.w - w, (size.h - h) / 2.0, w, h);
                c.fill(chip, Color::Surface, 8.0);
                // Segoe Fluent Icons 的字元（私用區 U+E000–U+F8FF）：用圖示字型、紅色（隱私指示燈：麥克風／鏡頭使用中）
                if text.chars().next().is_some_and(|ch| ('\u{E000}'..='\u{F8FF}').contains(&ch)) {
                    c.text(text, chip, TextStyle::Icon, Color::Danger, Align::Center);
                } else {
                    c.text(text, chip, TextStyle::Label, Color::Text, Align::Center);
                }
            }
        })
    }

    // ── 背景 ──────────────────────────────────────────────

    /// 背景：底色、品牌列、空狀態提示、錯誤訊息；並更新邊框大小。只在排版或設定改變時重畫。
    /// `pinned`：面板被使用者固定住時，右上角畫一個圖釘。
    /// `dots`：各頁面點點的顏色（0xRRGGBB），`page`：目前的頁面。只有一頁時就是原本的單一綠點。
    /// 背景只在排版、固定、切換頁面時重畫（使用者操作才發生，不在每幀的路徑上），
    /// 點點顏色由設定檔決定、數量不定，所以在這裡建一支 brush 重複 SetColor，和 draw_border_color 同樣做法。
    pub fn draw_background(&mut self, l: &Layout, b: &Backdrop) -> Result<()> {
        let Backdrop { empty, error, pinned, dots, page, label, caption, time, badge } = *b;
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
            if let Ok(brush) = unsafe { c.d2d().CreateSolidColorBrush(&ovelo_api::rgb(0), None) } {
                let (ox, oy) = c.origin();
                for (i, &color) in dots.iter().enumerate() {
                    let d = l.dot_dip(i);
                    // 目前的頁面實心；其他頁面淡一點，看得出有幾頁又不搶眼
                    let mut rgba = ovelo_api::rgb(color);
                    if i != page {
                        rgba.a = 0.35;
                    }
                    let r = crate::layout::DOT / 2.0;
                    unsafe {
                        brush.SetColor(&rgba);
                        let rect = D2D_RECT_F { left: ox + d.x, top: oy + d.y, right: ox + d.x + d.w, bottom: oy + d.y + d.h };
                        c.d2d().FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect, radiusX: r, radiusY: r }, &brush);
                    }
                }
            }
            if !label.is_empty() {
                let left = if dots.is_empty() { 14.0 } else { l.dot_dip(dots.len() - 1).x - cap.x + crate::layout::DOT + 8.0 };
                let style = if caption { TextStyle::Small } else { TextStyle::Label };
                let rect = l.caption_dip(left, badge, label, !caption);
                if !time || crate::layout::text_width(label) <= rect.w {
                    c.text(label, rect, style, Color::Text, Align::Center);
                }
            }
            // 模組卡片：同一列等高，模組畫在上面（顏色相同，看起來就是一張卡片）
            for &card in &l.cards {
                c.fill(card, Color::Surface, crate::layout::CARD_RADIUS);
            }
            // Segoe Fluent Icons「Settings」：打開設定視窗
            c.text("\u{E713}", l.gear_dip(), TextStyle::Icon, Color::TextDim, Align::Center);
            if pinned {
                // Segoe Fluent Icons「Pinned」，放在面板右上角、與品牌列同高
                let pin = l.pin_dip();
                c.text("\u{E840}", pin, TextStyle::Icon, Color::Accent, Align::Center);
            }
            if empty {
                c.text(
                    "這個模式還沒有模組：按右上角的齒輪，把模組拖進來",
                    content,
                    TextStyle::Small,
                    Color::TextDim,
                    Align::Center,
                );
            }
            if let (Some(f), Some(msg)) = (footer, error) {
                c.text(msg, f, TextStyle::Small, Color::Danger, Align::Leading);
            }
        })
    }

    // ── 右下角卡片視窗 ────────────────────────────────────

    /// 對新建立的卡片視窗建立合成內容並畫一次。`radius` 為圓角（DIP）。不提交、不播動畫。
    pub fn open_corner(
        &mut self,
        hwnd: HWND,
        (w_px, h_px): (i32, i32),
        dpi: u32,
        radius: f32,
        module: &mut dyn Module,
        spring: Spring,
    ) -> Result<()> {
        self.close_corner();
        let scale = dpi as f32 / 96.0;
        unsafe {
            let target = self.dcomp.CreateTargetForHwnd(hwnd, true)?;
            let root = self.dcomp.CreateVisual()?;
            let clip = self.dcomp.CreateRectangleClip()?;
            let r = radius * scale;
            set_clip_static(&clip, Shape { left: 0.0, right: w_px as f32, bottom: h_px as f32, radius: r }, 0.0)?;
            root.SetClip(&clip)?;
            root.SetBorderMode(DCOMPOSITION_BORDER_MODE_SOFT)?;
            let card = self.dcomp.CreateVisual()?;
            let surface = self.r.surface(w_px as u32, h_px as u32)?;
            card.SetContent(&surface)?;
            let fx = self.dcomp.CreateEffectGroup()?;
            card.SetEffect(&fx)?;
            root.AddVisual(&card, false, None)?;
            target.SetRoot(&root)?;
            self.corner = Some(CornerGfx {
                target,
                root,
                card,
                surface,
                fx,
                slide: self.dcomp.CreateAnimation()?,
                fade: self.dcomp.CreateAnimation()?,
                size: Size { w: w_px as f32 / scale, h: h_px as f32 / scale },
                dpi,
                height_px: h_px as f32,
                layers: Vec::new(),
            });
        }
        self.draw_corner_inner(module, Some(spring))
    }

    /// 重畫卡片視窗（資料更新時，零件不再播動畫）。不提交。
    pub fn draw_corner(&mut self, module: &mut dyn Module) -> Result<()> {
        self.draw_corner_inner(module, None)
    }

    fn draw_corner_inner(&mut self, module: &mut dyn Module, spring: Option<Spring>) -> Result<()> {
        let Some(c) = &mut self.corner else {
            return Ok(());
        };
        let (surface, size, dpi, card) = (c.surface.clone(), c.size, c.dpi, c.card.clone());
        let mut old = std::mem::take(&mut c.layers);
        remove_layers(&card, &mut old);
        self.with_canvas_dpi(&surface, dpi, size, |canvas| {
            canvas.fill(Rect::new(0.0, 0.0, size.w, size.h), Color::Background, 0.0);
            module.draw_activity(canvas);
        })?;
        let layers = self.build_layers(&card, dpi, module, spring)?;
        if let Some(c) = &mut self.corner {
            c.layers = layers;
        }
        Ok(())
    }

    /// 建立模組的零件：每個零件一個子 visual + surface，畫一次；`spring` 有值時播進場動畫（DWM 執行）。
    /// 只在卡片顯示（或資料更新）當下呼叫，不在動畫中重畫。
    fn build_layers(
        &mut self,
        parent: &IDCompositionVisual2,
        dpi: u32,
        module: &mut dyn Module,
        spring: Option<Spring>,
    ) -> Result<Vec<LayerVisual>> {
        // 系統關掉動畫效果：零件直接停在動畫結束的樣子，重複播放的（例如旋轉的耳機）也停住
        let motion = crate::spring::motion_on();
        let spring = spring.filter(|_| motion);
        let scale = dpi as f32 / 96.0;
        let specs = module.activity_layers().to_vec();
        let mut out = Vec::with_capacity(specs.len());
        for (i, spec) in specs.iter().enumerate() {
            let r = spec.rect;
            let (x, y) = ((r.x * scale).round(), (r.y * scale).round());
            let (w, h) = ((r.w * scale).ceil().max(1.0) as u32, (r.h * scale).ceil().max(1.0) as u32);
            if let Intro::Frames { count, cols, fps, delay, looping } = spec.intro {
                let frames = FrameSpec { count, cols, fps, delay, looping };
                out.push(self.build_frames(
                    parent,
                    dpi,
                    module,
                    i,
                    (x, y, w, h),
                    frames,
                    spring.is_some() || (looping && motion),
                )?);
                continue;
            }
            let surface = self.r.surface(w, h)?;
            let size = Size { w: w as f32 / scale, h: h as f32 / scale };
            self.with_canvas_dpi(&surface, dpi, size, |c| {
                unsafe { c.d2d().Clear(Some(&windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F::default())) };
                module.draw_activity_layer(i, c);
            })?;
            let mut anims: Vec<windows::core::IUnknown> = Vec::new();
            let visual = unsafe {
                let v = self.dcomp.CreateVisual()?;
                v.SetContent(&surface)?;
                v.SetOffsetX2(x)?;
                v.SetOffsetY2(y)?;
                parent.AddVisual(&v, false, None)?;
                v
            };
            match (spring, spec.intro) {
                (Some(spring), intro) => {
                    self.animate_layer(&visual, intro, x, y, h as f32, scale, spring, &mut anims)?
                }
                // 重畫（資料更新）時不播動畫，但要停在動畫結束的樣子（例如盒蓋保持打開）
                (None, Intro::Lift { dy, angle, .. }) => unsafe {
                    let rot = self.dcomp.CreateRotateTransform()?;
                    rot.SetCenterX2(0.0)?;
                    rot.SetCenterY2(h as f32)?;
                    rot.SetAngle2(-angle)?;
                    visual.SetTransform(&rot)?;
                    visual.SetOffsetY2(y - dy * scale)?;
                    anims.push(rot.cast()?);
                },
                (None, _) => {}
            }
            out.push(LayerVisual { visual, _surface: surface, _anims: anims });
        }
        Ok(out)
    }

    /// 逐格動畫零件：整張 sprite sheet 畫進一個 surface，外層 visual 裁成一格大小，
    /// 換格由 DComp 的步進位移動畫（X、Y 各一條）完成，DWM 執行，我們的執行緒每格零 CPU。
    /// `play` 為 false 時直接停在最後一格。循環時預先寫好 LOOP_SECONDS 秒的段落（卡片不會停留更久）。
    #[allow(clippy::too_many_arguments)]
    fn build_frames(
        &mut self,
        parent: &IDCompositionVisual2,
        dpi: u32,
        module: &mut dyn Module,
        index: usize,
        (x, y, w, h): (f32, f32, u32, u32),
        f: FrameSpec,
        play: bool,
    ) -> Result<LayerVisual> {
        let scale = dpi as f32 / 96.0;
        let count = f.count.max(1) as u32;
        let cols = (f.cols.max(1) as u32).min(count);
        let rows = count.div_ceil(cols);
        let surface = self.r.surface(w * cols, h * rows)?;
        let size = Size { w: (w * cols) as f32 / scale, h: (h * rows) as f32 / scale };
        self.with_canvas_dpi(&surface, dpi, size, |c| {
            unsafe { c.d2d().Clear(Some(&windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F::default())) };
            module.draw_activity_layer(index, c);
        })?;
        let pos = |k: u32| (-(((k % count) % cols * w) as f32), -(((k % count) / cols * h) as f32));
        let mut anims: Vec<windows::core::IUnknown> = Vec::new();
        unsafe {
            let frame = self.dcomp.CreateVisual()?;
            frame.SetOffsetX2(x)?;
            frame.SetOffsetY2(y)?;
            let clip = self.dcomp.CreateRectangleClip()?;
            clip.SetLeft2(0.0)?;
            clip.SetTop2(0.0)?;
            clip.SetRight2(w as f32)?;
            clip.SetBottom2(h as f32)?;
            frame.SetClip(&clip)?;
            let strip = self.dcomp.CreateVisual()?;
            strip.SetContent(&surface)?;
            if play && count > 1 {
                let dt = 1.0 / f.fps.max(1.0) as f64;
                let total = if f.looping { (LOOP_SECONDS / dt) as u32 } else { count };
                let (ax, ay) = (self.dcomp.CreateAnimation()?, self.dcomp.CreateAnimation()?);
                // 步進曲線：每格一段常數；X、Y 只在值改變時加段落
                let (mut px, mut py) = pos(0);
                ax.AddCubic(0.0, px, 0.0, 0.0, 0.0)?;
                ay.AddCubic(0.0, py, 0.0, 0.0, 0.0)?;
                for k in 1..total {
                    let t = f.delay as f64 + k as f64 * dt;
                    let (nx, ny) = pos(k);
                    if nx != px {
                        ax.AddCubic(t, nx, 0.0, 0.0, 0.0)?;
                        px = nx;
                    }
                    if ny != py {
                        ay.AddCubic(t, ny, 0.0, 0.0, 0.0)?;
                        py = ny;
                    }
                }
                let end = f.delay as f64 + total as f64 * dt;
                ax.End(end, px)?;
                ay.End(end, py)?;
                strip.SetOffsetX(&ax)?;
                strip.SetOffsetY(&ay)?;
                anims.extend([ax.cast()?, ay.cast()?]);
            } else {
                let (lx, ly) = pos(count - 1);
                strip.SetOffsetX2(lx)?;
                strip.SetOffsetY2(ly)?;
            }
            frame.AddVisual(&strip, false, None)?;
            parent.AddVisual(&frame, false, None)?;
            anims.extend([clip.cast()?, strip.cast()?]);
            Ok(LayerVisual { visual: frame, _surface: surface, _anims: anims })
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn animate_layer(
        &self,
        v: &IDCompositionVisual2,
        intro: Intro,
        x: f32,
        y: f32,
        h: f32,
        scale: f32,
        spring: Spring,
        keep: &mut Vec<windows::core::IUnknown>,
    ) -> Result<()> {
        let _ = x;
        unsafe {
            match intro {
                Intro::Still | Intro::Frames { .. } => {}
                Intro::Rise { dy, delay } => {
                    let a = self.dcomp.CreateAnimation()?;
                    Track { from: y + dy * scale, to: y, delay, spring }.write_to(&a, 0.0)?;
                    v.SetOffsetY(&a)?;
                    let fx = self.dcomp.CreateEffectGroup()?;
                    let fade = self.dcomp.CreateAnimation()?;
                    fade_in(&fade, delay as f64, 0.15)?;
                    fx.SetOpacity(&fade)?;
                    v.SetEffect(&fx)?;
                    keep.extend([a.cast()?, fx.cast()?, fade.cast()?]);
                }
                Intro::Grow { delay } => {
                    let st = self.dcomp.CreateScaleTransform()?;
                    st.SetCenterX2(0.0)?;
                    let a = self.dcomp.CreateAnimation()?;
                    Track { from: 0.0, to: 1.0, delay, spring }.write_to(&a, 0.0)?;
                    st.SetScaleX(&a)?;
                    v.SetTransform(&st)?;
                    keep.extend([st.cast()?, a.cast()?]);
                }
                Intro::Lift { dy, angle, delay } => {
                    let rot = self.dcomp.CreateRotateTransform()?;
                    rot.SetCenterX2(0.0)?;
                    rot.SetCenterY2(h)?;
                    let a = self.dcomp.CreateAnimation()?;
                    Track { from: 0.0, to: -angle, delay, spring }.write_to(&a, 0.0)?;
                    rot.SetAngle(&a)?;
                    v.SetTransform(&rot)?;
                    let up = self.dcomp.CreateAnimation()?;
                    Track { from: y, to: y - dy * scale, delay, spring }.write_to(&up, 0.0)?;
                    v.SetOffsetY(&up)?;
                    keep.extend([rot.cast()?, a.cast()?, up.cast()?]);
                }
            }
        }
        Ok(())
    }

    /// 滑入（`show`）或滑出：卡片從視窗下緣升上來並淡入，或反過來。回傳動畫秒數。不提交。
    pub fn animate_corner(&self, show: bool, spring: crate::spring::Spring) -> Result<f32> {
        let Some(c) = &self.corner else {
            return Ok(0.0);
        };
        let (from, to) = if show { (c.height_px, 0.0) } else { (0.0, c.height_px) };
        let spring = if crate::spring::motion_on() { spring } else { Spring::jump() };
        let track = Track { from, to, delay: 0.0, spring };
        track.write_to(&c.slide, 0.0)?;
        let (o0, o1, t) = if show { (0.0f32, 1.0f32, 0.15f64) } else { (1.0, 0.0, 0.2) };
        unsafe {
            c.card.SetOffsetY(&c.slide)?;
            c.fade.Reset()?;
            c.fade.AddCubic(0.0, o0, (o1 - o0) / t as f32, 0.0, 0.0)?;
            c.fade.End(t, o1)?;
            c.fx.SetOpacity(&c.fade)?;
        }
        Ok(track.end_time())
    }

    /// 卡片收回後把 D2D 快取與 WARP 保留的記憶體還給系統（大張 sprite sheet 用完後不留著）。
    /// 要在 close_corner 並提交之後呼叫，DWM 才會放掉對 surface 的參照。
    pub fn trim(&self) {
        unsafe {
            self.r.d2d.ClearResources(0);
            if let Ok(ctx) = self.r.d3d.GetImmediateContext() {
                ctx.ClearState();
                ctx.Flush();
            }
            if let Ok(dxgi) = self.r.d3d.cast::<windows::Win32::Graphics::Dxgi::IDXGIDevice3>() {
                dxgi.Trim();
            }
        }
    }

    /// 拿掉卡片視窗的合成內容並釋放 surface（不提交；之後由呼叫端銷毀視窗）。
    pub fn close_corner(&mut self) {
        if let Some(mut c) = self.corner.take() {
            c.layers.clear();
            unsafe {
                let _ = c.root.RemoveAllVisuals();
                let _ = c.target.SetRoot(None);
            }
        }
    }

    // ── 副螢幕儀表板 ──────────────────────────────────────

    /// 對儀表板視窗建立合成內容：底色鋪滿 `w_px × h_px`，每個 `rects`（以 `dpi` 換算的 DIP）一塊 surface。
    /// 內容要另外用 `draw_dash` 畫。不提交。
    pub fn open_dash(&mut self, hwnd: HWND, (w_px, h_px): (i32, i32), background: u32, dpi: u32, rects: &[Rect]) -> Result<()> {
        self.close_dash();
        let s = dpi as f32 / 96.0;
        unsafe {
            let target = self.dcomp.CreateTargetForHwnd(hwnd, false)?;
            let root = self.dcomp.CreateVisual()?;
            let bg_visual = self.dcomp.CreateVisual()?;
            let bg = self.r.surface(1, 1)?;
            {
                let mut offset = POINT::default();
                let dc: ID2D1DeviceContext = bg.BeginDraw(None, &mut offset)?;
                dc.SetDpi(96.0, 96.0);
                let brush = dc.CreateSolidColorBrush(&ovelo_api::rgb(background), None)?;
                let (x, y) = (offset.x as f32, offset.y as f32);
                dc.FillRectangle(&D2D_RECT_F { left: x, top: y, right: x + 1.0, bottom: y + 1.0 }, &brush);
                bg.EndDraw()?;
            }
            bg_visual.SetContent(&bg)?;
            let bg_scale = self.dcomp.CreateScaleTransform()?;
            bg_scale.SetScaleX2(w_px as f32)?;
            bg_scale.SetScaleY2(h_px as f32)?;
            bg_visual.SetTransform(&bg_scale)?;
            bg_visual.SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR)?;
            bg_visual.SetBorderMode(DCOMPOSITION_BORDER_MODE_HARD)?;
            // AddVisual 沒有參考 visual 時：insertAbove = true 放在最底下、false 放在最上面
            root.AddVisual(&bg_visual, true, None)?;
            let mut slots = Vec::with_capacity(rects.len());
            for r in rects {
                let (x, y) = ((r.x * s).round(), (r.y * s).round());
                let (w, h) = ((r.w * s).ceil().max(1.0) as u32, (r.h * s).ceil().max(1.0) as u32);
                let surface = self.r.surface(w, h)?;
                let v = self.dcomp.CreateVisual()?;
                v.SetContent(&surface)?;
                v.SetOffsetX2(x)?;
                v.SetOffsetY2(y)?;
                root.AddVisual(&v, false, None)?;
                slots.push((surface, Size { w: w as f32 / s, h: h as f32 / s }));
            }
            target.SetRoot(&root)?;
            self.dash = Some(DashGfx { target, root, _bg: bg, _bg_scale: bg_scale, slots, dpi });
        }
        Ok(())
    }

    /// 畫儀表板上第 `k` 個模組（不提交）。
    pub fn draw_dash(&mut self, k: usize, module: &mut dyn Module) -> Result<()> {
        let Some((surface, size, dpi)) = self.dash.as_ref().and_then(|d| d.slots.get(k).map(|(s, z)| (s.clone(), *z, d.dpi))) else {
            return Ok(());
        };
        self.with_canvas_dpi(&surface, dpi, size, |canvas| {
            canvas.fill(Rect::new(0.0, 0.0, size.w, size.h), Color::Background, 0.0);
            module.draw(canvas);
        })
    }

    /// 儀表板的模式裡沒有模組時的說明（畫在唯一的一塊 surface 上，不提交）。
    pub fn draw_dash_hint(&mut self) -> Result<()> {
        let Some((surface, size, dpi)) = self.dash.as_ref().and_then(|d| d.slots.first().map(|(s, z)| (s.clone(), *z, d.dpi))) else {
            return Ok(());
        };
        self.with_canvas_dpi(&surface, dpi, size, |c| {
            let all = Rect::new(0.0, 0.0, size.w, size.h);
            c.fill(all, Color::Background, 0.0);
            c.text("這個模式還沒有模組：到設定視窗的「模式」頁，把模組拖進來", all, TextStyle::Body, Color::TextDim, Align::Center);
        })
    }

    /// 拿掉儀表板的合成內容並釋放 surface（不提交；之後由呼叫端銷毀視窗）。
    pub fn close_dash(&mut self) {
        if let Some(d) = self.dash.take() {
            unsafe {
                let _ = d.root.RemoveAllVisuals();
                let _ = d.target.SetRoot(None);
            }
        }
    }

    fn with_canvas(
        &mut self,
        surface: &IDCompositionSurface,
        l: &Layout,
        size: Size,
        f: impl FnOnce(&mut Canvas),
    ) -> Result<()> {
        self.with_canvas_dpi(surface, l.dpi, size, f)
    }

    fn with_canvas_dpi(
        &mut self,
        surface: &IDCompositionSurface,
        dpi: u32,
        size: Size,
        f: impl FnOnce(&mut Canvas),
    ) -> Result<()> {
        let scale = dpi as f32 / 96.0;
        unsafe {
            let mut offset = POINT::default();
            let dc: ID2D1DeviceContext = surface.BeginDraw(None, &mut offset)?;
            // 設定 DPI 後，Direct2D 的單位就是 DIP；BeginDraw 給的 offset 是像素，要換算。
            dc.SetDpi(dpi as f32, dpi as f32);
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let mut canvas = Canvas::new(
                &dc,
                &self.r.res,
                offset.x as f32 / scale,
                offset.y as f32 / scale,
                size,
                &mut self.scratch,
            );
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

/// 循環的逐格動畫預先寫好幾秒（卡片最多停留這麼久，超過就停在當下那一格）。
const LOOP_SECONDS: f64 = 30.0;

/// [`Intro::Frames`] 的參數。
#[derive(Clone, Copy)]
struct FrameSpec {
    count: u16,
    cols: u16,
    fps: f32,
    delay: f32,
    looping: bool,
}

/// 從父 visual 拿掉零件（surface 隨之釋放）。
fn remove_layers(parent: &IDCompositionVisual2, layers: &mut Vec<LayerVisual>) {
    for l in layers.drain(..) {
        unsafe {
            let _ = parent.RemoveVisual(&l.visual);
        }
    }
}

/// 延遲 `delay` 秒後，透明度在 `t` 秒內從 0 到 1。
fn fade_in(a: &IDCompositionAnimation, delay: f64, t: f64) -> Result<()> {
    unsafe {
        a.Reset()?;
        a.AddCubic(0.0, 0.0, 0.0, 0.0, 0.0)?;
        a.AddCubic(delay, 0.0, (1.0 / t) as f32, 0.0, 0.0)?;
        a.End(delay + t, 1.0)
    }
}
