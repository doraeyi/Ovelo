//! 音樂控制模組：顯示 Windows 媒體控制（SMTC）目前的媒體——Spotify、YouTube Music、瀏覽器等任何
//! 出現在系統音量面板媒體控制裡的 App——的封面、曲名、歌手與進度，並提供上一首、播放／暫停、下一首。
//!
//! 效能重點：
//! - WinRT 呼叫與事件全部在背景執行緒（見 [`worker`]），主執行緒只從 Inbox 取結果，不會阻塞。
//! - 面板收起時：不訂閱進度事件、播放狀態改變不喚醒；只有換歌會喚醒一次（為了即時活動）。
//! - 進度條只在展開且正在播放時用計時器更新，對齊「下一個整秒」；位置用最後一次取樣加經過時間在本機推算。
//! - 封面在背景執行緒用 WIC 解碼並縮到顯示大小，主執行緒用 [`Canvas::image`] 畫，裝置重建後自動重新上傳。
//! - `draw` 不配置記憶體：所有字串在事件處理時寫好。
//!
//! 已知限制：核心目前在面板第一次展開前不會送任何事件給模組，所以背景執行緒在第一次展開時才啟動，
//! 之前的換歌不會有即時活動。

mod logic;
mod worker;

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ovelo_api::{Align, Canvas, Color, Context, Event, Image, Module, Rect, Size, Table, TextStyle};

use worker::{Cmd, Shared};

const PROGRESS: u8 = 0;

const W: f32 = 380.0;
const H: f32 = 96.0;
const PAD: f32 = 14.0;
const ART: f32 = 68.0;
const TEXT_X: f32 = PAD + ART + 12.0;
const BTN: f32 = 32.0;
const BTN_Y: f32 = 10.0;
const BAR_Y: f32 = 64.0;

const ICON_MUSIC: &str = "\u{E8D6}";
const ICON_PREV: &str = "\u{E892}";
const ICON_NEXT: &str = "\u{E893}";
const ICON_PLAY: &str = "\u{E768}";
const ICON_PAUSE: &str = "\u{E769}";
const EMPTY_TEXT: &str = "沒有播放中的媒體";

/// 三個按鈕的範圍（模組座標），由左到右：上一首、播放／暫停、下一首。
fn button_rect(i: usize) -> Rect {
    Rect::new(W - PAD - 3.0 * BTN + i as f32 * BTN, BTN_Y, BTN, BTN)
}

pub struct Media {
    announce: bool,
    shared: Shared,
    /// 背景執行緒的指令通道。第一次收到事件（拿得到 waker）時才啟動。
    tx: Option<Sender<Cmd>>,
    visible: bool,
    /// 背景執行緒的第一筆曲目資訊是「啟動時正在放的歌」，不算換歌，不顯示即時活動。
    seen_first_track: bool,

    present: bool,
    title: String,
    artist: String,
    art: Option<Image>,
    playing: bool,
    rate: f64,
    can_prev: bool,
    can_toggle: bool,
    can_next: bool,

    /// 進度推算的基準：`base_at` 那一刻位置是 `base_ms`。
    base_ms: u64,
    base_at: Instant,
    dur_ms: u64,
    pos_ms: u64,
    elapsed_text: String,
    total_text: String,
    activity: String,
}

impl Default for Media {
    fn default() -> Self {
        Self::new()
    }
}

impl Media {
    pub fn new() -> Self {
        Media {
            announce: true,
            shared: Arc::new(Mutex::new(worker::Inbox::default())),
            tx: None,
            visible: false,
            seen_first_track: false,
            present: false,
            title: String::new(),
            artist: String::new(),
            art: None,
            playing: false,
            rate: 1.0,
            can_prev: false,
            can_toggle: false,
            can_next: false,
            base_ms: 0,
            base_at: Instant::now(),
            dur_ms: 0,
            pos_ms: 0,
            elapsed_text: String::with_capacity(16),
            total_text: String::with_capacity(16),
            activity: String::with_capacity(128),
        }
    }

