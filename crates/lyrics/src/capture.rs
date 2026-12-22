//! 影片背景：用 Windows.Graphics.Capture 擷取播放器視窗，複製到 composition swap chain，掛在模組區塊的底層 visual。
//!
//! - 只在面板看得到、正在播放、設定開啟 `video` 時存在；[`Capture`] 被丟掉時停止擷取、釋放 frame pool、
//!   swap chain 與 D3D 裝置，並把底層 visual 清空，閒置時不留任何資源。
//! - 擷取需要 GPU 硬體裝置（只在擷取期間存在，和核心的 WARP 繪圖裝置無關，見 docs/decisions.md）。
//! - 每一格由系統的執行緒池回呼：GPU 上複製一次再 Present，不經 CPU、不碰主執行緒。
//!   Windows 11 24H2 以上把擷取頻率限制在每秒 30 格（`MinUpdateInterval`），舊版沿用視窗的更新率。
//! - 播放器視窗改變大小時，回呼喚醒主執行緒，由模組等大小穩定後重新開始擷取（[`Capture::take_resized`]）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use ovelo_api::{Backdrop, Waker};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::SizeInt32;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory2, IDXGISwapChain1,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetWindowLongW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, Interface, PWSTR};
use windows_numerics::Matrix3x2;

/// 擷取最短間隔：30 fps（100 奈秒為單位）。
const MIN_INTERVAL: i64 = 10_000_000 / 30;

/// 回呼執行緒用的 D3D 物件。COM 介面預設不是 Send，這裡只在回呼裡（一次一格）用，所以用 Mutex 包起來跨執行緒。
struct Copier {
    ctx: ID3D11DeviceContext,
    swap: IDXGISwapChain1,
    w: u32,
    h: u32,
    /// 上一格的視窗大小。
    last: SizeInt32,
}
unsafe impl Send for Copier {}

pub struct Capture {
    pub hwnd: HWND,
    backdrop: Backdrop,
    child: windows::Win32::Graphics::DirectComposition::IDCompositionVisual2,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    token: i64,
    item: GraphicsCaptureItem,
    /// 開始擷取時的視窗大小；swap chain 和縮放都照這個大小。
    size: SizeInt32,
    /// 視窗大小變了，主執行緒還沒處理。
    resized: Arc<AtomicBool>,
    _device: ID3D11Device,
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.pool.RemoveFrameArrived(self.token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
        unsafe {
            let _ = self.backdrop.visual.RemoveVisual(&self.child);
            let _ = self.backdrop.device.Commit();
        }
    }
}

impl Capture {
    /// 視窗大小變了嗎？問過就清掉。
    pub fn take_resized(&self) -> bool {
        self.resized.swap(false, Ordering::AcqRel)
    }

    /// 現在的視窗大小和開始擷取時不同，要重新開始。
    pub fn outdated(&self) -> bool {
        self.item.Size().is_ok_and(|s| s != self.size)
    }

    pub fn start(backdrop: &Backdrop, hwnd: HWND, waker: Waker) -> windows::core::Result<Capture> {
        unsafe {
            let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let item: GraphicsCaptureItem = interop.CreateForWindow(hwnd)?;
            let size = item.Size()?;
            let (w, h) = (size.Width.max(1) as u32, size.Height.max(1) as u32);

            let mut d3d = None;
            let mut ctx = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                Some(&mut ctx),
            )?;
            let (Some(d3d), Some(ctx)) = (d3d, ctx) else { return Err(windows::core::Error::empty()) };
            let dxgi: IDXGIDevice = d3d.cast()?;
            let device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;

            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                ..Default::default()
            };
            let swap = factory.CreateSwapChainForComposition(&d3d, &desc, None)?;

            let pool =
                Direct3D11CaptureFramePool::CreateFreeThreaded(&device, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, size)?;
            let session = pool.CreateCaptureSession(&item)?;
            // 舊版 Windows 沒有這些屬性，失敗就算了
            let _ = session.SetIsCursorCaptureEnabled(false);
            let _ = session.SetIsBorderRequired(false);
            let _ = session.SetMinUpdateInterval(TimeSpan { Duration: MIN_INTERVAL });

