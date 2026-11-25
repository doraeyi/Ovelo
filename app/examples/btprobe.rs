//! 原型：藍牙裝置的連線狀態、電量與 AirPods BLE 廣播，驗證可行性與成本（結論見 docs/decisions.md）。
//!
//! 用法：
//!   cargo run --release --example btprobe -- list
//!       一次列出已配對裝置（AEP）與帶電量屬性的 PnP 裝置節點。
//!   cargo run --release --example btprobe -- watch <秒數>
//!       掛 DeviceWatcher（AEP 連線狀態 + PnP 電量），只印事件；結束時印本行程 CPU 時間。
//!   cargo run --release --example btprobe -- adv <秒數>
//!       開 BluetoothLEAdvertisementWatcher，只收 Apple（0x004C）proximity pairing 訊息，印解析結果、RSSI、
//!       收到幾則，結束時印 CPU 時間。
//!   cargo run --release --example btprobe -- connect <ContainerId> on|off
//!       用藍牙音訊驅動的 KS 屬性連線／中斷耳機。

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Devices::Bluetooth::Advertisement::*;
use windows::Devices::Enumeration::*;
use windows_collections::{IIterable, IMapView};
use windows::Foundation::{IPropertyValue, TypedEventHandler};
use windows::Storage::Streams::DataReader;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::core::{HSTRING, IInspectable, Interface};

// 只要已配對的：不加 IsPaired 條件時系統會真的去掃描附近裝置（實測 30 秒）
const AEP_BT_PAIRED: &str = "(System.Devices.Aep.ProtocolId:=\"{e0cbf06c-cd8b-4647-bb8a-263b43f0f974}\" OR System.Devices.Aep.ProtocolId:=\"{bb7bb05e-5972-42b5-94fc-76eaa7084d49}\") AND System.Devices.Aep.IsPaired:=System.StructuredQueryType.Boolean#True";
const BATTERY: &str = "{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2";

fn cpu_ms() -> u64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    unsafe {
        let (mut a, mut b, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        let _ = GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u);
        let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
        (t(k) + t(u)) / 10_000
    }
}

fn props(list: &[&str]) -> IIterable<HSTRING> {
    IIterable::from(list.iter().map(|s| HSTRING::from(*s)).collect::<Vec<_>>())
}

fn prop(info: &IInspectable) -> String {
    match info.cast::<IPropertyValue>() {
        Ok(v) => {
            if let Ok(b) = v.GetBoolean() {
                return b.to_string();
            }
            if let Ok(b) = v.GetUInt8() {
                return b.to_string();
            }
            if let Ok(s) = v.GetString() {
                return s.to_string();
            }
            if let Ok(g) = v.GetGuid() {
                return format!("{g:?}");
            }
            "?".into()
        }
        Err(_) => "-".into(),
    }
}

fn show(map: &IMapView<HSTRING, IInspectable>, keys: &[&str]) -> String {
    let mut s = String::new();
    for k in keys {
        if let Ok(v) = map.Lookup(&HSTRING::from(*k)) {
            s += &format!(" {}={}", k.rsplit('.').next().unwrap_or(k), prop(&v));
        }
    }
    s
}

const AEP_PROPS: &[&str] = &["System.Devices.Aep.IsConnected", "System.Devices.Aep.ContainerId", "System.Devices.Aep.DeviceAddress", "System.Devices.Aep.Category", "System.Devices.Aep.Bluetooth.Cod.Major", "System.Devices.Aep.Bluetooth.Cod.Minor", "System.Devices.Aep.Bluetooth.Le.Appearance.Category"];
const DEV_PROPS: &[&str] = &[BATTERY, "System.Devices.ContainerId", "System.Devices.HardwareIds"];
// DevQuery：電量屬性存在的裝置節點
fn dev_aqs() -> String {
    std::env::var("AQS").unwrap_or_else(|_| "{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2:<>[]".into())
}

fn list() -> windows::core::Result<()> {
    let t = Instant::now();
    let all = DeviceInformation::FindAllAsyncWithKindAqsFilterAndAdditionalProperties(&HSTRING::from(AEP_BT_PAIRED), &props(AEP_PROPS), DeviceInformationKind::AssociationEndpoint)?.join()?;
    println!("AEP（{} 個，{} ms）", all.Size()?, t.elapsed().as_millis());
    for d in &all {
        println!("  {} paired={}{}", d.Name()?, d.Pairing()?.IsPaired()?, show(&d.Properties()?, AEP_PROPS));
    }
    let t = Instant::now();
    let all = DeviceInformation::FindAllAsyncWithKindAqsFilterAndAdditionalProperties(&HSTRING::from(dev_aqs()), &props(DEV_PROPS), DeviceInformationKind::Device)?.join()?;
    println!("Device 帶電量（{} 個，{} ms）", all.Size()?, t.elapsed().as_millis());
    for d in &all {
        println!("  {} id={}{}", d.Name()?, d.Id()?, show(&d.Properties()?, &[BATTERY, "System.Devices.ContainerId"]));
    }
    Ok(())
}

