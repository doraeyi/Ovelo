//! 麥克風靜音：預設的錄音裝置（「通訊」與「一般」兩個角色，會議軟體通常用通訊裝置）一起靜音或取消。
//!
//! Core Audio 的呼叫很快，但要 COM；放在一條短命的背景執行緒（MTA），做完回報結果就結束，不常駐。

use std::sync::mpsc::Sender;

use ovelo_api::Waker;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eCommunications, eConsole};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};

/// 要做的事：讀目前狀態，或設定成靜音／取消。
#[derive(Clone, Copy)]
pub enum Op {
    Read,
    Set(bool),
}

/// 背景執行；結果（None = 沒有錄音裝置）送到 `tx` 並喚醒模組。
pub fn spawn(op: Op, tx: Sender<Option<bool>>, waker: Waker) {
    let _ = std::thread::Builder::new().stack_size(128 * 1024).spawn(move || {
        let _ = tx.send(run(op));
        waker.wake();
    });
}

pub fn read() -> Option<bool> {
    run(Op::Read)
}

fn run(op: Op) -> Option<bool> {
    unsafe {
        let init = CoInitializeEx(None, COINIT_MULTITHREADED);
        let result = (|| {
            let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            let mut state = None;
            for role in [eCommunications, eConsole] {
                let Ok(vol) = e.GetDefaultAudioEndpoint(eCapture, role).and_then(|d| d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None))
                else {
                    continue;
                };
                if let Op::Set(m) = op {
                    let _ = vol.SetMute(m, std::ptr::null());
                }
                if state.is_none() {
                    state = vol.GetMute().ok().map(|b| b.as_bool());
                }
            }
            state
        })();
        if init.is_ok() {
            CoUninitialize();
        }
        result
    }
}