            let copier = Arc::new(Mutex::new(Copier { ctx, swap: swap.clone(), w, h, last: size }));
            let resized = Arc::new(AtomicBool::new(false));
            let flag = resized.clone();
            let token = pool.FrameArrived(&TypedEventHandler::new(
                move |pool: windows::core::Ref<Direct3D11CaptureFramePool>, _| {
                    let Some(pool) = pool.as_ref() else { return Ok(()) };
                    let frame = pool.TryGetNextFrame()?;
                    let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
                    let tex: ID3D11Texture2D = access.GetInterface()?;
                    let mut c = copier.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    let size = frame.ContentSize()?;
                    let b = D3D11_BOX {
                        left: 0,
                        top: 0,
                        front: 0,
                        right: (size.Width.max(0) as u32).min(c.w),
                        bottom: (size.Height.max(0) as u32).min(c.h),
                        back: 1,
                    };
                    let back: ID3D11Texture2D = c.swap.GetBuffer(0)?;
                    c.ctx.CopySubresourceRegion(&back, 0, 0, 0, 0, &tex, 0, Some(&b));
                    let _ = c.swap.Present(0, DXGI_PRESENT(0));
                    let _ = frame.Close();
                    if size != c.last {
                        c.last = size;
                        if !flag.swap(true, Ordering::AcqRel) {
                            waker.wake();
                        }
                    }
                    Ok(())
                },
            ))?;

            // 等比例放大填滿區塊（超出的部分被核心的圓角裁切掉），置中
            let (bw, bh) = (backdrop.width as f32, backdrop.height as f32);
            let s = (bw / w as f32).max(bh / h as f32);
            let m = Matrix3x2 {
                M11: s,
                M12: 0.0,
                M21: 0.0,
                M22: s,
                M31: (bw - w as f32 * s) / 2.0,
                M32: (bh - h as f32 * s) / 2.0,
            };
            // 縮放要放在子 visual 上：visual 自己的 transform 也會套到它的 clip，
            // 直接設在底層 visual 會把核心的圓角裁切一起縮小、移位
            let child = backdrop.device.CreateVisual()?;
            child.SetContent(&swap)?;
            child.SetTransform2(&m)?;
            backdrop.visual.AddVisual(&child, false, None)?;
            backdrop.device.Commit()?;
            session.StartCapture()?;
            Ok(Capture { hwnd, backdrop: backdrop.clone(), child, pool, session, token, item, size, resized, _device: d3d })
        }
    }
}

/// 找播放器的視窗：先用 SMTC 的 `SourceAppUserModelId` 對應行程（AUMID 含執行檔名，例如 Chrome、MSEdge、Spotify.exe），
/// 同一個行程有好幾個視窗時，優先挑標題含曲名的（YouTube 分頁的視窗標題就是影片標題）。
/// 最小化、看不見的視窗不算（擷取不到畫面，要退回封面）。
pub fn find_window(aumid: &str, title: &str) -> Option<HWND> {
    struct Search<'a> {
        aumid: String,
        title: &'a str,
        by_title: Option<HWND>,
        by_app: Option<HWND>,
        buf: [u16; 512],
    }
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        let s = unsafe { &mut *(lp.0 as *mut Search) };
        unsafe {
            if !IsWindowVisible(hwnd).as_bool()
                || IsIconic(hwnd).as_bool()
                || GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0
            {
                return true.into();
            }
            let n = GetWindowTextW(hwnd, &mut s.buf).max(0) as usize;
            if n == 0 {
                return true.into();
            }
            let text = String::from_utf16_lossy(&s.buf[..n]);
            let title_hit = !s.title.is_empty() && text.contains(s.title);
            let app_hit = !s.aumid.is_empty() && exe_stem(hwnd, &mut s.buf).is_some_and(|e| s.aumid.contains(&e));
            if title_hit && (app_hit || s.aumid.is_empty()) {
                s.by_title = Some(hwnd);
                return false.into();
            }
            if app_hit && s.by_app.is_none() {
                s.by_app = Some(hwnd);
            }
        }
        true.into()
    }
    let mut s = Search { aumid: aumid.to_lowercase(), title, by_title: None, by_app: None, buf: [0; 512] };
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut s as *mut Search as isize));
    }
    s.by_title.or(s.by_app)
}

/// 視窗所屬行程的執行檔名（小寫、不含 .exe），例如 "chrome"。
fn exe_stem(hwnd: HWND, buf: &mut [u16; 512]) -> Option<String> {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = windows::Win32::Foundation::CloseHandle(process);
        ok.ok()?;
        let path = String::from_utf16_lossy(&buf[..len as usize]).to_lowercase();
        let name = path.rsplit('\\').next()?;
        Some(name.strip_suffix(".exe").unwrap_or(name).to_owned())
    }
}
