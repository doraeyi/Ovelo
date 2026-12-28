//! 歌詞模組：面板看得到時，顯示目前播放歌曲的同步歌詞（目前行與下一行）。
//!
//! - 曲目與播放進度來自系統媒體控制（SMTC）的事件，不輪詢；歌詞來自 LRCLIB（lrclib.net），
//!   **只有把這個模組加進面板、而且面板展開過才會連網**，預設設定檔沒有啟用。
//! - 換行計時器只在看得到時跑，下一次觸發時間依下一行的時間戳排程，不是固定間隔；收合時核心會停掉。
//! - 目前行改變（或歌詞狀態改變）才要求重畫；`draw` 只引用已經存好的字串，不配置記憶體。
//! - 影片背景（`video`，預設關閉）：面板看得到而且正在播放時，擷取播放器視窗的畫面放在歌詞後面（見 `capture`）；
//!   收合、暫停、全螢幕（核心會送 `Hidden`）時立刻停掉並釋放。找不到視窗或視窗最小化時改用封面縮圖。

mod capture;
mod http;
pub mod logic;
mod worker;

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ovelo_api::{Align, Canvas, Color, Context, Event, Image, Module, Rect, Size, Table, TextStyle};

use logic::Line;
use worker::{Cmd, Lyrics, Shared};

const TICK: u8 = 0;
/// 播放器視窗改變大小後，等它穩定再重新擷取。
const RESIZE: u8 = 1;
const RESIZE_MS: u32 = 300;

/// 畫面上要顯示什麼。和上一次一樣就不重畫（dirty flag）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    Message(&'static str),
    /// 第幾行（None：還沒到第一行）。
    Line(Option<usize>),
}

/// 影片、封面背景上的遮罩透明度：歌詞要看得清楚，影片也要看得出來。
/// 0.6 時，畫面全白（深色主題）或全黑（淺色主題）主要文字的對比也有 4.5。
const DIM: f32 = 0.6;

/// 歌詞一行放得下幾個字級寬：（卡片 320 − 左右各 16）÷ 標題字級 16。
const LINE_EM: f32 = 18.0;
/// 折成兩行時每行的高度。
const WRAP_H: f32 = 26.0;

pub struct LyricsModule {
    show_next: bool,
    video: bool,
    capture: Option<capture::Capture>,
    /// 播放器的 AppUserModelId 與曲名（找視窗用）。
    source: (String, String),
    art: Option<Image>,
    /// 背景用的是影片、封面還是沒有（改變時要重畫遮罩）。
    bg: Bg,
    visible: bool,
    shared: Shared,
    tx: Option<Sender<Cmd>>,
    lyrics: Lyrics,
    lines: Arc<Vec<Line>>,
    base_ms: u64,
    at: Instant,
    playing: bool,
    rate: f64,
    view: View,
    /// 目前這行太長時，從第幾個位元組折成兩行（換行時算好，`draw` 不必再算）。
    wrap: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bg {
    None,
    Art,
    Video,
}

impl Default for LyricsModule {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for LyricsModule {
    fn drop(&mut self) {
        self.send(Cmd::Quit);
    }
}

impl LyricsModule {
    pub fn new() -> Self {
        LyricsModule {
            show_next: true,
            video: false,
            capture: None,
            source: (String::new(), String::new()),
            art: None,
            bg: Bg::None,
            visible: false,
            shared: Arc::new(Mutex::new(worker::Inbox::default())),
            tx: None,
            lyrics: Lyrics::Loading,
            lines: Arc::new(Vec::new()),
            base_ms: 0,
            at: Instant::now(),
            playing: false,
            rate: 1.0,
            view: View::Message(""),
            wrap: None,
        }
    }

    fn send(&self, cmd: Cmd) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(cmd);
        }
    }

