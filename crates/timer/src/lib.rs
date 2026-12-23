//! 倒數計時器：點 5／15／25 分鐘或自訂時長（大字兩側 −／＋ 一分鐘）開始倒數，計時中也能 ±1 分鐘；
//! 可以暫停、停止；時間到用停留型即時活動提醒，並可播放系統的「鬧鐘」音效。
//!
//! 效能重點：
//! - 收合時不逐秒更新：膠囊右側標記只顯示「⏱15:30」（結束的時刻），開始、暫停、結束時各改一次。
//! - 時間到的提醒由一條背景執行緒等到那一刻（`recv_timeout` 一次等完，不是輪詢）；停止或暫停時丟掉
//!   傳送端，執行緒立刻結束。沒在計時時沒有任何執行緒。
//! - 面板展開時才每秒重畫一次剩餘時間（核心在收合時自動停掉計時器）。

pub mod logic;

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use ovelo_api::{Align, Canvas, Color, Context, Event, Module, Rect, Size, Table, TextStyle};
use windows::Win32::System::SystemInformation::GetLocalTime;

use logic::{CUSTOM_MAX, CUSTOM_MIN, H, Hit, PAD, PRESETS, W};
use windows::Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_ASYNC};
use windows::core::w;

const TICK: u8 = 0;

enum State {
    Idle,
    Running { end: Instant, total_ms: u64 },
    Paused { left_ms: u64, total_ms: u64 },
}

pub struct Timer {
    state: State,
    /// 丟掉就取消背景的鬧鐘。
    alarm: Option<Sender<()>>,
    /// 背景執行緒在時間到時設為 true。
    fired: Arc<AtomicBool>,
    remaining: String,
    status: String,
    badge: String,
    activity: String,
    announce: bool,
    sound: bool,
    /// 自訂時長（分鐘）：閒置時大字顯示的值，按「開始」用它。
    custom: u32,
}

impl Default for Timer {
    fn default() -> Self {
        Self::new()
    }
}

impl Timer {
    pub fn new() -> Self {
        let mut t = Timer {
            state: State::Idle,
            alarm: None,
            fired: Arc::new(AtomicBool::new(false)),
            remaining: String::with_capacity(16),
            status: String::with_capacity(32),
            badge: String::with_capacity(16),
            activity: String::with_capacity(48),
            announce: true,
            sound: true,
            custom: 10,
        };
        t.refresh_text();
        t
    }

    fn left_ms(&self) -> u64 {
        match self.state {
            State::Idle => 0,
            State::Running { end, .. } => end.saturating_duration_since(Instant::now()).as_millis() as u64,
            State::Paused { left_ms, .. } => left_ms,
        }
    }

    fn refresh_text(&mut self) {
        let left = self.left_ms();
        self.status.clear();
        match self.state {
            State::Idle => {
                logic::write_remaining(u64::from(self.custom) * 60_000, &mut self.remaining);
                self.status.push_str("−／＋ 調整時長，按 ▶ 開始");
            }
            State::Running { total_ms, .. } => {
                logic::write_remaining(left, &mut self.remaining);
                let _ = write!(self.status, "{} 分鐘・計時中", total_ms / 60_000);
            }
            State::Paused { total_ms, .. } => {
                logic::write_remaining(left, &mut self.remaining);
                let _ = write!(self.status, "{} 分鐘・已暫停", total_ms / 60_000);
            }
        }
    }

    /// 開始（或繼續）等 `ms` 毫秒：背景執行緒等到時間到就叫醒模組。
    fn arm(&mut self, ms: u64, cx: &mut dyn Context) {
        let (tx, rx) = channel::<()>();
        let fired = self.fired.clone();
        let waker = cx.waker();
        fired.store(false, Ordering::Relaxed);
        let spawned = std::thread::Builder::new().stack_size(32 * 1024).spawn(move || {
            if let Err(RecvTimeoutError::Timeout) = rx.recv_timeout(Duration::from_millis(ms)) {
                fired.store(true, Ordering::Relaxed);
                waker.wake();
            }
        });
        self.alarm = spawned.ok().map(|_| tx);
        // 標記：結束的時刻
        let now = unsafe { GetLocalTime() };
        let end_min = (u32::from(now.wHour) * 60 + u32::from(now.wMinute)) as u64 * 60_000
            + u64::from(now.wSecond) * 1000
            + ms;
        logic::write_badge((end_min.div_ceil(60_000)) as u32, &mut self.badge);
        cx.set_badge(&self.badge);
    }