fn watch(secs: u64) -> windows::core::Result<()> {
    let t0 = Instant::now();
    let mk = |aqs: &str, p: &[&str], kind, tag: &'static str, keys: &'static [&str]| -> windows::core::Result<DeviceWatcher> {
        let w = DeviceInformation::CreateWatcherWithKindAqsFilterAndAdditionalProperties(&HSTRING::from(aqs), &props(p), kind)?;
        w.Added(&TypedEventHandler::new(move |_, d: windows::core::Ref<DeviceInformation>| {
            if let Some(d) = d.as_ref() {
                println!("[{:>6} ms] {tag} Added {}{}", t0.elapsed().as_millis(), d.Name()?, show(&d.Properties()?, keys));
            }
            Ok(())
        }))?;
        w.Updated(&TypedEventHandler::new(move |_, u: windows::core::Ref<DeviceInformationUpdate>| {
            if let Some(u) = u.as_ref() {
                println!("[{:>6} ms] {tag} Updated {}{}", t0.elapsed().as_millis(), u.Id()?, show(&u.Properties()?, keys));
            }
            Ok(())
        }))?;
        w.Removed(&TypedEventHandler::new(move |_, u: windows::core::Ref<DeviceInformationUpdate>| {
            if let Some(u) = u.as_ref() {
                println!("[{:>6} ms] {tag} Removed {}", t0.elapsed().as_millis(), u.Id()?);
            }
            Ok(())
        }))?;
        w.EnumerationCompleted(&TypedEventHandler::new(move |_, _| {
            println!("[{:>6} ms] {tag} EnumerationCompleted", t0.elapsed().as_millis());
            Ok(())
        }))?;
        w.Start()?;
        Ok(w)
    };
    const AEP_KEYS: &[&str] = &["System.Devices.Aep.IsConnected"];
    const DEV_KEYS: &[&str] = &[BATTERY];
    let a = mk(AEP_BT_PAIRED, AEP_PROPS, DeviceInformationKind::AssociationEndpoint, "AEP", AEP_KEYS)?;
    let d = mk(&dev_aqs(), DEV_PROPS, DeviceInformationKind::Device, "DEV", DEV_KEYS)?;
    std::thread::sleep(Duration::from_secs(3));
    let c0 = cpu_ms();
    println!("--- 開始量測 {secs} 秒（請連線／斷線耳機觀察事件）");
    std::thread::sleep(Duration::from_secs(secs));
    println!("--- 期間 CPU {} ms", cpu_ms() - c0);
    a.Stop()?;
    d.Stop()?;
    Ok(())
}

/// Apple proximity pairing（type 0x07）的解析結果。
fn parse(d: &[u8]) -> Option<String> {
    if d.len() < 8 || d[0] != 0x07 {
        return None;
    }
    let model = u16::from_le_bytes([d[3], d[4]]);
    let status = d[5];
    let flip = status & 0x20 == 0;
    let (hi, lo) = (d[6] >> 4, d[6] & 0x0f);
    let (l, r) = if flip { (hi, lo) } else { (lo, hi) };
    let c = d[7] >> 4;
    let case = d[7] & 0x0f;
    let pct = |n: u8| if n <= 10 { format!("{}%", n * 10) } else { "--".into() };
    let lc = c & if flip { 0b0010 } else { 0b0001 } != 0;
    let rc = c & if flip { 0b0001 } else { 0b0010 } != 0;
    let cc = c & 0b0100 != 0;
    Some(format!(
        "model={model:04X} L={}{} R={}{} 盒={}{} status={status:02X} lid={:02X?} raw={:02X?}",
        pct(l),
        if lc { "⚡" } else { "" },
        pct(r),
        if rc { "⚡" } else { "" },
        pct(case),
        if cc { "⚡" } else { "" },
        d.get(8),
        d
    ))
}

