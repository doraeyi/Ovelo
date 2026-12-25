//! 背景執行緒：聽系統媒體控制（SMTC）的事件取得曲目與播放進度，並向 LRCLIB 抓歌詞。
//!
//! - 只在面板第一次看得到時才啟動（模組沒加進面板、或從沒展開過，就完全不連網、不開執行緒）。
//! - WinRT 事件在系統的執行緒池觸發，處理函式只把 [`Cmd`] 丟進 channel；查詢都在這條執行緒依序做。
//! - **面板收起時**：取消訂閱 `TimelinePropertiesChanged`，換歌只記下、不喚醒主執行緒、不抓歌詞；
//!   展開時再一次取最新狀態並補抓。
//! - 抓歌詞另開短命的執行緒（WinHTTP 會阻塞數秒），結果丟回這條執行緒的 channel。
//!   每首歌只抓一次，結果（含「找不到」）快取在記憶體；網路錯誤不快取，下次展開或換歌再試。
//! - 有些播放器換歌時先給歌名、過一兩秒才更新長度，用上一首的長度會查不到：
//!   長度變了、而且之前是「找不到」，就用新的長度重查（每首最多 [`MAX_RETRIES`] 次）。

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
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory, IWICPalette,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
    WICRect,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IStream,
};
use windows::Win32::System::WinRT::CreateStreamOverRandomAccessStream;
use windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;

use crate::http::{self, Reply};
use crate::logic::{self, Found, Line};

/// 曲目資訊變更後等這麼久再讀：有些播放器換歌時會連續觸發好幾次（先給曲名、再給歌手）。
const MEDIA_DEBOUNCE: Duration = Duration::from_millis(300);
/// 記憶體裡最多快取幾首歌的歌詞（一首約數 KB）。
const CACHE_MAX: usize = 64;
/// 長度改變時最多重查幾次。直播的長度會一直變，不能無限重查。
const MAX_RETRIES: u8 = 2;

pub enum Cmd {
    Session,
    Media,
    Playback,
    Timeline,
    Visible(bool),
    /// 抓歌詞的執行緒回報結果：(快取鍵, 查詢時用的長度, 結果；None 表示網路錯誤)。
    Fetched(String, u64, Option<Found>),
    /// 開啟或關閉影片背景（關閉時不解碼封面）。
    Video(bool),
    /// 使用者點了「連不上…點一下重試」。
    Retry,
    Quit,
}

/// 主執行緒要顯示的歌詞狀態。
#[derive(Clone, Debug)]
pub enum Lyrics {
    /// 沒有播放中的媒體。
    NoMedia,
    Loading,
    Synced(Arc<Vec<Line>>),
    Instrumental,
    /// 找不到。
    None,
    /// 網路不通或歌詞網站沒回應：不代表沒有歌詞，可以重試。
    Failed,
}

#[derive(Clone, Copy, Debug)]
pub struct Timeline {
    pub pos_ms: u64,
    pub playing: bool,
    pub rate: f64,
    /// 取樣的時間點，主執行緒從這裡往後推算。
    pub at: Instant,
}

/// 背景執行緒交給主執行緒的最新狀態。`Some` 表示有更新，主執行緒取走後清空。
#[derive(Default)]
pub struct Inbox {
    pub lyrics: Option<Lyrics>,
    pub timeline: Option<Timeline>,
    /// 換歌或換播放器：（播放器的 AppUserModelId, 曲名），用來找要擷取的視窗。
    pub source: Option<(String, String)>,
    /// 封面縮圖（影片背景開啟時才有；`Some(None)` 表示清掉）。
    pub art: Option<Option<Art>>,
}

/// 封面像素：premultiplied BGRA，已裁成卡片的比例。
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

pub type Shared = Arc<Mutex<Inbox>>;

pub fn take(shared: &Shared) -> Inbox {
    std::mem::take(&mut *shared.lock().unwrap_or_else(PoisonError::into_inner))
}

pub fn spawn(shared: Shared, waker: Waker, video: bool) -> std::io::Result<Sender<Cmd>> {
    let (tx, rx) = channel();
    let events = tx.clone();
    std::thread::Builder::new()
        .name("ovelo-lyrics".into())
        .stack_size(256 * 1024)
        .spawn(move || run(shared, waker, events, rx, video))?;
    Ok(tx)
}

