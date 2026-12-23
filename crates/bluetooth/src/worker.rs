//! 背景執行緒：裝置清單、電量、AirPods 廣播掃描與連線指令。
//!
//! - 已配對裝置與連線狀態：`DeviceWatcher`（AssociationEndpoint，只要已配對的），`IsConnected` 改變時系統推 Updated。
//! - 電量：`DeviceWatcher`（Device，藍牙 PnP 節點）要求 `DEVPKEY_Bluetooth_Battery`，電量改變時系統推 Updated。
//!   兩邊用 ContainerId 對起來。兩個 watcher 閒置時都是 0 喚醒（見 docs/decisions.md）。
//! - AirPods 廣播：`BluetoothLEAdvertisementWatcher` 只在主執行緒要求時開，到期自動停；
//!   用位元組樣式過濾（`4C 00 07`），別人的一般 BLE 廣播在藍牙堆疊裡就被擋掉，不會叫醒我們。
//! - 開盒偵測（`Cmd::Listen`）：只在「有已配對、但沒連上的 Apple 耳機」時常駐另一個廣播 watcher，
//!   由藍牙堆疊丟掉弱訊號並對每個位址節流（`SignalStrengthFilter`），只有開盒那一刻（AirPods 換新位址）會叫醒我們。
//!   連上後就停（連著時的電量改由上面的短掃描取得）。
//! - 這條執行緒本身只等指令（`recv`）；掃描中才用 `recv_timeout` 等到期，不輪詢。
//! - WinRT 事件在系統執行緒池呼叫，只更新 `Shared` 並喚醒主執行緒。

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ovelo_api::Waker;
use windows::Devices::Bluetooth::Advertisement::{
    BluetoothLEAdvertisementBytePattern, BluetoothLEAdvertisementFilter, BluetoothLEAdvertisementReceivedEventArgs,
    BluetoothLEAdvertisementWatcher, BluetoothLEScanningMode,
};
use windows::Devices::Enumeration::{DeviceInformation, DeviceInformationKind, DeviceInformationUpdate, DeviceWatcher};
use windows::Foundation::{IPropertyValue, TypedEventHandler};
use windows::Storage::Streams::{DataReader, DataWriter};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::core::{GUID, HSTRING, IInspectable, Interface, Ref};
use windows_collections::{IIterable, IMapView};

use crate::audio;
use crate::logic::{self, Kind, Pods};

// 傳統藍牙與 BLE 的 AEP 協定 ID；一定要加 IsPaired，否則系統會真的去掃描附近裝置（實測 FindAll 要 30 秒）
const AEP_AQS: &str = "(System.Devices.Aep.ProtocolId:=\"{e0cbf06c-cd8b-4647-bb8a-263b43f0f974}\" OR \
     System.Devices.Aep.ProtocolId:=\"{bb7bb05e-5972-42b5-94fc-76eaa7084d49}\") AND \
     System.Devices.Aep.IsPaired:=System.StructuredQueryType.Boolean#True";
const P_CONNECTED: &str = "System.Devices.Aep.IsConnected";
const P_AEP_CONTAINER: &str = "System.Devices.Aep.ContainerId";
const P_COD_MAJOR: &str = "System.Devices.Aep.Bluetooth.Cod.Major";
const P_COD_MINOR: &str = "System.Devices.Aep.Bluetooth.Cod.Minor";
const P_LE_CATEGORY: &str = "System.Devices.Aep.Bluetooth.Le.Appearance.Category";

// DevQuery 不支援「屬性存在」這種條件（"Full text search is not supported"），所以用裝置 ID 前綴篩藍牙節點
const DEV_AQS: &str = "System.Devices.DeviceInstanceId:~<\"BTHENUM\\\" OR System.Devices.DeviceInstanceId:~<\"BTHLE\"";
// DEVPKEY_Bluetooth_Battery（Windows 自己從 HFP／GATT 電池服務讀到的電量，0–100）
const P_BATTERY: &str = "{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2";
const P_CONTAINER: &str = "System.Devices.ContainerId";

