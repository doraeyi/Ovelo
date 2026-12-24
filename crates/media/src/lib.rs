//! 音樂控制模組：顯示 Windows 媒體控制（SMTC）目前的媒體——Spotify、YouTube Music、瀏覽器等任何
//! 出現在系統音量面板媒體控制裡的 App——的封面、曲名、歌手與進度，並提供上一首、播放／暫停、下一首。
//!
//! 效能重點：
//! - WinRT 呼叫與事件全部在背景執行緒（見 [`worker`]），主執行緒只從 Inbox 取結果，不會阻塞。
//! - 面板收起時：不訂閱進度事件、播放狀態改變不喚醒；只有換歌會喚醒一次（為了即時活動）。
//! - 進度條只在展開且正在播放時用計時器更新，對齊「下一個整秒」；位置用最後一次取樣加經過時間在本機推算。
//! - 封面在背景執行緒用 WIC 解碼並縮到顯示大小，主執行緒用 [`Canvas::image`] 畫，裝置重建後自動重新上傳。
//! - 系統音量（`show_volume`）：底部一列音量條，點哪裡就設成多少、滾輪一格 2%、點喇叭切換靜音。
//!   音量改變由系統回呼通知（見 [`worker`]），收起時不喚醒。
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

use worker::{Cmd, Shared, Volume};

const PROGRESS: u8 = 0;

const W: f32 = 380.0;
/// 媒體區（封面、曲名、進度）的高度。
const TOP_H: f32 = 96.0;
/// 加上音量列的總高度。
const H_WITH_VOLUME: f32 = 128.0;
const PAD: f32 = 14.0;
const ART: f32 = 68.0;
const TEXT_X: f32 = PAD + ART + 12.0;
const BTN: f32 = 32.0;
const BTN_Y: f32 = 10.0;
const BAR_Y: f32 = 64.0;
const VOL_Y: f32 = 94.0;
const VOL_H: f32 = 24.0;
const VOL_BAR_X: f32 = PAD + 32.0;
const VOL_BAR_W: f32 = W - PAD - 44.0 - VOL_BAR_X;

const ICON_MUSIC: &str = "\u{E8D6}";
const ICON_PREV: &str = "\u{E892}";
const ICON_NEXT: &str = "\u{E893}";
const ICON_PLAY: &str = "\u{E768}";
const ICON_PAUSE: &str = "\u{E769}";
const EMPTY_TEXT: &str = "沒有播放中的媒體";
const NO_OUTPUT_TEXT: &str = "沒有音訊輸出裝置";

/// 三個按鈕的範圍（模組座標），由左到右：上一首、播放／暫停、下一首。
fn button_rect(i: usize) -> Rect {
    Rect::new(W - PAD - 3.0 * BTN + i as f32 * BTN, BTN_Y, BTN, BTN)
}

/// 喇叭圖示（點了切換靜音）。點擊範圍比圖示大一點。
const VOL_ICON: Rect = Rect::new(PAD, VOL_Y, 24.0, VOL_H);
const VOL_ICON_HIT: Rect = Rect::new(PAD - 6.0, VOL_Y - 4.0, 30.0, VOL_H + 8.0);
/// 音量條的點擊範圍：左右各多 8 DIP，點到兩端外面一點也能設成 0% 或 100%。
const VOL_BAR_HIT: Rect = Rect::new(VOL_BAR_X - 8.0, VOL_Y - 4.0, VOL_BAR_W + 16.0, VOL_H + 8.0);

pub struct Media {
    announce: bool,
    show_volume: bool,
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