fn run(shared: Shared, waker: Waker, events: Sender<Cmd>, rx: Receiver<Cmd>, video: bool) {
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let mut w = Worker {
        shared,
        waker,
        events,
        visible: true,
        manager: None,
        manager_tokens: [0; 2],
        session: None,
        session_tokens: [None; 3],
        track: None,
        dur_ms: 0,
        playing: false,
        rate: 1.0,
        cache: Vec::new(),
        pending: None,
        video,
        thumb: None,
        art_sig: None,
        wic: None,
    };
    w.init();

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
            Cmd::Playback => w.refresh_playback(),
            Cmd::Timeline => w.publish_timeline(),
            Cmd::Visible(v) => w.set_visible(v),
            Cmd::Fetched(key, asked_ms, found) => w.fetched(key, asked_ms, found),
            Cmd::Video(on) => w.set_video(on),
            Cmd::Retry => w.publish_lyrics(),
            Cmd::Quit => break,
        }
    }

    w.shutdown();
    drop(w);
    if com {
        unsafe { CoUninitialize() };
    }
}

/// 目前播放中的曲目。
struct Track {
    key: String,
    artist: String,
    title: String,
    album: String,
    /// 因為長度改變重查過幾次。
    retries: u8,
}

struct Worker {
    shared: Shared,
    waker: Waker,
    events: Sender<Cmd>,
    visible: bool,
    manager: Option<Manager>,
    manager_tokens: [i64; 2],
    session: Option<Session>,
    /// MediaPropertiesChanged、PlaybackInfoChanged、TimelinePropertiesChanged（只在看得到時訂閱）。
    session_tokens: [Option<i64>; 3],
    track: Option<Track>,
    dur_ms: u64,
    playing: bool,
    rate: f64,
    /// (快取鍵, 結果, 查詢時用的長度)，最舊的在前面。
    cache: Vec<(String, Lyrics, u64)>,
    /// 正在抓的快取鍵，避免同一首歌重複抓。
    pending: Option<String>,
    video: bool,
    /// 目前曲目的縮圖（影片背景開啟時才解碼）。
    thumb: Option<IRandomAccessStreamReference>,
    /// 已經交給主執行緒的封面像素的雜湊；None 表示沒有封面。
    art_sig: Option<u64>,
    wic: Option<IWICImagingFactory>,
}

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
        let Ok(manager) = Manager::RequestAsync().and_then(|op| op.join()) else {
            self.publish(|i| i.lyrics = Some(Lyrics::NoMedia));
            return;
        };
        let current = manager.CurrentSessionChanged(&handler(&self.events, || Cmd::Session));
        let sessions = manager.SessionsChanged(&handler(&self.events, || Cmd::Session));
        self.manager_tokens = [current.unwrap_or(0), sessions.unwrap_or(0)];
        self.manager = Some(manager);
        self.switch_session();
    }

    fn shutdown(&mut self) {
        self.unsubscribe_session();
        if let Some(m) = self.manager.take() {
            let _ = m.RemoveCurrentSessionChanged(self.manager_tokens[0]);
            let _ = m.RemoveSessionsChanged(self.manager_tokens[1]);
        }
    }

    /// 寫進 Inbox；看得到時才喚醒主執行緒（收起時主執行緒不畫，展開時會自己來拿）。
    fn publish(&self, f: impl FnOnce(&mut Inbox)) {
        f(&mut self.shared.lock().unwrap_or_else(PoisonError::into_inner));
        if self.visible {
            self.waker.wake();
        }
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

    fn switch_session(&mut self) {
        self.unsubscribe_session();
        self.session = self.manager.as_ref().and_then(|m| m.GetCurrentSession().ok());
        let Some(s) = &self.session else {
            self.track = None;
            self.thumb = None;
            self.art_sig = None;
            self.publish(|i| {
                i.lyrics = Some(Lyrics::NoMedia);
                i.source = Some((String::new(), String::new()));
                i.art = Some(None);
            });
            return;
        };
        self.session_tokens[0] = s.MediaPropertiesChanged(&handler(&self.events, || Cmd::Media)).ok();
        self.session_tokens[1] = s.PlaybackInfoChanged(&handler(&self.events, || Cmd::Playback)).ok();
        if self.visible {
            self.subscribe_timeline();
        }
        self.track = None;
        self.refresh_media();
        self.refresh_playback();
    }

    fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        if visible {
            // 收起期間沒有追蹤進度也沒抓歌詞，展開時一次補齊
            self.subscribe_timeline();
            self.refresh_media();
            self.refresh_playback();
            self.publish_lyrics();
        } else if let (Some(s), Some(t)) = (&self.session, self.session_tokens[2].take()) {
            let _ = s.RemoveTimelinePropertiesChanged(t);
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
        let album = props.AlbumTitle().map(|h| h.to_string()).unwrap_or_default();
        let thumb = props.Thumbnail().ok();
        let key = format!("{artist}\u{1}{title}");
        if self.track.as_ref().is_some_and(|t| t.key == key) {
            // 播放器常常先換歌名、封面晚一步才換，剛才讀到的可能還是上一首的。收起時只記下，展開會再走到這裡
            self.thumb = thumb;
            if self.video && self.visible {
                self.refresh_art();
            }
            return;
        }
        let aumid = s.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default();
        let source = (aumid, title.clone());
        self.track = Some(Track { key, artist, title, album, retries: 0 });
        self.thumb = thumb;
        let art = if self.video { self.decode_thumb() } else { None };
        self.art_sig = art.as_ref().map(Art::signature);
        self.publish(|i| {
            i.source = Some(source);
            i.art = Some(art);
        });
        // 長度要在換歌後重取，查詢時要帶
        self.publish_timeline();
        self.publish_lyrics();
    }

    /// 依目前曲目發布歌詞狀態：快取有就直接用，沒有就（看得到時）開始抓。
    fn publish_lyrics(&mut self) {
        let lyrics = match &self.track {
            None => Lyrics::NoMedia,
            Some(t) if t.title.is_empty() => Lyrics::None,
            Some(t) => match self.cache.iter().find(|(k, ..)| *k == t.key) {
                Some((_, l, _)) => l.clone(),
                None => {
                    if self.visible && self.pending.as_deref() != Some(&t.key) {
                        self.start_fetch();
                    }
                    Lyrics::Loading
                }
            },
        };
        self.publish(|i| i.lyrics = Some(lyrics));
    }

    fn start_fetch(&mut self) {
        let Some(t) = &self.track else { return };
        let (queries, artists) = logic::plan(&t.artist, &t.title, &t.album, self.dur_ms);
        let dur_ms = self.dur_ms;
        let key = t.key.clone();
        self.pending = Some(key.clone());
        let tx = self.events.clone();
        let spawned = std::thread::Builder::new()
            .name("ovelo-lyrics-fetch".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                let _ = tx.send(Cmd::Fetched(key, dur_ms, fetch(&queries, dur_ms, &artists)));
            });
        if spawned.is_err() {
            self.pending = None;
        }
    }

    fn fetched(&mut self, key: String, asked_ms: u64, found: Option<Found>) {
        if self.pending.as_deref() == Some(&key) {
            self.pending = None;
        }
        let lyrics = match found {
            Some(Found::Synced(lines)) => Lyrics::Synced(Arc::new(lines)),
            Some(Found::Instrumental) => Lyrics::Instrumental,
            Some(Found::None) => Lyrics::None,
            // 網路錯誤：不快取，點一下、下次展開或換歌時再試
            None => {
                if self.track.as_ref().is_some_and(|t| t.key == key) {
                    self.publish(|i| i.lyrics = Some(Lyrics::Failed));
                }
                return;
            }
        };
        if self.cache.len() >= CACHE_MAX {
            self.cache.remove(0);
        }
        let current = self.track.as_ref().is_some_and(|t| t.key == key);
        self.cache.push((key, lyrics.clone(), asked_ms));
        // 查詢期間長度就變了：直接重查，不要先閃一下「沒有歌詞」
        if current && !self.retry_with_new_length() {
            self.publish(|i| i.lyrics = Some(lyrics));
        }
    }

    /// 目前這首之前「找不到」、而且查詢時的長度和現在不同：忘掉那次結果，用新的長度重查。有重查時回傳 true。
    fn retry_with_new_length(&mut self) -> bool {
        let Some(t) = &mut self.track else { return false };
        if !self.visible || t.retries >= MAX_RETRIES {
            return false;
        }
        let stale = |(k, l, asked): &(String, Lyrics, u64)| {
            *k == t.key && matches!(l, Lyrics::None) && logic::length_changed(*asked, self.dur_ms)
        };
        let Some(i) = self.cache.iter().position(stale) else { return false };
        self.cache.remove(i);
        t.retries += 1;
        self.publish_lyrics();
        true
    }

    fn refresh_playback(&mut self) {
        let Some(s) = &self.session else { return };
        let Ok(info) = s.GetPlaybackInfo() else { return };
        self.playing = info.PlaybackStatus().is_ok_and(|st| st == Status::Playing);
        self.rate = match info.PlaybackRate().ok().and_then(|r| r.Value().ok()) {
            Some(r) if r.is_finite() && r > 0.0 => r,
            _ => 1.0,
        };
        self.publish_timeline();
    }

    fn publish_timeline(&mut self) {
        let Some(tl) = self.session.as_ref().and_then(|s| s.GetTimelineProperties().ok()) else { return };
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
            self.playing,
            self.rate,
        );
        self.dur_ms = dur_ms;
        let t = Timeline { pos_ms, playing: self.playing, rate: self.rate, at: Instant::now() };
        self.publish(|i| i.timeline = Some(t));
        self.retry_with_new_length();
    }
}

