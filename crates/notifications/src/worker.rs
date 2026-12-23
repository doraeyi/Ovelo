//! 背景執行緒：所有 WinRT 呼叫都在這裡，主執行緒只收結果。
//!
//! 平常停在 `recv()` 等指令（不佔 CPU）。指令只在使用者展開面板、按清除時才來，
//! 所以這個執行緒不會自己醒來。第一次展開面板時才建立，之後常駐。

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, Sender, channel};

use ovelo_api::Waker;
use windows::Foundation::Size as WinSize;
use windows::Storage::Streams::RandomAccessStreamReference;
use windows::UI::Notifications::Management::{UserNotificationListener, UserNotificationListenerAccessStatus};
use windows::UI::Notifications::{KnownNotificationBindings, NotificationKinds, UserNotification};
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory, IWICPalette, WICBitmapDitherTypeNone,
    WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED, CoCreateInstance,
    CoInitializeEx, CoUninitialize, IStream,
};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::System::WinRT::CreateStreamOverRandomAccessStream;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, w};

use crate::logic::{Stamp, one_line};

/// 圖示解碼成幾像素（24 DIP 在 200% 縮放下仍清晰）。
pub const ICON_PX: u32 = 48;
/// 最多讀幾則（避免通知中心堆了幾百則時佔太多記憶體）。
const MAX_ITEMS: usize = 50;
const MAX_TITLE: usize = 80;
const MAX_BODY: usize = 160;

pub enum Cmd {
    /// 重讀清單。`known` 是主執行緒已經有圖示的 AUMID，這些不再解碼。
    Refresh { known: HashSet<String> },
    /// 從 Windows 通知中心移除這些通知。
    Remove(Vec<u32>),
}

#[derive(Clone, Debug)]
pub struct Raw {
    pub id: u32,
    pub aumid: String,
    pub app: String,
    pub title: String,
    pub body: String,
    /// FILETIME（UTC，100 ns），排序用。
    pub sort: i64,
    pub when: Stamp,
}

pub struct Icon {
    pub aumid: String,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

pub enum Out {
    List { items: Vec<Raw>, icons: Vec<Icon> },
    /// 使用者在 Windows 設定關掉了「允許 App 存取通知」。
    Denied,
    Failed,
}

pub fn spawn(waker: Waker) -> std::io::Result<(Sender<Cmd>, Receiver<Out>)> {
    let (tx, rx) = channel::<Cmd>();
    let (otx, orx) = channel::<Out>();
    std::thread::Builder::new()
        .name("ovelo-notifications".into())
        .stack_size(256 * 1024)
        .spawn(move || run(rx, otx, waker))?;
    Ok((tx, orx))
}

/// 讀過的東西。讀一則通知要跨行程呼叫好幾次，25 則約 155 ms，而展開面板時大多沒有變。
#[derive(Default)]
struct Seen {
    /// 通知編號 → 內容。通知不在了就跟著移除；`None` 是讀不到內容的通知。
    items: HashMap<u32, (i64, Option<Raw>)>,
    /// 沒有圖示可用的 AUMID，不必每次重試。
    no_icon: HashSet<String>,
}

impl Seen {
    /// 沒看過（編號或建立時間不同）才呼叫 `read`。
    fn get(&mut self, id: u32, created: i64, read: impl FnOnce() -> Option<Raw>) -> Option<Raw> {
        match self.items.get(&id) {
            Some((at, raw)) if *at == created => raw.clone(),
            _ => {
                let raw = read();
                self.items.insert(id, (created, raw.clone()));
                raw
            }
        }
    }
}

fn run(rx: Receiver<Cmd>, out: Sender<Out>, waker: Waker) {
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let mut wic: Option<IWICImagingFactory> = None;
    let mut seen = Seen::default();
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Refresh { known } => {
                let result = refresh(&known, &mut seen, &mut wic).unwrap_or(Out::Failed);
                if out.send(result).is_err() {
                    break;
                }
                waker.wake();
            }
            Cmd::Remove(ids) => {
                if let Ok(l) = UserNotificationListener::Current() {
                    for id in ids {
                        let _ = l.RemoveNotification(id);
                    }
                }
            }
        }
    }
    drop(wic);
    if com {
        unsafe { CoUninitialize() };
    }
}