/// 已配對的裝置（AEP）。
#[derive(Clone, Debug)]
pub struct AepDevice {
    pub id: HSTRING,
    pub name: String,
    pub container: GUID,
    pub connected: bool,
    pub kind: Kind,
}

/// 藍牙 PnP 節點：帶電量、或能看出 Apple 型號的那些。
#[derive(Clone, Debug)]
struct Node {
    id: HSTRING,
    container: GUID,
    battery: Option<u8>,
    apple_pid: Option<u16>,
}

#[derive(Default)]
pub struct State {
    pub devices: Vec<AepDevice>,
    nodes: Vec<Node>,
    /// 最近一次掃描到、通過過濾的 AirPods 電量。
    pub pods: Option<Pods>,
    /// 掃描結束（到期或被停止）時設為 true，主執行緒看到後清掉。
    pub scan_ended: bool,
    /// 附近有自己型號的 AirPods 打開了充電盒（每開一次只設一次），主執行緒處理後清掉。
    pub lid_opened: Option<Pods>,
    /// 入耳狀態改變：true＝戴上、false＝拿下，主執行緒處理後清掉。
    pub ear: Option<bool>,
    /// 低延遲模式的靜音串流開不起來（端點還沒準備好），主執行緒看到後清掉、下次狀態更新再試。
    pub keep_alive_failed: bool,
    /// 連線指令失敗（不是音訊裝置、或驅動拒絕），主執行緒顯示提示後清掉。
    pub connect_failed: Option<GUID>,
}

impl State {
    /// 這個裝置的電量：同一個 ContainerId 底下任何節點報的電量。
    pub fn battery(&self, container: GUID) -> Option<u8> {
        self.nodes.iter().filter(|n| n.container == container).filter_map(|n| n.battery).max()
    }

    pub fn apple_model(&self, container: GUID) -> Option<u16> {
        self.nodes.iter().filter(|n| n.container == container).find_map(|n| n.apple_pid)
    }
}

pub struct Shared {
    pub state: Mutex<State>,
    /// 目前掃描要找的型號（0 = 不在掃描）。
    target_model: AtomicU32,
    /// 掃描期間看過最強的訊號；比它弱 10 dBm 以上的視為別人的 AirPods。
    best_rssi: AtomicI32,
    rssi_min: AtomicI32,
    stopped: AtomicBool,
    /// 開盒偵測要找的型號（0 = 沒在聽）與上次觸發的廣播位址（AirPods 每次開盒換新位址）。
    lid_model: AtomicU32,
    last_addr: AtomicU64,
    /// 入耳偵測要找的型號（0 = 沒在聽）與上次的狀態（0 不明、1 拿下、2 戴著）。
    ear_model: AtomicU32,
    last_ear: AtomicU32,
    /// 拿下耳機時是我們暫停的（戴回去才恢復播放）。
    paused_by_ear: AtomicBool,
}

impl Default for Shared {
    fn default() -> Self {
        Shared {
            state: Mutex::default(),
            target_model: AtomicU32::new(0),
            best_rssi: AtomicI32::new(i32::MIN),
            rssi_min: AtomicI32::new(-70),
            stopped: AtomicBool::new(false),
            lid_model: AtomicU32::new(0),
            last_addr: AtomicU64::new(0),
            ear_model: AtomicU32::new(0),
            last_ear: AtomicU32::new(0),
            paused_by_ear: AtomicBool::new(false),
        }
    }
}

impl Shared {
    pub fn set_rssi_min(&self, v: i32) {
        self.rssi_min.store(v, Ordering::Relaxed);
    }
}

pub enum Cmd {
    /// 掃描 AirPods 廣播 `ms` 毫秒，只接受型號 `model`。掃描中再收到會延長期限、更新型號。
    Scan { model: u16, ms: u32 },
    StopScan,
    /// 開始（`Some(型號)`）或停止（`None`）開盒偵測。
    Listen(Option<u16>),
    /// 低延遲模式：對這個裝置開（`Some`）或關（`None`）靜音串流。
    KeepAlive(Option<GUID>),
    /// 入耳偵測：開始（`Some(型號)`）或停止。
    Ear(Option<u16>),
    /// 耳機拿下（false：正在播放就暫停）或戴上（true：之前是我們暫停的就恢復）。
    EarMedia(bool),
    Connect { container: GUID, connect: bool },
    Quit,
}

