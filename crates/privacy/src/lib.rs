//! 隱私指示燈：有 App 在用麥克風或鏡頭時，收合膠囊右側亮紅色的麥克風／鏡頭圖示（像手機的橘點、綠點），
//! 開始使用的那一刻用即時活動說是哪個 App；展開面板看得到目前是誰在用。
//!
//! 效能重點：背景執行緒用 `RegNotifyChangeKeyValue` 等系統通知（見 watch.rs），平常 0 CPU、不計時；
//! 狀態改變才喚醒主執行緒。顯示用的字串在狀態改變時寫好，`draw` 不配置記憶體。

pub mod logic;
mod mute;
mod watch;

use std::fmt::Write as _;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};

use ovelo_api::{Align, Canvas, Color, Context, Event, Module, Rect, Size, Table, TextStyle, Waker};

use logic::Usage;

const W: f32 = 240.0;
const H: f32 = 84.0;
const PAD: f32 = 14.0;

pub struct Privacy {
    badge: bool,
    announce: bool,
    shared: watch::Shared,
    stop: Option<watch::Stop>,
    /// 改設定時用來叫醒自己，讓標記馬上更新。
    waker: Option<Waker>,
    usage: Usage,
    mic_line: String,
    cam_line: String,
    /// 預設麥克風是否靜音；None = 還不知道或沒有錄音裝置。
    muted: Option<bool>,
    /// 背景讀取／設定靜音的結果。
    mute_rx: Option<Receiver<Option<bool>>>,
}

impl Default for Privacy {
    fn default() -> Self {
        Self::new()
    }
}

impl Privacy {
    pub fn new() -> Self {
        let mut p = Privacy {
            badge: true,
            announce: true,
            shared: Arc::new(Mutex::new(None)),
            stop: None,
            waker: None,
            usage: Usage::default(),
            mic_line: String::new(),
            cam_line: String::new(),
            muted: None,
            mute_rx: None,
        };
        p.write_lines();
        p
    }

    fn write_lines(&mut self) {
        for (line, apps) in [(&mut self.mic_line, &self.usage.mic), (&mut self.cam_line, &self.usage.cam)] {
            line.clear();
            if apps.is_empty() {
                line.push_str("沒有使用");
            } else {
                let _ = write!(line, "{}", apps.join("、"));
            }
        }
    }

    fn apply(&mut self, new: Usage, cx: &mut dyn Context) {
        if new == self.usage {
            return;
        }
        if self.announce
            && let Some(text) = logic::started(&self.usage, &new)
        {
            cx.show_activity(&text, Color::Danger, 3500);
        }
        self.usage = new;
        self.write_lines();
        cx.request_redraw();
    }

    /// 沒變時核心不會重畫，可以重複呼叫。
    fn show_badge(&self, cx: &mut dyn Context) {
        cx.set_badge(if self.badge { logic::badge(&self.usage) } else { "" });
    }
}

/// 給 examples/privacy_probe.rs 用：掃描一次現在的使用狀況。
#[doc(hidden)]
pub fn probe() -> Usage {
    watch::current()
}

/// 給 examples/privacy_probe.rs 用：讀預設麥克風是否靜音（不改變）。
#[doc(hidden)]
pub fn probe_mute() -> Option<bool> {
    mute::read()
}

impl Privacy {
    fn mute_op(&mut self, op: mute::Op, cx: &mut dyn Context) {
        if self.mute_rx.is_some() {
            return;
        }
        let (tx, rx) = channel();
        mute::spawn(op, tx, cx.waker());
        self.mute_rx = Some(rx);
    }
}

/// 麥克風那一列（點一下靜音／取消）。
fn mic_row(y: f32) -> bool {
    (8.0..40.0).contains(&y)
}

impl Drop for Privacy {
    fn drop(&mut self) {
        if let Some(s) = &self.stop {
            s.stop();
        }
    }
}