    /// 決定背景要不要擷取影片：設定開啟、面板看得到、正在播放、找得到沒最小化的視窗。
    /// `refind`：換歌、換播放器或剛展開時重新找視窗；其他時候只在條件變了才動。
    fn update_video(&mut self, cx: &mut dyn Context, refind: bool) {
        let want = self.video && self.visible && self.playing && !self.source.0.is_empty();
        if !want {
            self.capture = None;
        } else if refind || self.capture.is_none() {
            let hwnd = capture::find_window(&self.source.0, &self.source.1);
            let same = matches!((&self.capture, hwnd), (Some(c), Some(h)) if c.hwnd == h);
            if !same {
                // 先停掉舊的，再開新的（同一個底層 visual）
                self.capture = None;
                self.capture = match (hwnd, cx.backdrop()) {
                    (Some(h), Some(b)) => capture::Capture::start(&b, h, cx.waker()).ok(),
                    _ => None,
                };
            }
        }
        let bg = match (&self.capture, &self.art) {
            (Some(_), _) => Bg::Video,
            (None, Some(_)) if self.video => Bg::Art,
            _ => Bg::None,
        };
        if bg != self.bg {
            self.bg = bg;
            cx.request_redraw();
        }
    }

    /// 取走背景執行緒的結果；回傳曲目或播放器有沒有換（要重新找視窗）。
    fn apply_inbox(&mut self) -> bool {
        let inbox = worker::take(&self.shared);
        let mut changed = false;
        if let Some(src) = inbox.source {
            changed = src != self.source;
            self.source = src;
        }
        if let Some(art) = inbox.art {
            self.art = art.and_then(|a| Image::from_bgra(a.width, a.height, a.pixels));
            self.bg = Bg::None; // 讓 update_video 一定重畫
        }
        if let Some(l) = inbox.lyrics {
            self.lines = match &l {
                Lyrics::Synced(lines) => lines.clone(),
                _ => Arc::new(Vec::new()),
            };
            self.lyrics = l;
            // 換了一首、行號卻剛好一樣時也要重畫，不能留著上一首的歌詞
            self.view = View::Message("");
        }
        if let Some(t) = inbox.timeline {
            self.base_ms = t.pos_ms;
            self.at = t.at;
            self.playing = t.playing;
            self.rate = t.rate;
        }
        changed
    }

    fn position(&self) -> u64 {
        logic::estimate_ms(self.base_ms, self.at.elapsed().as_millis() as u64, self.playing, self.rate)
    }

    /// 算出目前該顯示什麼；有變才重畫。看得到而且播放中時，排定在下一行的時間點醒來。
    fn tick(&mut self, cx: &mut dyn Context) {
        let pos = self.position();
        let view = match &self.lyrics {
            Lyrics::NoMedia => View::Message("沒有播放中的音樂"),
            Lyrics::Loading => View::Message("正在找歌詞…"),
            Lyrics::Instrumental => View::Message("純音樂"),
            Lyrics::None => View::Message("沒有歌詞"),
            Lyrics::Failed => View::Message("連不上歌詞網站，點一下重試"),
            Lyrics::Synced(_) => View::Line(logic::current_index(&self.lines, pos)),
        };
        if view != self.view {
            self.view = view;
            cx.request_redraw();
        }
        let wrap = match self.view {
            View::Line(Some(i)) => self.lines.get(i).and_then(|l| logic::wrap_at(&l.text, LINE_EM)),
            _ => None,
        };
        if wrap != self.wrap {
            self.wrap = wrap;
            cx.request_redraw();
        }
        cx.kill_timer(TICK);
        if self.visible
            && self.playing
            && matches!(self.view, View::Line(_))
            && let Some(ms) = logic::ms_until_next(&self.lines, pos, self.rate)
        {
            cx.set_timer(TICK, ms);
        }
    }
}

