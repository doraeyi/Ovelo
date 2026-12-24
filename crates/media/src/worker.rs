//! 背景執行緒：和系統媒體控制（SMTC）打交道。
//!
//! - WinRT 事件在系統的執行緒池觸發，處理函式只把一個 [`Cmd`] 丟進 channel；
//!   真正的查詢（含非同步呼叫的 `join`）都在這條執行緒依序做，主執行緒永遠不會被阻塞。
//! - 結果寫進共用的 [`Inbox`]（同一欄位只留最新的一筆，不會堆積），需要時才 `wake` 主執行緒。
//! - **面板收起時**：取消訂閱 `TimelinePropertiesChanged`（有些播放器每秒觸發），
//!   播放狀態改變也只記下不喚醒；只有「換歌」會喚醒主執行緒（為了即時活動）。
//! - 專輯封面在這裡用 WIC 解碼、裁成正方形、縮到顯示大小，只把像素交給主執行緒。
//!   播放器常常先換歌名、封面晚一步才換，所以同一首歌的通知也會重讀封面，像素有變才交出去。
//! - 系統音量用 Core Audio 的 `IAudioEndpointVolume`：音量改變、預設輸出裝置改變都由系統回呼通知，
//!   不輪詢；收起時只記下、不喚醒。

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ovelo_api::Waker;
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Storage::Streams::IRandomAccessStreamReference;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::Endpoints::{
    IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl,
};
use windows::Win32::Media::Audio::{
    AUDIO_VOLUME_NOTIFICATION_DATA, DEVICE_STATE, EDataFlow, ERole, IMMDeviceEnumerator, IMMNotificationClient,
    IMMNotificationClient_Impl, MMDeviceEnumerator, eMultimedia, eRender,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory, IWICPalette,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
    WICRect,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IStream,
};
use windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
use windows::Win32::System::WinRT::CreateStreamOverRandomAccessStream;
use windows::core::{PCWSTR, implement};

use crate::logic;

/// 封面解碼後的邊長（像素）。顯示大小 68 DIP 的兩倍，200% 縮放下仍然清晰；約 72 KB。
pub const ART_PX: u32 = 136;

/// 曲目資訊變更後等這麼久再讀：有些播放器換歌時會連續觸發好幾次（先給曲名、再給歌手和封面）。
const MEDIA_DEBOUNCE: Duration = Duration::from_millis(300);