impl Module for Privacy {
    fn id(&self) -> &'static str {
        "privacy"
    }

    fn size(&self) -> Size {
        Size { w: W, h: H }
    }

    fn configure(&mut self, table: &Table) -> Result<(), String> {
        let badge = table.bool("badge")?.unwrap_or(true);
        let announce = table.bool("announce")?.unwrap_or(true);
        if badge != self.badge {
            self.badge = badge;
            // 這裡不能改標記：醒來時再套用
            if let Some(w) = self.waker {
                w.wake();
            }
        }
        self.announce = announce;
        Ok(())
    }

    fn event(&mut self, event: Event, cx: &mut dyn Context) {
        match event {
            // 第一個事件（啟動時是 Hidden）就開始監看：收合時也要能亮燈
            Event::Hidden | Event::Shown if self.stop.is_none() => {
                self.waker = Some(cx.waker());
                // 啟動當下就在用的（例如開著會議時重開 Ovelo）：只亮燈，不跳通知
                let now = watch::current();
                self.usage = now;
                self.write_lines();
                self.show_badge(cx);
                self.stop = watch::spawn(self.shared.clone(), cx.waker());
                cx.request_redraw();
                // 面板開著時才加入這個模組：第一個事件就是 Shown，也要讀靜音狀態
                if matches!(event, Event::Shown) {
                    self.mute_op(mute::Op::Read, cx);
                }
            }
            Event::Wake => {
                let new = self.shared.lock().unwrap_or_else(|e| e.into_inner()).take();
                if let Some(new) = new {
                    self.apply(new, cx);
                }
                self.show_badge(cx);
                if let Some(state) = self.mute_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
                    self.mute_rx = None;
                    if state != self.muted {
                        if let (Some(true), Some(_)) = (state, self.muted) {
                            cx.show_activity("麥克風已靜音", Color::Danger, 2000);
                        } else if let (Some(false), Some(_)) = (state, self.muted) {
                            cx.show_activity("麥克風已取消靜音", Color::Accent, 2000);
                        }
                        self.muted = state;
                        cx.request_redraw();
                    }
                }
            }
            // 每次展開讀一次（會議軟體也可能改過）
            Event::Shown => self.mute_op(mute::Op::Read, cx),
            Event::Click { y, .. } if mic_row(y) => {
                if let Some(m) = self.muted {
                    self.mute_op(mute::Op::Set(!m), cx);
                }
            }
            _ => {}
        }
    }

    fn tooltip(&self, _x: f32, y: f32) -> Option<&str> {
        if !mic_row(y) {
            return None;
        }
        match self.muted {
            Some(true) => Some("麥克風已靜音，點一下取消"),
            Some(false) => Some("點一下讓麥克風靜音（預設錄音裝置）"),
            None => Some("找不到錄音裝置"),
        }
    }

    fn draw(&mut self, c: &mut Canvas) {
        let Size { w, h } = c.size();
        c.fill(Rect::new(0.0, 0.0, w, h), Color::Surface, 14.0);
        let rows = [("\u{E720}", "麥克風", &self.mic_line, !self.usage.mic.is_empty()), ("\u{E714}", "鏡頭", &self.cam_line, !self.usage.cam.is_empty())];
        for (i, (icon, name, line, on)) in rows.iter().enumerate() {
            let y = 10.0 + i as f32 * 32.0;
            let color = if *on { Color::Danger } else { Color::TextDim };
            c.text(icon, Rect::new(PAD, y, 22.0, 28.0), TextStyle::Icon, color, Align::Center);
            c.text(name, Rect::new(PAD + 30.0, y, 52.0, 28.0), TextStyle::Label, Color::Text, Align::Leading);
            let text_color = if *on { Color::Text } else { Color::TextDim };
            let muted = i == 0 && self.muted == Some(true);
            let tail = if muted { 52.0 } else { 0.0 };
            c.text(line, Rect::new(PAD + 84.0, y, w - PAD * 2.0 - 84.0 - tail, 28.0), TextStyle::Body, text_color, Align::Leading);
            if muted {
                c.text("已靜音", Rect::new(w - PAD - 48.0, y, 48.0, 28.0), TextStyle::Label, Color::Danger, Align::Trailing);
            }
        }
    }
}