/// 依序試每個查詢（最多 [`logic::MAX_QUERIES`] 個），找到就停。
/// 全部都確定沒有時回傳 `Some(Found::None)`（會快取）；有網路錯誤又沒找到時回傳 None（不快取，之後再試）。
fn fetch(queries: &[logic::Query], dur_ms: u64, artists: &[String]) -> Option<Found> {
    let mut failed = false;
    for q in queries.iter().take(logic::MAX_QUERIES) {
        let found = match (q, http::get(match q {
            logic::Query::Get(p) | logic::Query::Search(p) => p,
        })) {
            (logic::Query::Search(_), Reply::Ok(body)) => logic::pick_search(&body, dur_ms, artists),
            (logic::Query::Get(_), Reply::Ok(body)) => logic::parse_response(&body),
            (_, Reply::NotFound) => Found::None,
            (_, Reply::Failed) => {
                failed = true;
                Found::None
            }
            // 每次連線逾時要十幾秒，三個查詢都等完要半分鐘以上
            (_, Reply::Unreachable) => return None,
        };
        if found != Found::None {
            return Some(found);
        }
    }
    if failed { None } else { Some(Found::None) }
}

// ── 封面（影片背景找不到視窗時的退路）──────────────────

/// 封面解碼後的大小（像素）：和音樂卡片並排時的卡片（320 × 128 DIP）的兩倍。卡片比例不同時由 `Canvas::image_cover` 裁切。
pub const ART_W: u32 = 640;
pub const ART_H: u32 = 256;