pub enum Cmd {
    /// 目前的媒體工作階段換了（換播放器、播放器開啟或關閉）。
    Session,
    Media,
    Playback,
    Timeline,
    /// 面板展開／收起。
    Visible(bool),
    Prev,
    TogglePlay,
    Next,
    /// 開啟或關閉音量功能（設定 `show_volume`）。
    Audio(bool),
    /// 系統回報音量改變：(0.0 ~ 1.0, 靜音)。
    VolumeChanged(f32, bool),
    /// 預設輸出裝置換了（例如插上耳機），要重新綁定。
    AudioDevice,
    SetVolume(f32),
    ToggleMute,
    Quit,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    /// 有沒有任何媒體工作階段。沒有時顯示空狀態。
    pub present: bool,
    pub title: String,
    pub artist: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Playback {
    pub playing: bool,
    pub rate: f64,
    pub can_prev: bool,
    pub can_toggle: bool,
    pub can_next: bool,
}

impl Default for Playback {
    fn default() -> Self {
        Playback { playing: false, rate: 1.0, can_prev: false, can_toggle: false, can_next: false }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Timeline {
    pub pos_ms: u64,
    pub dur_ms: u64,
    /// 取樣的時間點，主執行緒從這裡往後推算。
    pub at: Instant,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Volume {
    /// 有沒有可用的輸出裝置。
    pub available: bool,
    pub level: f32,
    pub muted: bool,
}

/// 封面像素：premultiplied BGRA。
pub struct Art {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl Art {
    /// 用來判斷封面有沒有變。
    fn signature(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.pixels.hash(&mut h);
        h.finish()
    }
}

/// 背景執行緒交給主執行緒的最新狀態。每個欄位 `Some` 表示有更新，主執行緒取走後清空。
#[derive(Default)]
pub struct Inbox {
    pub track: Option<Track>,
    /// `Some(None)` 表示封面被清掉（新曲目沒有封面）。
    pub art: Option<Option<Art>>,
    pub playback: Option<Playback>,
    pub timeline: Option<Timeline>,
    pub volume: Option<Volume>,
}

pub type Shared = Arc<Mutex<Inbox>>;

pub fn take(shared: &Shared) -> Inbox {
    std::mem::take(&mut *shared.lock().unwrap_or_else(PoisonError::into_inner))
}

/// 啟動背景執行緒，回傳送指令用的 Sender。
pub fn spawn(shared: Shared, waker: Waker, visible: bool, audio: bool) -> std::io::Result<Sender<Cmd>> {
    let (tx, rx) = channel();
    let events = tx.clone();
    std::thread::Builder::new()
        .name("ovelo-media".into())
        // WinRT／WIC 呼叫比一般背景工作深一些；堆疊是保留位址，實際用到才配置
        .stack_size(256 * 1024)
        .spawn(move || run(shared, waker, events, rx, visible, audio))?;
    Ok(tx)
}

fn run(shared: Shared, waker: Waker, events: Sender<Cmd>, rx: Receiver<Cmd>, visible: bool, audio: bool) {
    // MTA：WinRT 的非同步呼叫可以直接在這條執行緒上等結果，事件也不需要訊息迴圈
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let mut w = Worker {
        shared,
        waker,
        events,
        visible,
        manager: None,
        manager_tokens: [0; 2],
        session: None,
        session_tokens: [None; 3],
        track: Track::default(),
        art_sig: None,
        art_rechecked: false,
        art_stale: false,
        playback: Playback::default(),
        wic: None,
        audio: None,
    };
    w.init();
    w.set_audio(audio);

    let mut media_due: Option<Instant> = None;
    loop {
        let cmd = match media_due {
            Some(due) => match rx.recv_timeout(due.saturating_duration_since(Instant::now())) {
                Ok(cmd) => cmd,
                Err(RecvTimeoutError::Timeout) => {
                    media_due = None;
                    w.refresh_media();
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            },
            // 沒事做時就睡在 channel 上，等系統事件或主執行緒的指令
            None => match rx.recv() {
                Ok(cmd) => cmd,
                Err(_) => break,
            },
        };
        match cmd {
            Cmd::Session => {
                media_due = None;
                w.switch_session();
            }
            Cmd::Media => {
                media_due.get_or_insert_with(|| Instant::now() + MEDIA_DEBOUNCE);
            }
            Cmd::Playback => w.refresh_playback(false),
            Cmd::Timeline => w.refresh_timeline(),
            Cmd::Visible(v) => w.set_visible(v),
            Cmd::Prev | Cmd::TogglePlay | Cmd::Next => w.control(&cmd),
            Cmd::Audio(on) => w.set_audio(on),
            Cmd::VolumeChanged(level, muted) => w.volume_changed(level, muted),
            Cmd::AudioDevice => w.bind_endpoint(),
            Cmd::SetVolume(level) => w.set_volume(level),
            Cmd::ToggleMute => w.toggle_mute(),
            Cmd::Quit => break,
        }
    }

    w.shutdown();
    drop(w);
    if com {
        unsafe { CoUninitialize() };
    }
}

struct Worker {
    shared: Shared,
    waker: Waker,
    /// 給 WinRT 事件處理函式複製用。
    events: Sender<Cmd>,
    visible: bool,
    manager: Option<Manager>,
    manager_tokens: [i64; 2],
    session: Option<Session>,
    /// MediaPropertiesChanged、PlaybackInfoChanged、TimelinePropertiesChanged（只在展開時訂閱）。
    session_tokens: [Option<i64>; 3],
    track: Track,
    /// 目前封面像素的雜湊；None 表示沒有封面。
    art_sig: Option<u64>,
    /// 收起時這首歌已經重讀過一次封面。有些播放器會一直送通知，收起時不能每次都解碼。
    art_rechecked: bool,
    /// 收起時略過了封面的通知，下次展開要重讀。
    art_stale: bool,
    playback: Playback,
    wic: Option<IWICImagingFactory>,
    /// 音量功能關閉時是 None，不載入任何音訊元件。
    audio: Option<Audio>,
}

struct Audio {
    enumerator: IMMDeviceEnumerator,
    /// 預設裝置變更通知。
    client: IMMNotificationClient,
    /// 目前預設輸出裝置的音量介面與註冊在上面的回呼。沒有輸出裝置時是 None。
    endpoint: Option<(IAudioEndpointVolume, IAudioEndpointVolumeCallback)>,
    last: Volume,
}

/// 系統音量改變的回呼（在系統的音訊執行緒觸發），只轉成指令。
#[implement(IAudioEndpointVolumeCallback)]
struct VolumeCallback {
    tx: Sender<Cmd>,
}

impl IAudioEndpointVolumeCallback_Impl for VolumeCallback_Impl {
    fn OnNotify(&self, data: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> windows::core::Result<()> {
        if let Some(d) = unsafe { data.as_ref() } {
            let _ = self.tx.send(Cmd::VolumeChanged(d.fMasterVolume, d.bMuted.as_bool()));
        }
        Ok(())
    }
}

/// 預設輸出裝置變更的回呼。文件規定這裡不能做阻塞的事，所以只丟指令。
#[implement(IMMNotificationClient)]
struct DeviceCallback {
    tx: Sender<Cmd>,
}

impl IMMNotificationClient_Impl for DeviceCallback_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> windows::core::Result<()> {
        if flow == eRender && role == eMultimedia {
            let _ = self.tx.send(Cmd::AudioDevice);
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> windows::core::Result<()> {
        Ok(())
    }
}

/// 建立一個「收到事件就丟指令」的處理函式。
fn handler<S, A>(tx: &Sender<Cmd>, make: fn() -> Cmd) -> TypedEventHandler<S, A>
where
    S: windows::core::RuntimeType + 'static,
    A: windows::core::RuntimeType + 'static,
{
    let tx = tx.clone();
    TypedEventHandler::new(move |_, _| {
        let _ = tx.send(make());
        Ok(())
    })
}

impl Worker {
    fn init(&mut self) {
        // 媒體服務不可用（極少見）時就一直是空狀態，不報錯
        let Ok(manager) = Manager::RequestAsync().and_then(|op| op.join()) else {
            self.publish_empty();
            return;
        };
        let current = manager.CurrentSessionChanged(&handler(&self.events, || Cmd::Session));
        // 有些情況只觸發 SessionsChanged（例如唯一的播放器關閉），一起聽
        let sessions = manager.SessionsChanged(&handler(&self.events, || Cmd::Session));
        self.manager_tokens = [current.unwrap_or(0), sessions.unwrap_or(0)];
        self.manager = Some(manager);
        self.switch_session();
    }

    fn shutdown(&mut self) {
        self.set_audio(false);
        self.unsubscribe_session();
        if let Some(m) = self.manager.take() {
            let _ = m.RemoveCurrentSessionChanged(self.manager_tokens[0]);
            let _ = m.RemoveSessionsChanged(self.manager_tokens[1]);
        }
    }

    /// 寫進 Inbox；`significant` 或面板展開時才喚醒主執行緒。
    fn publish(&self, significant: bool, f: impl FnOnce(&mut Inbox)) {
        f(&mut self.shared.lock().unwrap_or_else(PoisonError::into_inner));
        if significant || self.visible {
            self.waker.wake();
        }
    }

    fn publish_empty(&mut self) {
        let was_present = self.track.present;
        self.track = Track::default();
        self.art_sig = None;
        self.art_stale = false;
        self.playback = Playback::default();
        let track = self.track.clone();
        self.publish(was_present || self.visible, |i| {
            i.track = Some(track);
            i.art = Some(None);
            i.playback = Some(Playback::default());
            i.timeline = Some(Timeline { pos_ms: 0, dur_ms: 0, at: Instant::now() });
        });
    }

    fn unsubscribe_session(&mut self) {
        if let Some(s) = &self.session {
            let [media, playback, timeline] = &mut self.session_tokens;
            if let Some(t) = media.take() {
                let _ = s.RemoveMediaPropertiesChanged(t);
            }
            if let Some(t) = playback.take() {
                let _ = s.RemovePlaybackInfoChanged(t);
            }
            if let Some(t) = timeline.take() {
                let _ = s.RemoveTimelinePropertiesChanged(t);
            }
        }
    }

    fn subscribe_timeline(&mut self) {
        if let (Some(s), None) = (&self.session, self.session_tokens[2]) {
            self.session_tokens[2] = s.TimelinePropertiesChanged(&handler(&self.events, || Cmd::Timeline)).ok();
        }
    }

    fn unsubscribe_timeline(&mut self) {
        if let (Some(s), Some(t)) = (&self.session, self.session_tokens[2].take()) {
            let _ = s.RemoveTimelinePropertiesChanged(t);
        }
    }

    fn switch_session(&mut self) {
        self.unsubscribe_session();
        self.session = self.manager.as_ref().and_then(|m| m.GetCurrentSession().ok());
        let Some(s) = &self.session else {
            self.publish_empty();
            return;
        };
        self.session_tokens[0] = s.MediaPropertiesChanged(&handler(&self.events, || Cmd::Media)).ok();
        self.session_tokens[1] = s.PlaybackInfoChanged(&handler(&self.events, || Cmd::Playback)).ok();
        if self.visible {
            self.subscribe_timeline();
        }
        self.refresh_media();
        self.refresh_playback(true);
    }

    fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        if visible {
            // 收起期間沒有追蹤進度，展開時重新取一次最新狀態
            self.subscribe_timeline();
            self.refresh_playback(true);
            if std::mem::take(&mut self.art_stale) {
                self.refresh_media();
            }
            if let Some(a) = &self.audio {
                let volume = a.last;
                self.publish(false, |i| i.volume = Some(volume));
            }
        } else {
            self.unsubscribe_timeline();
        }
    }

    fn refresh_media(&mut self) {
        let Some(s) = &self.session else { return };
        let Ok(props) = s.TryGetMediaPropertiesAsync().and_then(|op| op.join()) else { return };
        let title = props.Title().map(|h| h.to_string()).unwrap_or_default();
        let mut artist = props.Artist().map(|h| h.to_string()).unwrap_or_default();
        if artist.is_empty() {
            artist = props.AlbumArtist().map(|h| h.to_string()).unwrap_or_default();
        }
        let thumb = props.Thumbnail().ok();

        let changed = !self.track.present || title != self.track.title || artist != self.track.artist;
        if changed {
            let art = thumb.as_ref().and_then(|t| self.decode_art(t));
            self.art_sig = art.as_ref().map(Art::signature);
            self.art_rechecked = false;
            self.art_stale = false;
            self.track = Track { present: true, title, artist };
            let track = self.track.clone();
            // 換歌：即使面板收起也要喚醒（主執行緒要顯示即時活動）
            self.publish(true, |i| {
                i.track = Some(track);
                i.art = Some(art);
            });
        } else if self.visible || !self.art_rechecked {
            // 同一首歌：封面可能晚一步才到，剛才讀到的也可能還是上一首的
            self.art_rechecked = !self.visible;
            self.refresh_art(thumb.as_ref());
        } else {
            self.art_stale = true;
        }
    }

    /// 重讀目前這首歌的封面，和上次不同才交給主執行緒。
    fn refresh_art(&mut self, thumb: Option<&IRandomAccessStreamReference>) {
        let art = thumb.and_then(|t| self.decode_art(t));
        // 有封面但讀取失敗：保留原本的
        if thumb.is_some() && art.is_none() {
            return;
        }
        let sig = art.as_ref().map(Art::signature);
        if sig != self.art_sig {
            self.art_sig = sig;
            self.publish(false, |i| i.art = Some(art));
        }
    }

    fn refresh_playback(&mut self, force: bool) {
        let Some(s) = &self.session else { return };
        let Ok(info) = s.GetPlaybackInfo() else { return };
        let playing = info.PlaybackStatus().is_ok_and(|st| st == Status::Playing);
        let rate = logic::sane_rate(info.PlaybackRate().ok().and_then(|r| r.Value().ok()));
        let controls = info.Controls().ok();
        let flag = |f: fn(&windows::Media::Control::GlobalSystemMediaTransportControlsSessionPlaybackControls) -> windows::core::Result<bool>| {
            controls.as_ref().is_some_and(|c| f(c).unwrap_or(false))
        };
        let pb = Playback {
            playing,
            rate,
            can_prev: flag(|c| c.IsPreviousEnabled()),
            can_toggle: flag(|c| c.IsPlayPauseToggleEnabled()),
            can_next: flag(|c| c.IsNextEnabled()),
        };
        if pb == self.playback && !force {
            return;
        }
        self.playback = pb;
        // 播放／暫停時位置的基準也要重取，主執行緒的推算才不會飄
        let timeline = self.sample_timeline();
        self.publish(false, |i| {
            i.playback = Some(pb);
            if timeline.is_some() {
                i.timeline = timeline;
            }
        });
    }

    fn refresh_timeline(&mut self) {
        if let Some(t) = self.sample_timeline() {
            self.publish(false, |i| i.timeline = Some(t));
        }
    }

    fn sample_timeline(&self) -> Option<Timeline> {
        let tl = self.session.as_ref()?.GetTimelineProperties().ok()?;
        let ticks = |r: windows::core::Result<windows::Foundation::TimeSpan>| r.map(|t| t.Duration).unwrap_or(0);
        let updated = tl.LastUpdatedTime().map(|d| d.UniversalTime).unwrap_or(0);
        let now = unsafe { GetSystemTimePreciseAsFileTime() };
        let now = (i64::from(now.dwHighDateTime) << 32) | i64::from(now.dwLowDateTime);
        let (pos_ms, dur_ms) = logic::timeline_ms(
            ticks(tl.StartTime()),
            ticks(tl.EndTime()),
            ticks(tl.Position()),
            updated,
            now,
            self.playback.playing,
            self.playback.rate,
        );
        Some(Timeline { pos_ms, dur_ms, at: Instant::now() })
    }

    fn control(&self, cmd: &Cmd) {
        let Some(s) = &self.session else { return };
        // 結果會透過 PlaybackInfoChanged／MediaPropertiesChanged 回來，這裡不用處理
        let _ = match cmd {
            Cmd::Prev => s.TrySkipPreviousAsync().and_then(|op| op.join()),
            Cmd::TogglePlay => s.TryTogglePlayPauseAsync().and_then(|op| op.join()),
            Cmd::Next => s.TrySkipNextAsync().and_then(|op| op.join()),
            _ => return,
        };
    }

    // ── 系統音量 ──────────────────────────────────────────

    fn set_audio(&mut self, on: bool) {
        if on && self.audio.is_none() {
            let created = unsafe { CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) };
            let Ok(enumerator) = created else {
                self.publish(false, |i| i.volume = Some(Volume::default()));
                return;
            };
            let client: IMMNotificationClient = DeviceCallback { tx: self.events.clone() }.into();
            let _ = unsafe { enumerator.RegisterEndpointNotificationCallback(&client) };
            self.audio = Some(Audio { enumerator, client, endpoint: None, last: Volume::default() });
            self.bind_endpoint();
        } else if !on && let Some(mut a) = self.audio.take() {
            Self::unbind(&mut a);
            let _ = unsafe { a.enumerator.UnregisterEndpointNotificationCallback(&a.client) };
        }
    }

    fn unbind(a: &mut Audio) {
        if let Some((vol, cb)) = a.endpoint.take() {
            let _ = unsafe { vol.UnregisterControlChangeNotify(&cb) };
        }
    }

    /// 綁定目前的預設輸出裝置，並回報一次音量。
    fn bind_endpoint(&mut self) {
        let Some(a) = self.audio.as_mut() else { return };
        Self::unbind(a);
        let endpoint = unsafe {
            a.enumerator
                .GetDefaultAudioEndpoint(eRender, eMultimedia)
                .and_then(|d| d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None))
        };
        let mut volume = Volume::default();
        if let Ok(vol) = endpoint {
            let cb: IAudioEndpointVolumeCallback = VolumeCallback { tx: self.events.clone() }.into();
            if unsafe { vol.RegisterControlChangeNotify(&cb) }.is_ok() {
                volume = Volume {
                    available: true,
                    level: unsafe { vol.GetMasterVolumeLevelScalar() }.unwrap_or(0.0),
                    muted: unsafe { vol.GetMute() }.is_ok_and(|m| m.as_bool()),
                };
                a.endpoint = Some((vol, cb));
            }
        }
        a.last = volume;
        self.publish(false, |i| i.volume = Some(volume));
    }

    fn volume_changed(&mut self, level: f32, muted: bool) {
        let Some(a) = self.audio.as_mut() else { return };
        let volume = Volume { available: true, level, muted };
        if volume == a.last {
            return;
        }
        a.last = volume;
        self.publish(false, |i| i.volume = Some(volume));
    }

    fn set_volume(&self, level: f32) {
        let Some((vol, _)) = self.audio.as_ref().and_then(|a| a.endpoint.as_ref()) else { return };
        unsafe {
            // 拉音量時順便解除靜音，和 Windows 音量面板的行為一致
            if vol.GetMute().is_ok_and(|m| m.as_bool()) {
                let _ = vol.SetMute(false, std::ptr::null());
            }
            let _ = vol.SetMasterVolumeLevelScalar(level.clamp(0.0, 1.0), std::ptr::null());
        }
    }

    fn toggle_mute(&self) {
        let Some((vol, _)) = self.audio.as_ref().and_then(|a| a.endpoint.as_ref()) else { return };
        unsafe {
            let muted = vol.GetMute().is_ok_and(|m| m.as_bool());
            let _ = vol.SetMute(!muted, std::ptr::null());
        }
    }

    // ── 封面 ──────────────────────────────────────────────

    fn wic(&mut self) -> Option<&IWICImagingFactory> {
        if self.wic.is_none() {
            self.wic = unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }.ok();
        }
        self.wic.as_ref()
    }

    /// 讀取縮圖 → WIC 解碼 → 裁成置中正方形 → 縮到 ART_PX → 轉成 premultiplied BGRA。
    fn decode_art(&mut self, thumb: &IRandomAccessStreamReference) -> Option<Art> {
        let stream = thumb.OpenReadAsync().and_then(|op| op.join()).ok()?;
        let wic = self.wic()?;
        unsafe {
            let istream: IStream = CreateStreamOverRandomAccessStream(&stream).ok()?;
            let decoder = wic.CreateDecoderFromStream(&istream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
            let frame = decoder.GetFrame(0).ok()?;
            let (mut w, mut h) = (0, 0);
            frame.GetSize(&mut w, &mut h).ok()?;
            let (x, y, side) = logic::center_square(w, h)?;
            let clipper = wic.CreateBitmapClipper().ok()?;
            let crop = WICRect { X: x as i32, Y: y as i32, Width: side as i32, Height: side as i32 };
            clipper.Initialize(&frame, &crop).ok()?;
            let out = ART_PX.min(side);
            let scaler = wic.CreateBitmapScaler().ok()?;
            scaler.Initialize(&clipper, out, out, WICBitmapInterpolationModeFant).ok()?;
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
            let mut pixels = vec![0u8; (out * out * 4) as usize];
            converter.CopyPixels(std::ptr::null(), out * 4, &mut pixels).ok()?;
            Some(Art { width: out, height: out, pixels })
        }
    }
}