    volume: Volume,
    volume_text: String,
    /// 滾輪還不到 1% 的部分（觸控板一次只送一小格）。
    wheel_acc: f32,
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
            show_volume: true,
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
            volume: Volume::default(),
            volume_text: String::with_capacity(8),
            wheel_acc: 0.0,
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
            self.tx = worker::spawn(self.shared.clone(), cx.waker(), self.visible, self.show_volume).ok();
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
            if t.present != self.present || changed {
                // 收合膠囊顯示歌名（使用者開了 [capsule] now_playing 才會出現）
                if t.present && !t.title.is_empty() {
                    logic::announce_text(&t.title, &t.artist, &mut self.activity);
                    cx.set_caption(&self.activity);
                } else {
                    cx.set_caption("");
                }
            }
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
        if let Some(v) = inbox.volume {
            self.set_volume_state(v);
        }
    }

    fn set_volume_state(&mut self, v: Volume) {
        self.volume = v;
        logic::format_percent(v.level, &mut self.volume_text);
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

    fn tip(&self, x: f32, y: f32) -> Option<&str> {
        if self.show_volume && self.volume.available {
            if VOL_ICON_HIT.contains(x, y) {
                return Some(if self.volume.muted { "取消靜音" } else { "靜音" });
            }
            if VOL_BAR_HIT.contains(x, y) {
                return Some("點一下或用滾輪調整音量");
            }
        }
        if !self.present {
            return None;
        }
        let tips = [(self.can_prev, "上一首"), (self.can_toggle, "播放／暫停"), (self.can_next, "下一首")];
        tips.into_iter().enumerate().find(|&(i, (enabled, _))| enabled && button_rect(i).contains(x, y)).map(|(_, (_, t))| t)
    }

    fn click(&mut self, x: f32, y: f32, cx: &mut dyn Context) {
        if self.show_volume && self.volume.available {
            if VOL_ICON_HIT.contains(x, y) {
                self.send(Cmd::ToggleMute);
                // 先在畫面上反應，系統的通知稍後會帶回同樣的值
                self.set_volume_state(Volume { muted: !self.volume.muted, ..self.volume });
                cx.request_redraw();
                return;
            }
            if VOL_BAR_HIT.contains(x, y) {
                let level = logic::volume_at(x, VOL_BAR_X, VOL_BAR_W);
                self.send(Cmd::SetVolume(level));
                self.set_volume_state(Volume { available: true, level, muted: false });
                cx.request_redraw();
                return;
            }
        }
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

impl Media {
    /// 在音量那一列上滾滾輪：調整音量。
    fn wheel(&mut self, y: f32, notches: f32, cx: &mut dyn Context) {
        if !self.show_volume || !self.volume.available || y < VOL_ICON_HIT.y {
            return;
        }
        // 靜音時往下滾：已經沒有聲音了，不要因為調整音量而解除靜音
        if self.volume.muted && notches < 0.0 {
            return;
        }
        if let Some(level) = logic::wheel_volume(&mut self.wheel_acc, notches, self.volume.level) {
            self.send(Cmd::SetVolume(level));
            self.set_volume_state(Volume { available: true, level, muted: false });
            cx.request_redraw();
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
        Size { w: W, h: if self.show_volume { H_WITH_VOLUME } else { TOP_H } }
    }

    fn configure(&mut self, table: &Table) -> Result<(), String> {
        // 先全部驗證，有錯就不套用
        let announce = table.bool("announce")?.unwrap_or(true);
        let show_volume = table.bool("show_volume")?.unwrap_or(true);
        self.announce = announce;
        if show_volume != self.show_volume {
            self.show_volume = show_volume;
            // 關掉時背景執行緒會釋放所有音訊元件
            self.send(Cmd::Audio(show_volume));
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
            Event::Click { x, y } => self.click(x, y, cx),
            Event::Wheel { y, notches, .. } => self.wheel(y, notches, cx),
            _ => {}
        }
    }

    fn tooltip(&self, x: f32, y: f32) -> Option<&str> {
        self.tip(x, y)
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

        if self.show_volume {
            self.draw_volume(c);
        }

        if !self.present {
            let r = Rect::new(TEXT_X, 0.0, W - TEXT_X - PAD, TOP_H);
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

impl Media {
    fn draw_volume(&self, c: &mut Canvas) {
        let v = self.volume;
        let icon_color = if v.available { Color::Text } else { Color::TextDim };
        c.text(logic::volume_icon(v.level, v.muted || !v.available), VOL_ICON, TextStyle::Icon, icon_color, Align::Center);
        if !v.available {
            let r = Rect::new(VOL_BAR_X, VOL_Y, W - PAD - VOL_BAR_X, VOL_H);
            c.text(NO_OUTPUT_TEXT, r, TextStyle::Small, Color::TextDim, Align::Leading);
            return;
        }
        let bar_y = VOL_Y + VOL_H / 2.0 - 2.0;
        c.fill(Rect::new(VOL_BAR_X, bar_y, VOL_BAR_W, 4.0), Color::Background, 2.0);
        let done = VOL_BAR_W * v.level.clamp(0.0, 1.0);
        if done > 0.5 {
            // 靜音時進度改用暗色，一眼看得出聲音是關的
            let color = if v.muted { Color::TextDim } else { Color::Accent };
            c.fill(Rect::new(VOL_BAR_X, bar_y, done, 4.0), color, 2.0);
        }
        // 把手：小圓點標出目前位置
        let knob = 10.0;
        c.fill(Rect::new(VOL_BAR_X + done - knob / 2.0, bar_y + 2.0 - knob / 2.0, knob, knob), Color::Text, knob / 2.0);
        let r = Rect::new(W - PAD - 40.0, VOL_Y, 40.0, VOL_H);
        c.text(&self.volume_text, r, TextStyle::Small, Color::TextDim, Align::Trailing);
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
    fn show_volume_changes_size_and_validates() {
        let mut m = Media::new();
        assert!(m.show_volume);
        assert_eq!(m.size().h, H_WITH_VOLUME);
        m.configure(&ovelo_api::config::parse("show_volume = false").unwrap()).unwrap();
        assert_eq!(m.size().h, TOP_H);
        let bad = ovelo_api::config::parse("announce = false\nshow_volume = 1").unwrap();
        assert!(m.configure(&bad).is_err());
        assert!(m.announce && !m.show_volume, "有錯時兩項都不套用");
    }

    #[test]
    fn volume_row_fits_and_does_not_overlap_media_area() {
        // 全是常數，編譯時就檢查
        const {
            assert!(VOL_BAR_HIT.y >= BAR_Y + 24.0, "音量列不能蓋到進度時間文字");
            assert!(VOL_BAR_HIT.y + VOL_BAR_HIT.h <= H_WITH_VOLUME);
            assert!(VOL_ICON_HIT.x >= 0.0 && VOL_ICON_HIT.x + VOL_ICON_HIT.w <= VOL_BAR_HIT.x);
            assert!(VOL_BAR_X + VOL_BAR_W <= W - PAD - 40.0);
        }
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
