//! 計時器（番茄鐘）：點 5／15／25／45 分鐘開始倒數，可以暫停、停止；時間到用停留型即時活動提醒。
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

use logic::{H, Hit, PAD, PRESETS, W};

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
    announce: bool,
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
            announce: true,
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
                self.remaining.clear();
                self.remaining.push_str("計時器");
                self.status.push_str("選一個時間開始");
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
            cx.show_activity(&format!("⏱ 時間到・{} 分鐘", total / 60_000), Color::Accent, 0);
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
        self.announce = table.bool("announce")?.unwrap_or(true);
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
            Hit::Preset(2) => "開始 25 分鐘（一個番茄鐘）",
            Hit::Preset(_) => "開始 45 分鐘",
            Hit::Toggle if matches!(self.state, State::Paused { .. }) => "繼續計時",
            Hit::Toggle => "暫停",
            Hit::Reset => "停止並歸零",
        })
    }

    fn draw(&mut self, c: &mut Canvas) {
        let Size { w, h } = c.size();
        c.fill(Rect::new(0.0, 0.0, w, h), Color::Surface, 14.0);
        let style = if self.active() { TextStyle::Display } else { TextStyle::Title };
        let color = if matches!(self.state, State::Paused { .. }) { Color::TextDim } else { Color::Text };
        c.text(&self.remaining, Rect::new(PAD, 4.0, w - 2.0 * PAD, 50.0), style, color, Align::Center);
        c.text(&self.status, Rect::new(PAD, 50.0, w - 2.0 * PAD, 18.0), TextStyle::Small, Color::TextDim, Align::Center);
        let paused = matches!(self.state, State::Paused { .. });
        for (hit, r) in logic::buttons(self.active()) {
            c.fill(r, Color::Background, r.h / 2.0);
            // Segoe Fluent Icons：Pause、Play、Stop
            let (text, style) = match hit {
                Hit::Preset(0) => ("5 分", TextStyle::Label),
                Hit::Preset(1) => ("15 分", TextStyle::Label),
                Hit::Preset(2) => ("25 分", TextStyle::Label),
                Hit::Preset(_) => ("45 分", TextStyle::Label),
                Hit::Toggle if paused => ("\u{E768}", TextStyle::Icon),
                Hit::Toggle => ("\u{E769}", TextStyle::Icon),
                Hit::Reset => ("\u{E71A}", TextStyle::Icon),
            };
            c.text(text, r, style, Color::Text, Align::Center);
        }
    }
}