    fn disarm(&mut self, cx: &mut dyn Context) {
        self.alarm = None;
        cx.set_badge("");
    }

    fn start(&mut self, minutes: u32, cx: &mut dyn Context) {
        let ms = u64::from(minutes) * 60_000;
        self.state = State::Running { end: Instant::now() + Duration::from_millis(ms), total_ms: ms };
        self.arm(ms, cx);
        self.after_change(cx);
    }

    fn toggle(&mut self, cx: &mut dyn Context) {
        match self.state {
            State::Running { total_ms, .. } => {
                let left_ms = self.left_ms();
                self.state = State::Paused { left_ms, total_ms };
                self.disarm(cx);
            }
            State::Paused { left_ms, total_ms } => {
                self.state = State::Running { end: Instant::now() + Duration::from_millis(left_ms), total_ms };
                self.arm(left_ms, cx);
            }
            State::Idle => return,
        }
        self.after_change(cx);
    }

    /// −／＋：閒置時改自訂時長，計時中（或暫停中）改剩餘時間，總長一起調整。
    fn adjust(&mut self, plus: bool, cx: &mut dyn Context) {
        match self.state {
            State::Idle => {
                let next = if plus { self.custom + 1 } else { self.custom.saturating_sub(1) }.clamp(CUSTOM_MIN, CUSTOM_MAX);
                if next == self.custom {
                    return;
                }
                self.custom = next;
            }
            State::Running { total_ms, .. } => {
                let left = self.left_ms();
                let Some(next) = logic::adjust_left(left, plus) else { return };
                let total_ms = (total_ms + next).saturating_sub(left).max(60_000);
                self.state = State::Running { end: Instant::now() + Duration::from_millis(next), total_ms };
                self.arm(next, cx);
            }
            State::Paused { left_ms, total_ms } => {
                let Some(next) = logic::adjust_left(left_ms, plus) else { return };
                self.state = State::Paused { left_ms: next, total_ms: (total_ms + next).saturating_sub(left_ms).max(60_000) };
            }
        }
        self.after_change(cx);
    }

    fn reset(&mut self, cx: &mut dyn Context) {
        self.state = State::Idle;
        self.disarm(cx);
        self.after_change(cx);
    }

    fn after_change(&mut self, cx: &mut dyn Context) {
        self.refresh_text();
        cx.request_redraw();
        self.schedule_tick(cx);
    }

    /// 面板開著、正在計時：在下一個整秒重畫（每秒只改字串內容，不配置記憶體）。收合時 set_timer 不生效，正好。
    fn schedule_tick(&self, cx: &mut dyn Context) {
        if let State::Running { .. } = self.state {
            let left = self.left_ms();
            let to_next = match left % 1000 {
                0 => 1000,
                r => r,
            };
            cx.set_timer(TICK, to_next as u32 + 5);
        } else {
            cx.kill_timer(TICK);
        }
    }

    fn finish(&mut self, cx: &mut dyn Context) {
        let total = match self.state {
            State::Running { total_ms, .. } => total_ms,
            _ => return,
        };
        self.state = State::Idle;
        self.disarm(cx);
        if self.announce {
            // 停留到使用者展開面板看過為止，不會錯過
            self.activity.clear();
            let _ = write!(self.activity, "⏱\u{FE0E} 時間到・{} 分鐘", total.div_ceil(60_000));
            cx.show_activity(&self.activity, Color::Accent, 0);
        }
        if self.sound {
            // 系統音效配置裡的「鬧鐘 1」，非同步播放、不擋主執行緒
            unsafe {
                let _ = PlaySoundW(w!("Notification.Looping.Alarm"), None, SND_ALIAS | SND_ASYNC);
            }
        }
        self.after_change(cx);
    }

    fn active(&self) -> bool {
        !matches!(self.state, State::Idle)
    }
}