fn refresh(
    known: &HashSet<String>,
    seen: &mut Seen,
    wic: &mut Option<IWICImagingFactory>,
) -> windows::core::Result<Out> {
    let l = UserNotificationListener::Current()?;
    if l.GetAccessStatus()? != UserNotificationListenerAccessStatus::Allowed {
        // 未打包程式不會跳出詢問，只會回傳目前的狀態（見 docs/decisions.md）
        if l.RequestAccessAsync()?.join()? != UserNotificationListenerAccessStatus::Allowed {
            return Ok(Out::Denied);
        }
    }
    let list = l.GetNotificationsAsync(NotificationKinds::Toast)?.join()?;
    // 新的在前；只留最新的 MAX_ITEMS 則
    let mut toasts = Vec::with_capacity(list.Size()? as usize);
    for u in &list {
        let Ok(id) = u.Id() else { continue };
        toasts.push((id, u.CreationTime().map(|d| d.UniversalTime).unwrap_or(0), u));
    }
    toasts.sort_by_key(|&(_, created, _)| std::cmp::Reverse(created));
    let ids: HashSet<u32> = toasts.iter().map(|t| t.0).collect();
    seen.items.retain(|id, _| ids.contains(id));

    let mut items = Vec::with_capacity(toasts.len().min(MAX_ITEMS));
    let mut icons = Vec::new();
    let mut decoded: HashSet<String> = HashSet::new();
    for (id, created, u) in toasts {
        if items.len() == MAX_ITEMS {
            break;
        }
        let Some(raw) = seen.get(id, created, || read(&u, id, created)) else { continue };
        if !known.contains(&raw.aumid)
            && !seen.no_icon.contains(&raw.aumid)
            && decoded.insert(raw.aumid.clone())
        {
            match logo(&u, &raw.aumid, wic) {
                Some(icon) => icons.push(icon),
                None => {
                    seen.no_icon.insert(raw.aumid.clone());
                }
            }
        }
        items.push(raw);
    }
    Ok(Out::List { items, icons })
}

fn read(u: &UserNotification, id: u32, sort: i64) -> Option<Raw> {
    let info = u.AppInfo().ok()?;
    let aumid = info.AppUserModelId().map(|s| s.to_string()).unwrap_or_default();
    let app = info.DisplayInfo().and_then(|d| d.DisplayName()).map(|s| s.to_string()).unwrap_or_default();
    let generic = KnownNotificationBindings::ToastGeneric().ok()?;
    let binding = u.Notification().ok()?.Visual().ok()?.GetBinding(&generic).ok()?;
    let mut title = String::new();
    let mut body = String::new();
    for t in &binding.GetTextElements().ok()? {
        let s = t.Text().map(|s| s.to_string()).unwrap_or_default();
        if s.trim().is_empty() {
            continue;
        }
        if title.is_empty() {
            title = one_line(&s, MAX_TITLE);
        } else if body.len() < MAX_BODY * 3 {
            if !body.is_empty() {
                body.push(' ');
            }
            body.push_str(&s);
        }
    }
    Some(Raw {
        id,
        aumid,
        app: one_line(&app, 40),
        title,
        body: one_line(&body, MAX_BODY),
        sort,
        when: local(sort),
    })
}

/// FILETIME（UTC）→ 當地時間。
pub fn local(filetime: i64) -> Stamp {
    let ft = FILETIME { dwLowDateTime: filetime as u32, dwHighDateTime: (filetime >> 32) as u32 };
    let mut utc = SYSTEMTIME::default();
    let mut loc = SYSTEMTIME::default();
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut loc).is_err()
        {
            return Stamp::default();
        }
    }
    Stamp { year: loc.wYear, month: loc.wMonth, day: loc.wDay, hour: loc.wHour, minute: loc.wMinute }
}