    fn send(&self, cmd: Cmd) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(cmd);
        }
    }

    fn ensure_started(&mut self, cx: &dyn Context) {
        if self.tx.is_none() {
            // 建不出執行緒（資源耗盡）時維持空狀態，下次事件再試
            self.tx = worker::spawn(self.shared.clone(), cx.waker(), self.visible).ok();
        }
    }

    /// 取走背景執行緒的最新結果並套用。
    fn apply_inbox(&mut self, cx: &mut dyn Context) {
        let inbox = worker::take(&self.shared);
        if let Some(t) = inbox.track {
            let changed = t.present && (t.title != self.title || t.artist != self.artist);
            if changed && self.seen_first_track && self.announce && !t.title.is_empty() {
                logic::announce_text(&t.title, &t.artist, &mut self.activity);
                cx.show_activity(&self.activity, Color::Accent, 3000);
            }
            self.seen_first_track = true;
            self.present = t.present;
            self.title = t.title;
            self.artist = t.artist;
            if !t.present {
                self.art = None;
            }
        }
        if let Some(art) = inbox.art {
            self.art = art.and_then(|a| Image::from_bgra(a.width, a.height, a.pixels));
        }
        if let Some(pb) = inbox.playback {
            // 狀態切換前先把目前推算的位置定下來，避免暫停時跳回舊位置
            let now = Instant::now();
            self.base_ms = self.estimate(now);
            self.base_at = now;
            self.playing = pb.playing;
            self.rate = pb.rate;
            self.can_prev = pb.can_prev;
            self.can_toggle = pb.can_toggle;
            self.can_next = pb.can_next;
        }
        if let Some(tl) = inbox.timeline {
            self.base_ms = tl.pos_ms;
            self.base_at = tl.at;
            self.dur_ms = tl.dur_ms;
        }
    }

    fn estimate(&self, now: Instant) -> u64 {
        let elapsed = now.saturating_duration_since(self.base_at).as_millis() as u64;
        logic::estimate_ms(self.base_ms, elapsed, self.playing, self.rate, self.dur_ms)
    }

    /// 更新進度與時間文字；展開且正在播放時排定下一個整秒再更新。
    fn tick(&mut self, cx: &mut dyn Context) {
        self.pos_ms = self.estimate(Instant::now());
        logic::format_time(self.pos_ms, &mut self.elapsed_text);
        logic::format_time(self.dur_ms, &mut self.total_text);
        cx.request_redraw();
        if self.visible && self.present && self.playing {
            cx.set_timer(PROGRESS, logic::ms_until_next_second(self.pos_ms, self.rate));
        } else {
            cx.kill_timer(PROGRESS);
        }
    }

    fn click(&mut self, x: f32, y: f32) {
        if !self.present {
            return;
        }
        let actions = [(self.can_prev, Cmd::Prev), (self.can_toggle, Cmd::TogglePlay), (self.can_next, Cmd::Next)];
        for (i, (enabled, cmd)) in actions.into_iter().enumerate() {
            if enabled && button_rect(i).contains(x, y) {
                self.send(cmd);
                return;
            }
        }
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        // 模組被停用時，讓背景執行緒取消所有訂閱後結束
        self.send(Cmd::Quit);
    }
}