impl Module for Timer {
    fn id(&self) -> &'static str {
        "timer"
    }

    fn size(&self) -> Size {
        Size { w: W, h: H }
    }

    fn configure(&mut self, table: &Table) -> Result<(), String> {
        let announce = table.bool("announce")?.unwrap_or(true);
        let sound = table.bool("sound")?.unwrap_or(true);
        self.announce = announce;
        self.sound = sound;
        Ok(())
    }

    fn event(&mut self, event: Event, cx: &mut dyn Context) {
        match event {
            Event::Shown => {
                self.refresh_text();
                cx.request_redraw();
                self.schedule_tick(cx);
            }
            Event::Timer(TICK) => {
                self.refresh_text();
                cx.request_redraw();
                self.schedule_tick(cx);
            }
            Event::Wake => {
                if self.fired.swap(false, Ordering::Relaxed) {
                    self.finish(cx);
                }
            }
            Event::Click { x, y } => match logic::hit(x, y, self.active()) {
                Some(Hit::Preset(i)) => self.start(PRESETS[i], cx),
                Some(Hit::Start) => self.start(self.custom, cx),
                Some(Hit::Minus) => self.adjust(false, cx),
                Some(Hit::Plus) => self.adjust(true, cx),
                Some(Hit::Toggle) => self.toggle(cx),
                Some(Hit::Reset) => self.reset(cx),
                None => {}
            },
            _ => {}
        }
    }

    /// `ovelo-cli timer 25`（`minutes = 25`）開始倒數；`ovelo-cli timer stop`（`stop = true`）停止。收合時也能用。
    fn receive(&mut self, data: &Table, cx: &mut dyn Context) {
        if data.bool("stop") == Ok(Some(true)) {
            self.reset(cx);
        } else if let Ok(Some(m)) = data.int("minutes")
            && (1..=600).contains(&m)
        {
            self.start(m as u32, cx);
        }
    }

    fn tooltip(&self, x: f32, y: f32) -> Option<&str> {
        Some(match logic::hit(x, y, self.active())? {
            Hit::Preset(0) => "開始 5 分鐘",
            Hit::Preset(1) => "開始 15 分鐘",
            Hit::Preset(_) => "開始 25 分鐘（一個番茄鐘）",
            Hit::Start => "用上面的時間開始",
            Hit::Minus if self.active() => "少一分鐘",
            Hit::Minus => "時長減一分鐘",
            Hit::Plus if self.active() => "多一分鐘",
            Hit::Plus => "時長加一分鐘",
            Hit::Toggle if matches!(self.state, State::Paused { .. }) => "繼續計時",
            Hit::Toggle => "暫停",
            Hit::Reset => "停止並歸零",
        })
    }

    fn draw(&mut self, c: &mut Canvas) {
        let Size { w, h } = c.size();
        c.fill(Rect::new(0.0, 0.0, w, h), Color::Surface, 14.0);
        let style = TextStyle::Display;
        let color = if matches!(self.state, State::Paused { .. }) { Color::TextDim } else { Color::Text };
        c.text(&self.remaining, Rect::new(PAD, 4.0, w - 2.0 * PAD, 50.0), style, color, Align::Center);
        c.text(&self.status, Rect::new(PAD, 50.0, w - 2.0 * PAD, 18.0), TextStyle::Small, Color::TextDim, Align::Center);
        let paused = matches!(self.state, State::Paused { .. });
        let (buttons, n) = logic::buttons(self.active());
        for &(hit, r) in &buttons[..n] {
            c.fill(r, Color::Background, r.h / 2.0);
            // Segoe Fluent Icons：Pause、Play、Stop
            let (text, style) = match hit {
                Hit::Preset(0) => ("5 分", TextStyle::Label),
                Hit::Preset(1) => ("15 分", TextStyle::Label),
                Hit::Preset(_) => ("25 分", TextStyle::Label),
                Hit::Start => ("\u{E768}", TextStyle::Icon),
                Hit::Minus => ("−", TextStyle::Title),
                Hit::Plus => ("＋", TextStyle::Title),
                Hit::Toggle if paused => ("\u{E768}", TextStyle::Icon),
                Hit::Toggle => ("\u{E769}", TextStyle::Icon),
                Hit::Reset => ("\u{E71A}", TextStyle::Icon),
            };
            c.text(text, r, style, Color::Text, Align::Center);
        }
    }
}