impl Worker {
    fn set_video(&mut self, on: bool) {
        self.video = on;
        let art = if on { self.decode_thumb() } else { self.wic = None; None };
        self.art_sig = art.as_ref().map(Art::signature);
        self.publish(|i| i.art = Some(art));
    }

    /// 重讀目前這首歌的封面，和上次不同才交給主執行緒。
    fn refresh_art(&mut self) {
        let art = self.decode_thumb();
        // 有封面但讀取失敗：保留原本的
        if self.thumb.is_some() && art.is_none() {
            return;
        }
        let sig = art.as_ref().map(Art::signature);
        if sig != self.art_sig {
            self.art_sig = sig;
            self.publish(|i| i.art = Some(art));
        }
    }

    /// 讀取縮圖 → WIC 解碼 → 裁成卡片比例（置中）→ 縮到 ART_W × ART_H → premultiplied BGRA。
    fn decode_thumb(&mut self) -> Option<Art> {
        let stream = self.thumb.as_ref()?.OpenReadAsync().and_then(|op| op.join()).ok()?;
        if self.wic.is_none() {
            self.wic = unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }.ok();
        }
        let wic = self.wic.as_ref()?;
        unsafe {
            let istream: IStream = CreateStreamOverRandomAccessStream(&stream).ok()?;
            let decoder = wic.CreateDecoderFromStream(&istream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
            let frame = decoder.GetFrame(0).ok()?;
            let (mut w, mut h) = (0, 0);
            frame.GetSize(&mut w, &mut h).ok()?;
            let (x, y, cw, ch) = logic::center_crop(w, h, ART_W, ART_H)?;
            let clipper = wic.CreateBitmapClipper().ok()?;
            let crop = WICRect { X: x as i32, Y: y as i32, Width: cw as i32, Height: ch as i32 };
            clipper.Initialize(&frame, &crop).ok()?;
            let scaler = wic.CreateBitmapScaler().ok()?;
            scaler.Initialize(&clipper, ART_W, ART_H, WICBitmapInterpolationModeFant).ok()?;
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
            let mut pixels = vec![0u8; (ART_W * ART_H * 4) as usize];
            converter.CopyPixels(std::ptr::null(), ART_W * 4, &mut pixels).ok()?;
            Some(Art { width: ART_W, height: ART_H, pixels })
        }
    }
}
