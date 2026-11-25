//! 背景執行緒：裝置清單、電量、AirPods 廣播掃描與連線指令。
//!
//! - 已配對裝置與連線狀態：`DeviceWatcher`（AssociationEndpoint，只要已配對的），`IsConnected` 改變時系統推 Updated。
//! - 電量：`DeviceWatcher`（Device，藍牙 PnP 節點）要求 `DEVPKEY_Bluetooth_Battery`，電量改變時系統推 Updated。
//!   兩邊用 ContainerId 對起來。兩個 watcher 閒置時都是 0 喚醒（見 docs/decisions.md）。
//! - AirPods 廣播：`BluetoothLEAdvertisementWatcher` 只在主執行緒要求時開，到期自動停；
//!   用位元組樣式過濾（`4C 00 07`），別人的一般 BLE 廣播在藍牙堆疊裡就被擋掉，不會叫醒我們。
//! - 這條執行緒本身只等指令（`recv`）；掃描中才用 `recv_timeout` 等到期，不輪詢。
//! - WinRT 事件在系統執行緒池呼叫，只更新 `Shared` 並喚醒主執行緒。

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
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
}

impl Default for Shared {
    fn default() -> Self {
        Shared {
            state: Mutex::default(),
            target_model: AtomicU32::new(0),
            best_rssi: AtomicI32::new(i32::MIN),
            rssi_min: AtomicI32::new(-70),
            stopped: AtomicBool::new(false),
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
    shared.stopped.store(true, Ordering::Release);
    stop_scan(&shared, &mut scan, waker);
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
            name: d.Name()?.to_string(),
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
                d.name = n.to_string();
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

fn start_scan(shared: &Arc<Shared>, waker: Waker) -> windows::core::Result<BluetoothLEAdvertisementWatcher> {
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