impl Module for LyricsModule {
    fn id(&self) -> &'static str {
        "lyrics"
    }

    fn size(&self) -> Size {
        Size { w: 320.0, h: if self.show_next { 84.0 } else { 60.0 } }
    }

    /// 影片與封面背景鋪滿整張卡片，不只文字那一段。
    fn fill_card(&self) -> bool {
        self.video
    }

    fn configure(&mut self, table: &Table) -> Result<(), String> {
        let show_next = table.bool("show_next")?.unwrap_or(true);
        let video = table.bool("video")?.unwrap_or(false);
        self.show_next = show_next;
        if video != self.video {
            self.video = video;
            self.send(Cmd::Video(video));
            if !video {
                self.capture = None;
                self.art = None;
            }
        }
        Ok(())
    }

    fn event(&mut self, event: Event, cx: &mut dyn Context) {
        match event {
            Event::Shown => {
                self.visible = true;
                if self.tx.is_some() {
                    self.send(Cmd::Visible(true));
                } else {
                    // 第一次看得到才啟動背景執行緒（才開始連網）
                    self.tx = worker::spawn(self.shared.clone(), cx.waker(), self.video).ok();
                }
                self.apply_inbox();
                self.tick(cx);
                // 核心可能重建過繪圖裝置（底層 visual 換了新的），展開時一律重來
                self.capture = None;
                self.update_video(cx, true);
            }
            Event::Hidden => {
                // 儀表板開著時不會收到 Hidden；核心已停掉計時器。收合、全螢幕時立刻停止擷取、釋放資源
                self.visible = false;
                self.capture = None;
                self.send(Cmd::Visible(false));
            }
            Event::Wake => {
                let changed = self.apply_inbox();
                self.tick(cx);
                self.update_video(cx, changed);
                if self.capture.as_ref().is_some_and(|c| c.take_resized()) {
                    // 拖曳邊框時大小一直變：每次都重新計時，停下來才重來
                    cx.set_timer(RESIZE, RESIZE_MS);
                }
            }
            Event::Timer(RESIZE) => {
                cx.kill_timer(RESIZE);
                if self.capture.as_ref().is_some_and(|c| c.outdated()) {
                    self.capture = None;
                    self.update_video(cx, true);
                }
            }
            Event::Timer(TICK) => self.tick(cx),
            Event::Click { .. } if matches!(self.lyrics, Lyrics::Failed) => {
                // 馬上變成「正在找歌詞…」：看得出有反應，連點也不會重複送
                self.lyrics = Lyrics::Loading;
                self.tick(cx);
                self.send(Cmd::Retry);
            }
            _ => {}
        }
    }

    fn draw(&mut self, c: &mut Canvas) {
        let Size { w, h } = c.size();
        let full = Rect::new(0.0, 0.0, w, h);
        // 區塊撐滿卡片時（有背景）可能比較高：文字與遮罩放在中間這一段，背景鋪滿
        let band = self.size().h;
        let top = ((h - band) / 2.0).round().max(0.0);
        let band = Rect::new(0.0, top, w, if top > 0.0 { band } else { h });
        // 有背景、又沒有歌詞可顯示時，只留背景：不畫遮罩也不畫「沒有歌詞」這類訊息
        let bare = self.bg != Bg::None && matches!(self.view, View::Message(_));
        if bare {
            if self.bg == Bg::Art {
                c.fill(full, Color::Surface, 14.0);
                if let Some(art) = self.art.as_mut() {
                    c.image_cover(art, full, 14.0);
                }
            }
            return;
        }
        match self.bg {
            // 影片在底層 visual，這裡只畫半透明遮罩讓歌詞看得清楚
            Bg::Video => dim(c, band),
            Bg::Art => {
                c.fill(full, Color::Surface, 14.0);
                if let Some(art) = self.art.as_mut() {
                    c.image_cover(art, full, 14.0);
                }
                dim(c, band);
            }
            Bg::None => c.fill(full, Color::Surface, 14.0),
        }
        // 之後的文字都以中間這一段為準
        c.shift(0.0, band.y);
        let h = band.h;
        let (cur, next) = match self.view {
            View::Message(m) => {
                c.text(m, Rect::new(16.0, 0.0, w - 32.0, h), TextStyle::Body, Color::TextDim, Align::Center);
                return;
            }
            View::Line(None) => ("♪", self.lines.first().map(|l| l.text.as_str())),
            View::Line(Some(i)) => (
                self.lines.get(i).map_or("", |l| if l.text.is_empty() { "♪" } else { l.text.as_str() }),
                self.lines.get(i + 1).map(|l| l.text.as_str()),
            ),
        };
        // 太長的一行折成兩行，先不顯示下一行：看得到整句比較重要
        if let Some((a, b)) = self.wrap.and_then(|i| cur.split_at_checked(i)) {
            let top = h / 2.0 - WRAP_H;
            c.text(a.trim(), Rect::new(16.0, top, w - 32.0, WRAP_H), TextStyle::Title, Color::Text, Align::Center);
            c.text(b.trim(), Rect::new(16.0, top + WRAP_H, w - 32.0, WRAP_H), TextStyle::Title, Color::Text, Align::Center);
        } else if self.show_next {
            c.text(cur, Rect::new(16.0, 14.0, w - 32.0, 28.0), TextStyle::Title, Color::Text, Align::Center);
            if let Some(n) = next {
                // 有背景時次要文字的灰色會融進畫面裡，改用主要文字的顏色；字比較小、比較細，還是分得出主次
                let color = if self.bg == Bg::None { Color::TextDim } else { Color::Text };
                c.text(n, Rect::new(16.0, 46.0, w - 32.0, 22.0), TextStyle::Body, color, Align::Center);
            }
        } else {
            c.text(cur, Rect::new(16.0, 0.0, w - 32.0, h), TextStyle::Title, Color::Text, Align::Center);
        }
    }
}