impl Module for Media {
    fn id(&self) -> &'static str {
        "media"
    }

    fn size(&self) -> Size {
        Size { w: W, h: H }
    }

    fn configure(&mut self, table: &Table) -> Result<(), String> {
        // 先全部驗證，有錯就不套用
        let announce = table.bool("announce")?.unwrap_or(true);
        self.announce = announce;
        Ok(())
    }

    fn event(&mut self, event: Event, cx: &mut dyn Context) {
        match event {
            Event::Shown => {
                self.visible = true;
                if self.tx.is_some() {
                    self.send(Cmd::Visible(true));
                } else {
                    self.ensure_started(cx);
                }
                self.apply_inbox(cx);
                self.tick(cx);
            }
            Event::Hidden => {
                self.visible = false;
                self.ensure_started(cx);
                self.send(Cmd::Visible(false));
            }
            Event::Wake => {
                self.apply_inbox(cx);
                // 收起時只更新狀態（draw 不會被呼叫），不排計時器
                self.tick(cx);
            }
            Event::Timer(PROGRESS) => self.tick(cx),
            Event::Click { x, y } => self.click(x, y),
            Event::Timer(_) => {}
        }
    }

    fn draw(&mut self, c: &mut Canvas) {
        let Size { w, h } = c.size();
        c.fill(Rect::new(0.0, 0.0, w, h), Color::Surface, 14.0);

        let art = Rect::new(PAD, PAD, ART, ART);
        match self.art.as_mut() {
            Some(img) => c.image(img, art, 10.0),
            None => {
                c.fill(art, Color::Background, 10.0);
                c.text(ICON_MUSIC, art, TextStyle::Icon, Color::TextDim, Align::Center);
            }
        }

        if !self.present {
            let r = Rect::new(TEXT_X, 0.0, W - TEXT_X - PAD, H);
            c.text(EMPTY_TEXT, r, TextStyle::Body, Color::TextDim, Align::Leading);
            return;
        }

        let text_w = W - TEXT_X - PAD - 3.0 * BTN - 8.0;
        c.text(&self.title, Rect::new(TEXT_X, 12.0, text_w, 22.0), TextStyle::Title, Color::Text, Align::Leading);
        c.text(&self.artist, Rect::new(TEXT_X, 34.0, text_w, 18.0), TextStyle::Small, Color::TextDim, Align::Leading);

        let buttons = [
            (ICON_PREV, self.can_prev),
            (if self.playing { ICON_PAUSE } else { ICON_PLAY }, self.can_toggle),
            (ICON_NEXT, self.can_next),
        ];
        for (i, (icon, enabled)) in buttons.into_iter().enumerate() {
            let color = if enabled { Color::Text } else { Color::TextDim };
            c.text(icon, button_rect(i), TextStyle::Icon, color, Align::Center);
        }

        let bar_w = W - TEXT_X - PAD;
        c.fill(Rect::new(TEXT_X, BAR_Y, bar_w, 4.0), Color::Background, 2.0);
        let done = bar_w * logic::fraction(self.pos_ms, self.dur_ms);
        if done > 0.5 {
            c.fill(Rect::new(TEXT_X, BAR_Y, done, 4.0), Color::Accent, 2.0);
        }
        let times = Rect::new(TEXT_X, BAR_Y + 8.0, bar_w, 16.0);
        c.text(&self.elapsed_text, times, TextStyle::Small, Color::TextDim, Align::Leading);
        if self.dur_ms > 0 {
            c.text(&self.total_text, times, TextStyle::Small, Color::TextDim, Align::Trailing);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configure_accepts_valid_and_rejects_bad_types() {
        let mut m = Media::new();
        assert!(m.announce, "預設要開啟");
        let good = ovelo_api::config::parse("announce = false").unwrap();
        m.configure(&good).unwrap();
        assert!(!m.announce);
        let bad = ovelo_api::config::parse("announce = \"yes\"").unwrap();
        let err = m.configure(&bad).unwrap_err();
        assert!(err.contains("announce"), "{err}");
        assert!(!m.announce, "設定有錯時保留原本的值");
        m.configure(&Table::default()).unwrap();
        assert!(m.announce, "沒寫就用預設值");
    }

    #[test]
    fn buttons_fit_inside_module() {
        for i in 0..3 {
            let r = button_rect(i);
            assert!(r.x >= TEXT_X && r.x + r.w <= W - PAD + 0.01 && r.y + r.h <= BAR_Y);
        }
        assert!(button_rect(0).contains(button_rect(0).x + 1.0, BTN_Y + 1.0));
        assert!(!button_rect(1).contains(button_rect(0).x + 1.0, BTN_Y + 1.0));
    }
}