fn logo(u: &UserNotification, aumid: &str, wic: &mut Option<IWICImagingFactory>) -> Option<Icon> {
    let size = WinSize { Width: ICON_PX as f32, Height: ICON_PX as f32 };
    let r = u.AppInfo().ok()?.DisplayInfo().ok()?.GetLogo(size).ok()?;
    if wic.is_none() {
        *wic = unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }.ok();
    }
    let pixels = decode(&r, wic.as_ref()?)?;
    Some(Icon { aumid: aumid.to_owned(), width: ICON_PX, height: ICON_PX, pixels })
}

/// 讀取圖示 → WIC 解碼 → 縮到 ICON_PX → premultiplied BGRA。
fn decode(r: &RandomAccessStreamReference, wic: &IWICImagingFactory) -> Option<Vec<u8>> {
    let stream = r.OpenReadAsync().and_then(|op| op.join()).ok()?;
    unsafe {
        let istream: IStream = CreateStreamOverRandomAccessStream(&stream).ok()?;
        let decoder = wic.CreateDecoderFromStream(&istream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let scaler = wic.CreateBitmapScaler().ok()?;
        scaler.Initialize(&frame, ICON_PX, ICON_PX, WICBitmapInterpolationModeFant).ok()?;
        let converter = wic.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &scaler,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None::<&IWICPalette>,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
        let mut pixels = vec![0u8; (ICON_PX * ICON_PX * 4) as usize];
        converter.CopyPixels(std::ptr::null(), ICON_PX * 4, &mut pixels).ok()?;
        Some(pixels)
    }
}

/// 把 App 叫到前景（開啟或切過去）：`target` 是 `shell:AppsFolder\<AUMID>` 或執行檔路徑。
/// 另開短命執行緒：ShellExecute 要 STA，而且可能要等一下。
/// 通知本身的動作（launch 參數、按鈕）沒有 API 可以觸發，見 docs/decisions.md。
pub fn open(target: String) {
    let _ = std::thread::Builder::new().stack_size(256 * 1024).spawn(move || unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok();
        let _ = ShellExecuteW(None, w!("open"), &HSTRING::from(target), None, None, SW_SHOWNORMAL);
        if com {
            CoUninitialize();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(id: u32, title: &str) -> Option<Raw> {
        let title = title.to_owned();
        Some(Raw { id, aumid: String::new(), app: String::new(), title, body: String::new(), sort: 0, when: Stamp::default() })
    }

    #[test]
    fn unchanged_notifications_are_read_once() {
        let mut seen = Seen::default();
        assert_eq!(seen.get(1, 10, || raw(1, "a")).unwrap().title, "a");
        assert_eq!(seen.get(1, 10, || panic!("沒變就不該重讀")).unwrap().title, "a");
        // 編號被重複使用：建立時間不同就重讀
        assert_eq!(seen.get(1, 20, || raw(1, "b")).unwrap().title, "b");
        // 讀不到內容的也記住
        assert!(seen.get(2, 10, || None).is_none());
        assert!(seen.get(2, 10, || panic!("沒變就不該重讀")).is_none());
    }

    /// 讀真的通知中心，只印數量與時間：`cargo test --release -p ovelo-notifications -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn repeated_refresh_is_fast_and_identical() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let (mut seen, mut wic, known) = (Seen::default(), None, HashSet::new());
        let mut run = || {
            let t = std::time::Instant::now();
            let Ok(Out::List { items, .. }) = refresh(&known, &mut seen, &mut wic) else { panic!("讀不到通知") };
            (t.elapsed(), items.iter().map(|i| (i.id, i.title.clone(), i.body.clone(), i.sort)).collect::<Vec<_>>())
        };
        let (first, a) = run();
        let (second, b) = run();
        println!("{} 則：第一次 {first:?}，第二次 {second:?}", a.len());
        assert!(a.is_sorted_by_key(|i| std::cmp::Reverse(i.3)));
        assert!(a == b);
    }
}