/// 以面板底色畫半透明遮罩。brush 是核心共用的，用完要把透明度改回來；不配置記憶體。
fn dim(c: &mut Canvas, r: Rect) {
    let brush = c.resources().brush(Color::Background).clone();
    unsafe { brush.SetOpacity(DIM) };
    // 不做圓角：影片鋪滿整張卡片（可能比模組高），遮罩是橫跨卡片的一條帶子
    c.fill(r, Color::Background, 0.0);
    unsafe { brush.SetOpacity(1.0) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configure_rejects_bad_types_and_keeps_old_values() {
        let mut m = LyricsModule::new();
        m.configure(&ovelo_api::config::parse("show_next = false").unwrap()).unwrap();
        assert!(!m.show_next);
        assert!(m.configure(&ovelo_api::config::parse("show_next = 1").unwrap()).is_err());
        assert!(!m.show_next);
        assert_eq!(m.size().h, 60.0);
    }

    struct Cx(bool);
    impl Context for Cx {
        fn request_redraw(&mut self) {
            self.0 = true;
        }
        fn set_timer(&mut self, _: u8, _: u32) -> bool {
            true
        }
        fn kill_timer(&mut self, _: u8) {}
        fn waker(&self) -> ovelo_api::Waker {
            ovelo_api::Waker::new(Default::default(), 0, 0)
        }
        fn show_activity(&mut self, _: &str, _: Color, _: u32) {}
        fn set_badge(&mut self, _: &str) {}
        fn show_rich_activity(&mut self, _: u32, _: ovelo_api::Placement) {}
    }

    #[test]
    fn offline_is_not_shown_as_no_lyrics_and_a_click_retries() {
        let mut m = LyricsModule::new();
        let (tx, rx) = std::sync::mpsc::channel();
        m.tx = Some(tx);
        m.shared.lock().unwrap().lyrics = Some(Lyrics::Failed);
        let mut cx = Cx(false);
        m.event(Event::Wake, &mut cx);
        assert!(cx.0 && m.view != View::Message("沒有歌詞"));
        for _ in 0..3 {
            m.event(Event::Click { x: 5.0, y: 5.0 }, &mut cx);
        }
        assert_eq!(m.view, View::Message("正在找歌詞…"));
        assert_eq!(rx.try_iter().filter(|c| matches!(c, Cmd::Retry)).count(), 1, "連點只送一次");
        // 其他狀態點了沒有作用
        m.lyrics = Lyrics::None;
        m.event(Event::Click { x: 5.0, y: 5.0 }, &mut cx);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn redraws_when_the_song_changes_at_the_same_line() {
        let mut m = LyricsModule::new();
        let mut song = |text: &str| {
            let lines = Arc::new(vec![Line { ms: 0, text: text.to_owned() }]);
            m.shared.lock().unwrap().lyrics = Some(Lyrics::Synced(lines));
            let mut cx = Cx(false);
            m.event(Event::Wake, &mut cx);
            (cx.0, m.wrap.is_some())
        };
        assert_eq!(song("第一首"), (true, false));
        assert_eq!(song("第二首的這一句特別長，一行放不下所以要折成兩行"), (true, true));
        let mut cx = Cx(false);
        m.event(Event::Timer(TICK), &mut cx);
        assert!(!cx.0, "沒變就不重畫");
    }
}
