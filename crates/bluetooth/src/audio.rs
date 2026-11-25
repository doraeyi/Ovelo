//! 藍牙音訊裝置的連線／中斷。
//!
//! Windows 沒有公開「連線這個已配對的藍牙裝置」的 API；設定 App 與 ToothTray 等工具的做法是對藍牙音訊驅動送
//! `KSPROPSETID_BtAudio` 的 `ONESHOT_RECONNECT`／`ONESHOT_DISCONNECT`。路徑：
//! 音訊端點（MMDevice，含未連線的）→ 用 ContainerId 對到藍牙裝置 → 端點的 IDeviceTopology → 接頭另一端的 KS filter
//! → `IKsControl::KsProperty`。所以只有耳機、喇叭這類音訊裝置能從 Ovelo 連線／中斷。
//!
//! 會阻塞（列舉音訊端點、驅動處理），只在背景執行緒呼叫。

use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, DEVICE_STATE_UNPLUGGED, IDeviceTopology, IMMDeviceEnumerator, IPart,
    MMDeviceEnumerator, eAll,
};
use windows::Win32::Media::KernelStreaming::{IKsControl, KSIDENTIFIER, KSIDENTIFIER_0, KSIDENTIFIER_0_0, KSPROPERTY_TYPE_GET};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, STGM_READ};
use windows::Win32::System::Variant::VT_CLSID;
use windows::core::{GUID, Interface};

// bthhfpddi.h：藍牙音訊驅動的屬性集。windows crate 沒有，直接定義。
const KSPROPSETID_BT_AUDIO: GUID = GUID::from_u128(0x7fa06c40_b8f6_4c7e_8556_e8c33a12e54d);
const KSPROPERTY_ONESHOT_RECONNECT: u32 = 0;
const KSPROPERTY_ONESHOT_DISCONNECT: u32 = 1;
// functiondiscoverykeys_devpkey.h：PKEY_Device_ContainerId（要開 Devices_FunctionDiscovery 才有，直接定義）
const PKEY_DEVICE_CONTAINER_ID: PROPERTYKEY =
    PROPERTYKEY { fmtid: GUID::from_u128(0x8c7ed206_3f8a_4827_b3ab_ae9e1faefc6c), pid: 2 };

/// 對 ContainerId 相同的所有藍牙音訊端點送出連線或中斷。至少一個成功時回傳 true。
pub fn set_connected(container: GUID, connect: bool) -> bool {
    unsafe { set_connected_inner(container, connect).unwrap_or(false) }
}

unsafe fn set_connected_inner(container: GUID, connect: bool) -> windows::core::Result<bool> {
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        // 未連線的藍牙耳機端點是 UNPLUGGED；連線中是 ACTIVE
        let mask = if connect { DEVICE_STATE_UNPLUGGED } else { DEVICE_STATE_ACTIVE };
        let list = en.EnumAudioEndpoints(eAll, mask)?;
        let mut ok = false;
        for i in 0..list.GetCount()? {
            let Ok(dev) = list.Item(i) else { continue };
            let Ok(store) = dev.OpenPropertyStore(STGM_READ) else { continue };
            let Ok(v) = store.GetValue(&PKEY_DEVICE_CONTAINER_ID) else { continue };
            // VT_CLSID：puuid 指向 GUID
            let raw = &v.Anonymous.Anonymous;
            if raw.vt != VT_CLSID || raw.Anonymous.puuid.is_null() || *(raw.Anonymous.puuid as *const GUID) != container {
                continue;
            }
            let Ok(topo) = dev.Activate::<IDeviceTopology>(CLSCTX_ALL, None) else { continue };
            let Ok(conn) = topo.GetConnector(0) else { continue };
            let Ok(other) = conn.GetConnectedTo() else { continue };
            let Ok(part) = other.cast::<IPart>() else { continue };
            let Ok(filter_topo) = part.GetTopologyObject() else { continue };
            let Ok(filter_id) = filter_topo.GetDeviceId() else { continue };
            let filter = en.GetDevice(windows::core::PCWSTR(filter_id.0));
            windows::Win32::System::Com::CoTaskMemFree(Some(filter_id.0 as _));
            let Ok(filter) = filter else { continue };
            let Ok(ks) = filter.Activate::<IKsControl>(CLSCTX_ALL, None) else { continue };
            let prop = KSIDENTIFIER {
                Anonymous: KSIDENTIFIER_0 {
                    Anonymous: KSIDENTIFIER_0_0 {
                        Set: KSPROPSETID_BT_AUDIO,
                        Id: if connect { KSPROPERTY_ONESHOT_RECONNECT } else { KSPROPERTY_ONESHOT_DISCONNECT },
                        Flags: KSPROPERTY_TYPE_GET,
                    },
                },
            };
            let mut returned = 0u32;
            if ks
                .KsProperty(&prop, size_of::<KSIDENTIFIER>() as u32, std::ptr::null_mut(), 0, &mut returned)
                .is_ok()
            {
                ok = true;
            }
        }
        Ok(ok)
    }
}

/// 低延遲模式：對這個裝置的播放端點開一條靜音串流，讓藍牙音訊通道一直開著，按播放時不用等它醒來。
/// 只在開始時寫一次靜音，之後不再補資料（串流 underrun 時音訊引擎自己補靜音），所以我們的執行緒不會被週期性叫醒。
/// 丟掉就停止。
pub struct KeepAlive {
    client: windows::Win32::Media::Audio::IAudioClient,
}

impl Drop for KeepAlive {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// 找到這個 ContainerId 的「已連線」播放端點並開始靜音串流。找不到或失敗時回傳 None。
pub fn keep_alive(container: GUID) -> Option<KeepAlive> {
    unsafe { keep_alive_inner(container).ok().flatten() }
}

unsafe fn keep_alive_inner(container: GUID) -> windows::core::Result<Option<KeepAlive>> {
    use windows::Win32::Media::Audio::{
        AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, IAudioClient, IAudioRenderClient, eRender,
    };
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let list = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for i in 0..list.GetCount()? {
            let Ok(dev) = list.Item(i) else { continue };
            let Ok(store) = dev.OpenPropertyStore(STGM_READ) else { continue };
            let Ok(v) = store.GetValue(&PKEY_DEVICE_CONTAINER_ID) else { continue };
            let raw = &v.Anonymous.Anonymous;
            if raw.vt != VT_CLSID || raw.Anonymous.puuid.is_null() || *(raw.Anonymous.puuid as *const GUID) != container {
                continue;
            }
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            let fmt = client.GetMixFormat()?;
            // 1 秒緩衝（單位 100ns）；只填一次
            let r = client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 10_000_000, 0, fmt, None);
            windows::Win32::System::Com::CoTaskMemFree(Some(fmt as _));
            r?;
            let frames = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            render.GetBuffer(frames)?;
            render.ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
            client.Start()?;
            return Ok(Some(KeepAlive { client }));
        }
        Ok(None)
    }
}