pub fn spawn(shared: Arc<Shared>, waker: Waker) -> std::io::Result<Sender<Cmd>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("ovelo-bluetooth".into())
        .stack_size(256 * 1024)
        .spawn(move || run(shared, waker, rx))?;
    Ok(tx)
}

fn run(shared: Arc<Shared>, waker: Waker, rx: Receiver<Cmd>) {
    unsafe {
        // 核心已經讓 MTA 常駐（見 docs/modules.md）
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    // watcher 要一直持有，丟掉就停了
    let _aep = start_aep(&shared, waker).ok();
    let _dev = start_dev(&shared, waker).ok();
    let mut scan: Option<BluetoothLEAdvertisementWatcher> = None;
    let mut deadline: Option<Instant> = None;
    let mut lid: Option<BluetoothLEAdvertisementWatcher> = None;
    let mut keep: Option<audio::KeepAlive> = None;
    let mut ear: Option<BluetoothLEAdvertisementWatcher> = None;

    loop {
        let cmd = match deadline {
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(d) => rx.recv_timeout(d.saturating_duration_since(Instant::now())),
        };
        match cmd {
            Ok(Cmd::Scan { model, ms }) => {
                shared.target_model.store(model as u32, Ordering::Release);
                if deadline.is_none() {
                    shared.best_rssi.store(i32::MIN, Ordering::Relaxed);
                }
                if scan.is_none() {
                    scan = start_scan(&shared, waker).ok();
                }
                if scan.is_some() {
                    deadline = Some(Instant::now() + Duration::from_millis(ms as u64));
                }
            }
            Ok(Cmd::StopScan) | Err(RecvTimeoutError::Timeout) => {
                if deadline.take().is_some() {
                    stop_scan(&shared, &mut scan, waker);
                }
            }
            Ok(Cmd::Listen(model)) => {
                shared.lid_model.store(model.map_or(0, u32::from), Ordering::Release);
                match (model, &lid) {
                    (Some(_), None) => lid = start_lid(&shared, waker).ok(),
                    (None, Some(w)) => {
                        let _ = w.Stop();
                        lid = None;
                    }
                    _ => {}
                }
            }
            Ok(Cmd::Ear(model)) => {
                shared.ear_model.store(model.map_or(0, u32::from), Ordering::Release);
                shared.last_ear.store(0, Ordering::Release);
                match (model, &ear) {
                    (Some(_), None) => ear = start_ear(&shared, waker).ok(),
                    (None, Some(w)) => {
                        let _ = w.Stop();
                        ear = None;
                    }
                    _ => {}
                }
            }
            Ok(Cmd::EarMedia(worn)) => ear_media(&shared, worn),
            Ok(Cmd::KeepAlive(target)) => {
                keep = None;
                if let Some(c) = target {
                    keep = audio::keep_alive(c);
                    if keep.is_none() {
                        with_state(&shared, |st| {
                            st.keep_alive_failed = true;
                            true
                        });
                        waker.wake();
                    }
                }
            }
            Ok(Cmd::Connect { container, connect }) => {
                if !audio::set_connected(container, connect) {
                    if let Ok(mut s) = shared.state.lock() {
                        s.connect_failed = Some(container);
                    }
                    waker.wake();
                }
            }
            Ok(Cmd::Quit) | Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    drop(keep);
    if let Some(w) = ear {
        let _ = w.Stop();
    }
    shared.stopped.store(true, Ordering::Release);
    stop_scan(&shared, &mut scan, waker);
    if let Some(w) = lid {
        let _ = w.Stop();
    }
    if let Some(w) = _aep {
        let _ = w.Stop();
    }
    if let Some(w) = _dev {
        let _ = w.Stop();
    }
}

fn stop_scan(shared: &Shared, scan: &mut Option<BluetoothLEAdvertisementWatcher>, waker: Waker) {
    shared.target_model.store(0, Ordering::Release);
    // 停掉並丟掉：下次需要再建，閒置時不留任何掃描相關的物件
    if let Some(w) = scan.take() {
        let _ = w.Stop();
    }
    if shared.stopped.load(Ordering::Acquire) {
        return;
    }
    if let Ok(mut s) = shared.state.lock() {
        s.scan_ended = true;
    }
    waker.wake();
}

fn props(list: &[&str]) -> IIterable<HSTRING> {
    IIterable::from(list.iter().map(|s| HSTRING::from(*s)).collect::<Vec<_>>())
}

fn value(map: &IMapView<HSTRING, IInspectable>, key: &str) -> Option<IPropertyValue> {
    map.Lookup(&HSTRING::from(key)).ok()?.cast::<IPropertyValue>().ok()
}

fn get_bool(map: &IMapView<HSTRING, IInspectable>, key: &str) -> Option<bool> {
    value(map, key)?.GetBoolean().ok()
}

fn get_guid(map: &IMapView<HSTRING, IInspectable>, key: &str) -> Option<GUID> {
    value(map, key)?.GetGuid().ok()
}

fn get_uint(map: &IMapView<HSTRING, IInspectable>, key: &str) -> Option<u32> {
    let v = value(map, key)?;
    v.GetUInt32().ok().or_else(|| v.GetUInt8().ok().map(u32::from)).or_else(|| v.GetUInt16().ok().map(u32::from))
}

fn with_state(shared: &Shared, f: impl FnOnce(&mut State) -> bool) -> bool {
    shared.state.lock().map(|mut s| f(&mut s)).unwrap_or(false)
}

fn start_aep(shared: &Arc<Shared>, waker: Waker) -> windows::core::Result<DeviceWatcher> {
    let w = DeviceInformation::CreateWatcherWithKindAqsFilterAndAdditionalProperties(
        &HSTRING::from(AEP_AQS),
        &props(&[P_CONNECTED, P_AEP_CONTAINER, P_COD_MAJOR, P_COD_MINOR, P_LE_CATEGORY]),
        DeviceInformationKind::AssociationEndpoint,
    )?;
    let s = shared.clone();
    w.Added(&TypedEventHandler::new(move |_, d: Ref<DeviceInformation>| {
        let Some(d) = d.as_ref() else { return Ok(()) };
        let p = d.Properties()?;
        let dev = AepDevice {
            id: d.Id()?,
            name: logic::display_name(&d.Name()?.to_string()).to_owned(),
            container: get_guid(&p, P_AEP_CONTAINER).unwrap_or_default(),
            connected: get_bool(&p, P_CONNECTED).unwrap_or(false),
            kind: Kind::from_class(get_uint(&p, P_COD_MAJOR), get_uint(&p, P_COD_MINOR), get_uint(&p, P_LE_CATEGORY)),
        };
        with_state(&s, |st| {
            st.devices.retain(|x| x.id != dev.id);
            st.devices.push(dev);
            true
        });
        waker.wake();
        Ok(())
    }))?;
    let s = shared.clone();
    w.Updated(&TypedEventHandler::new(move |_, u: Ref<DeviceInformationUpdate>| {
        let Some(u) = u.as_ref() else { return Ok(()) };
        let id = u.Id()?;
        let p = u.Properties()?;
        let connected = get_bool(&p, P_CONNECTED);
        let name = value(&p, "System.ItemNameDisplay").and_then(|v| v.GetString().ok());
        if connected.is_none() && name.is_none() {
            return Ok(());
        }
        let changed = with_state(&s, |st| {
            let Some(d) = st.devices.iter_mut().find(|d| d.id == id) else { return false };
            if let Some(c) = connected {
                d.connected = c;
            }
            if let Some(n) = name {
                d.name = logic::display_name(&n.to_string()).to_owned();
            }
            true
        });
        if changed {
            waker.wake();
        }
        Ok(())
    }))?;
    let s = shared.clone();
    w.Removed(&TypedEventHandler::new(move |_, u: Ref<DeviceInformationUpdate>| {
        let Some(u) = u.as_ref() else { return Ok(()) };
        let id = u.Id()?;
        with_state(&s, |st| {
            st.devices.retain(|d| d.id != id);
            true
        });
        waker.wake();
        Ok(())
    }))?;
    w.Start()?;
    Ok(w)
}

fn start_dev(shared: &Arc<Shared>, waker: Waker) -> windows::core::Result<DeviceWatcher> {
    let w = DeviceInformation::CreateWatcherWithKindAqsFilterAndAdditionalProperties(
        &HSTRING::from(DEV_AQS),
        &props(&[P_BATTERY, P_CONTAINER]),
        DeviceInformationKind::Device,
    )?;
    let s = shared.clone();
    w.Added(&TypedEventHandler::new(move |_, d: Ref<DeviceInformation>| {
        let Some(d) = d.as_ref() else { return Ok(()) };
        let id = d.Id()?;
        let p = d.Properties()?;
        let battery = get_uint(&p, P_BATTERY).map(|b| b.min(100) as u8);
        let apple_pid = logic::apple_pid(&id.to_string());
        let Some(container) = get_guid(&p, P_CONTAINER) else { return Ok(()) };
        // 只留有用的節點：之後可能報電量的（任何藍牙節點都可能）會很多，所以先記全部，但不帶電量的不喚醒
        with_state(&s, |st| {
            st.nodes.retain(|n| n.id != id);
            st.nodes.push(Node { id, container, battery, apple_pid });
            true
        });
        if battery.is_some() || apple_pid.is_some() {
            waker.wake();
        }
        Ok(())
    }))?;
    let s = shared.clone();
    w.Updated(&TypedEventHandler::new(move |_, u: Ref<DeviceInformationUpdate>| {
        let Some(u) = u.as_ref() else { return Ok(()) };
        let id = u.Id()?;
        let p = u.Properties()?;
        // 屬性被刪除時 Lookup 拿到 null → None：電量不明
        if !p.HasKey(&HSTRING::from(P_BATTERY)).unwrap_or(false) {
            return Ok(());
        }
        let battery = get_uint(&p, P_BATTERY).map(|b| b.min(100) as u8);
        let changed = with_state(&s, |st| {
            let Some(n) = st.nodes.iter_mut().find(|n| n.id == id) else { return false };
            let changed = n.battery != battery;
            n.battery = battery;
            changed
        });
        if changed {
            waker.wake();
        }
        Ok(())
    }))?;
    let s = shared.clone();
    w.Removed(&TypedEventHandler::new(move |_, u: Ref<DeviceInformationUpdate>| {
        let Some(u) = u.as_ref() else { return Ok(()) };
        let id = u.Id()?;
        with_state(&s, |st| {
            st.nodes.retain(|n| n.id != id);
            true
        });
        waker.wake();
        Ok(())
    }))?;
    w.Start()?;
    Ok(w)
}

/// 只收 Apple proximity pairing 廣播的被動 watcher（過濾在藍牙堆疊裡做）。
fn proximity_watcher() -> windows::core::Result<BluetoothLEAdvertisementWatcher> {
    let w = BluetoothLEAdvertisementWatcher::new()?;
    // AD type 0xFF（製造商資料）開頭 4C 00 07：Apple + proximity pairing。過濾在藍牙堆疊裡做
    let pat = BluetoothLEAdvertisementBytePattern::new()?;
    pat.SetDataType(0xFF)?;
    pat.SetOffset(0)?;
    let bytes = DataWriter::new()?;
    bytes.WriteBytes(&[0x4C, 0x00, logic::PROXIMITY_PAIRING])?;
    pat.SetData(&bytes.DetachBuffer()?)?;
    let filter = BluetoothLEAdvertisementFilter::new()?;
    filter.BytePatterns()?.Append(&pat)?;
    w.SetAdvertisementFilter(&filter)?;
    // 被動掃描：只聽、不發掃描請求，省電；proximity pairing 本來就在廣播封包裡
    w.SetScanningMode(BluetoothLEScanningMode::Passive)?;
    Ok(w)
}

/// 讀出 Apple proximity pairing 資料（沒有就回傳 0 長度）。
fn apple_data(a: &BluetoothLEAdvertisementReceivedEventArgs, buf: &mut [u8; 32]) -> windows::core::Result<usize> {
    for m in &a.Advertisement()?.ManufacturerData()? {
        if m.CompanyId()? != logic::APPLE {
            continue;
        }
        let data = m.Data()?;
        let len = (data.Length()? as usize).min(buf.len());
        DataReader::FromBuffer(&data)?.ReadBytes(&mut buf[..len])?;
        if buf[0] == logic::PROXIMITY_PAIRING {
            return Ok(len);
        }
    }
    Ok(0)
}

/// 開盒偵測：常駐，但藍牙堆疊先丟掉弱訊號（別人的耳機），同一位址每 60 秒最多通知一次。
/// AirPods 每次開盒都換新位址，所以開盒那一刻一定會通知；之後同一位址被節流，不再叫醒我們（實測見 decisions.md）。
fn start_lid(shared: &Arc<Shared>, waker: Waker) -> windows::core::Result<BluetoothLEAdvertisementWatcher> {
    use windows::Foundation::{IReference, PropertyValue, TimeSpan};
    let w = proximity_watcher()?;
    let rssi_min = shared.rssi_min.load(Ordering::Relaxed).clamp(-127, 20) as i16;
    let db = |v: i16| PropertyValue::CreateInt16(v)?.cast::<IReference<i16>>();
    let f = w.SignalStrengthFilter()?;
    f.SetInRangeThresholdInDBm(&db(rssi_min)?)?;
    f.SetOutOfRangeThresholdInDBm(&db(rssi_min.saturating_sub(10))?)?;
    f.SetSamplingInterval(&PropertyValue::CreateTimeSpan(TimeSpan { Duration: 60 * 10_000_000 })?.cast::<IReference<TimeSpan>>()?)?;
    let s = shared.clone();
    w.Received(&TypedEventHandler::new(move |_, a: Ref<BluetoothLEAdvertisementReceivedEventArgs>| {
        let Some(a) = a.as_ref() else { return Ok(()) };
        let target = s.lid_model.load(Ordering::Acquire);
        let mut buf = [0u8; 32];
        let len = apple_data(a, &mut buf)?;
        let (Some(p), Some(_)) = (logic::parse_proximity(&buf[..len]), logic::lid_open(&buf[..len])) else { return Ok(()) };
        // 戴在耳上時蓋子位元組也是「開」，差別是沒有充電盒電量；盒子打開時才有。
        // 蓋子計數實測不一定每次變，所以改用位址判斷「新的一次開盒」（實測每次開盒、左右耳各換新位址）
        if target == 0 || p.model as u32 != target || p.case.level.is_none() {
            return Ok(());
        }
        let addr = a.BluetoothAddress()?;
        if s.last_addr.swap(addr, Ordering::AcqRel) == addr {
            return Ok(());
        }
        with_state(&s, |st| {
            st.lid_opened = Some(p);
            true
        });
        waker.wake();
        Ok(())
    }))?;
    w.Start()?;
    Ok(w)
}

/// 拿下就暫停（只在正在播放時，並記住是我們暫停的）；戴回去只恢復我們暫停的那次。
fn ear_media(shared: &Shared, worn: bool) {
    use windows::Media::Control::{
        GlobalSystemMediaTransportControlsSessionManager as Manager,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
    };
    let Ok(session) = Manager::RequestAsync().and_then(|op| op.join()).and_then(|m| m.GetCurrentSession()) else { return };
    if worn {
        if shared.paused_by_ear.swap(false, Ordering::AcqRel) {
            let _ = session.TryPlayAsync().and_then(|op| op.join());
        }
        return;
    }
    let playing = session.GetPlaybackInfo().and_then(|i| i.PlaybackStatus()).is_ok_and(|s| s == Status::Playing);
    if playing && session.TryPauseAsync().and_then(|op| op.join()).unwrap_or(false) {
        shared.paused_by_ear.store(true, Ordering::Release);
    }
}

/// 入耳偵測：只在耳機連著且使用者開了設定時常駐。堆疊丟掉弱訊號，同一位址每 2 秒最多通知一次
/// （戴著時位址不換；實測每分鐘約 50 ms CPU，見 decisions.md）。狀態有變才叫醒主執行緒。
fn start_ear(shared: &Arc<Shared>, waker: Waker) -> windows::core::Result<BluetoothLEAdvertisementWatcher> {
    use windows::Foundation::{IReference, PropertyValue, TimeSpan};
    let w = proximity_watcher()?;
    let rssi_min = shared.rssi_min.load(Ordering::Relaxed).clamp(-127, 20) as i16;
    let db = |v: i16| PropertyValue::CreateInt16(v)?.cast::<IReference<i16>>();
    let f = w.SignalStrengthFilter()?;
    f.SetInRangeThresholdInDBm(&db(rssi_min)?)?;
    f.SetOutOfRangeThresholdInDBm(&db(rssi_min.saturating_sub(10))?)?;
    f.SetSamplingInterval(&PropertyValue::CreateTimeSpan(TimeSpan { Duration: 2 * 10_000_000 })?.cast::<IReference<TimeSpan>>()?)?;
    let s = shared.clone();
    w.Received(&TypedEventHandler::new(move |_, a: Ref<BluetoothLEAdvertisementReceivedEventArgs>| {
        let Some(a) = a.as_ref() else { return Ok(()) };
        let target = s.ear_model.load(Ordering::Acquire);
        let mut buf = [0u8; 32];
        let len = apple_data(a, &mut buf)?;
        let (Some(p), Some(worn)) = (logic::parse_proximity(&buf[..len]), logic::in_ear(&buf[..len])) else { return Ok(()) };
        if target == 0 || p.model as u32 != target {
            return Ok(());
        }
        let now = if worn { 2 } else { 1 };
        let before = s.last_ear.swap(now, Ordering::AcqRel);
        // 第一次（不明）只記下狀態，不當成「拿下／戴上」
        if before != 0 && before != now {
            with_state(&s, |st| {
                st.ear = Some(worn);
                true
            });
            waker.wake();
        }
        Ok(())
    }))?;
    w.Start()?;
    Ok(w)
}

fn start_scan(shared: &Arc<Shared>, waker: Waker) -> windows::core::Result<BluetoothLEAdvertisementWatcher> {
    let w = proximity_watcher()?;
    let s = shared.clone();
    w.Received(&TypedEventHandler::new(move |_, a: Ref<BluetoothLEAdvertisementReceivedEventArgs>| {
        let Some(a) = a.as_ref() else { return Ok(()) };
        let target = s.target_model.load(Ordering::Acquire);
        if target == 0 {
            return Ok(());
        }
        let rssi = a.RawSignalStrengthInDBm()? as i32;
        if rssi < s.rssi_min.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut buf = [0u8; 32];
        for m in &a.Advertisement()?.ManufacturerData()? {
            if m.CompanyId()? != logic::APPLE {
                continue;
            }
            let data = m.Data()?;
            let len = (data.Length()? as usize).min(buf.len());
            DataReader::FromBuffer(&data)?.ReadBytes(&mut buf[..len])?;
            let Some(p) = logic::parse_proximity(&buf[..len]) else { continue };
            // 型號要和自己連著的那副一樣；附近有多副同型號時取訊號最強的（自己的通常就在旁邊）
            if p.model as u32 != target {
                continue;
            }
            let best = s.best_rssi.fetch_max(rssi, Ordering::AcqRel).max(rssi);
            if rssi < best - 10 {
                continue;
            }
            let changed = with_state(&s, |st| {
                let changed = st.pods != Some(p);
                st.pods = Some(p);
                changed
            });
            if changed {
                waker.wake();
            }
        }
        Ok(())
    }))?;
    w.Start()?;
    Ok(w)
}