fn adv(secs: u64) -> windows::core::Result<()> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    static APPLE: AtomicU32 = AtomicU32::new(0);
    let t0 = Instant::now();
    let w = BluetoothLEAdvertisementWatcher::new()?;
    // 只收 Apple 製造商資料：過濾在藍牙堆疊裡做，別人的廣播不會叫醒我們
    let filter = BluetoothLEAdvertisementFilter::new()?;
    // 比對 AD type 0xFF（製造商資料）開頭 4C 00 07 = Apple + proximity pairing
    let pat = BluetoothLEAdvertisementBytePattern::new()?;
    pat.SetDataType(0xFF)?;
    pat.SetOffset(0)?;
    let w8 = windows::Storage::Streams::DataWriter::new()?;
    w8.WriteBytes(&[0x4C, 0x00, 0x07])?;
    pat.SetData(&w8.DetachBuffer()?)?;
    filter.BytePatterns()?.Append(&pat)?;
    if std::env::var_os("NOFILTER").is_none() {
        w.SetAdvertisementFilter(&filter)?;
    }
    // THROTTLE=秒：讓藍牙堆疊丟掉弱訊號（別人的耳機），且同一裝置每 N 秒最多通知一次
    if let Some(s) = std::env::var("THROTTLE").ok().and_then(|s| s.parse::<i64>().ok()) {
        let f = w.SignalStrengthFilter()?;
        use windows::Foundation::{IReference, PropertyValue, TimeSpan};
        let db = |v: i16| PropertyValue::CreateInt16(v)?.cast::<IReference<i16>>();
        f.SetInRangeThresholdInDBm(&db(-70)?)?;
        f.SetOutOfRangeThresholdInDBm(&db(-80)?)?;
        f.SetSamplingInterval(&PropertyValue::CreateTimeSpan(TimeSpan { Duration: s * 10_000_000 })?.cast::<IReference<TimeSpan>>()?)?;
    }
    let mode = std::env::args().nth(3).unwrap_or_default();
    w.SetScanningMode(if mode == "active" { BluetoothLEScanningMode::Active } else { BluetoothLEScanningMode::Passive })?;
    w.Received(&TypedEventHandler::new(move |_, a: windows::core::Ref<BluetoothLEAdvertisementReceivedEventArgs>| {
        COUNT.fetch_add(1, Ordering::Relaxed);
        let Some(a) = a.as_ref() else { return Ok(()) };
        let rssi = a.RawSignalStrengthInDBm()?;
        for m in &a.Advertisement()?.ManufacturerData()? {
            if m.CompanyId()? != 0x004C {
                continue;
            }
            let buf = m.Data()?;
            let r = DataReader::FromBuffer(&buf)?;
            let mut v = vec![0u8; buf.Length()? as usize];
            r.ReadBytes(&mut v)?;
            if std::env::var_os("NOFILTER").is_some() && v.first() != Some(&0x07) {
                println!("[{:>6} ms] rssi={rssi} apple type={:02X?}", t0.elapsed().as_millis(), v.first());
            }
            if let Some(s) = parse(&v) {
                APPLE.fetch_add(1, Ordering::Relaxed);
                // QUIET：量 CPU 時不印，免得把輸出的成本算進去
                if std::env::var_os("QUIET").is_none() {
                    println!("[{:>6} ms] rssi={rssi} addr={:012X} {s}", t0.elapsed().as_millis(), a.BluetoothAddress()?);
                }
            }
        }
        Ok(())
    }))?;
    let c0 = cpu_ms();
    w.Start()?;
    std::thread::sleep(Duration::from_secs(secs));
    w.Stop()?;
    println!("--- {secs} 秒：Received {} 則，proximity {} 則，CPU {} ms，狀態 {:?}", COUNT.load(Ordering::Relaxed), APPLE.load(Ordering::Relaxed), cpu_ms() - c0, w.Status()?);
    Ok(())
}

fn main() -> windows::core::Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let args: Vec<String> = std::env::args().collect();
    let secs = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(20);
    match args.get(1).map(String::as_str) {
        Some("watch") => watch(secs),
        Some("adv") => adv(secs),
        // btprobe connect <ContainerId 不含大括號> on|off
        Some("connect") => {
            let g = windows::core::GUID::try_from(args[2].as_str()).expect("ContainerId");
            let t = Instant::now();
            let ok = ovelo_bluetooth::audio::set_connected(g, args.get(3).map(String::as_str) != Some("off"));
            println!("結果 {ok}，{} ms", t.elapsed().as_millis());
            Ok(())
        }
        // btprobe keepalive <ContainerId> 秒數：低延遲模式原型，量自己的 CPU
        Some("keepalive") => {
            let g = windows::core::GUID::try_from(args[2].as_str()).expect("ContainerId");
            let secs: u64 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(60);
            let c0 = cpu_ms();
            let k = ovelo_bluetooth::audio::keep_alive(g);
            println!("開始：{}，設定 {} ms", k.is_some(), cpu_ms() - c0);
            let c1 = cpu_ms();
            std::thread::sleep(Duration::from_secs(secs));
            println!("--- {secs} 秒：CPU {} ms", cpu_ms() - c1);
            drop(k);
            Ok(())
        }
        _ => list(),
    }
}
