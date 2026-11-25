//! 藍牙裝置模組：已配對裝置（耳機、滑鼠、鍵盤…不限廠牌）的連線狀態與電量，AirPods 另外顯示左右耳與充電盒。
//!
//! 效能重點（詳見 docs/decisions.md）：
//! - 連線狀態與電量都靠系統推送（DeviceWatcher），不輪詢；閒置時 0 喚醒。
//! - AirPods 的左右耳電量要聽 BLE 廣播，只在「Apple 耳機剛連上」（最多 10 秒，收到電量就停）
//!   與「面板展開中」（最多 30 秒，收起就停）才掃描。
//! - 繪製時不配置記憶體：每列的文字在資料改變時寫好，`draw` 只畫。

#[doc(hidden)]
pub mod audio;
mod logic;
mod worker;

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::mpsc::Sender;

use logic::{Kind, Pods};
use ovelo_api::{Align, Canvas, Color, Context, Event, Module, Rect, Size, Table, TextStyle};
use windows::core::{GUID, HSTRING};
use worker::{Cmd, Shared};

const WIDTH: f32 = 300.0;
const PAD: f32 = 8.0;
const ROW_H: f32 = 44.0;
const MAX_ROWS: usize = 4;
const HEIGHT: f32 = PAD * 2.0 + ROW_H * MAX_ROWS as f32;
const BTN_W: f32 = 52.0;
const BTN_H: f32 = 26.0;
/// 剛連上時掃描 AirPods 廣播的上限；收到電量就提早停。
const SCAN_ON_CONNECT_MS: u32 = 10_000;
/// 面板展開時掃描的上限（收起就停）。AirPods 電量變化很慢，30 秒內看到一次就夠。
const SCAN_ON_SHOW_MS: u32 = 30_000;

struct Row {
    id: HSTRING,
    name: String,
    container: GUID,
    connected: bool,
    kind: Kind,
    battery: Option<u8>,
    /// Apple 耳機的型號（PnP 硬體 ID 的 PID）。
    model: Option<u16>,
    /// 第二行：「已連線 · 80%」「未連線」「連線中…」。
    status: String,
    busy: bool,
}

pub struct Bluetooth {
    // 設定
    low_battery: u8,
    airpods: bool,
    rssi_min: i32,
    notify: bool,

    shared: Arc<Shared>,
    tx: Option<Sender<Cmd>>,
    visible: bool,
    rows: Vec<Row>,
    pods: Option<Pods>,
    /// 等 AirPods 電量出來才顯示「已連線」提示的裝置。
    pending_notice: Option<GUID>,
    msg: String,
}

impl Default for Bluetooth {
    fn default() -> Self {
        Self::new()
    }
}

impl Bluetooth {
    pub fn new() -> Self {
        Bluetooth {
            low_battery: 20,
            airpods: true,
            rssi_min: -70,
            notify: true,
            shared: Arc::new(Shared::default()),
            tx: None,
            visible: false,
            rows: Vec::new(),
            pods: None,
            pending_notice: None,
            msg: String::with_capacity(96),
        }
    }

    fn send(&self, cmd: Cmd) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(cmd);
        }
    }

    fn start(&mut self, cx: &mut dyn Context) {
        if self.tx.is_none() {
            self.shared.set_rssi_min(self.rssi_min);
            self.tx = worker::spawn(self.shared.clone(), cx.waker()).ok();
        }
    }

    /// 連著的 Apple 耳機型號（有好幾副時取第一副）。
    fn connected_apple(&self) -> Option<(GUID, u16)> {
        self.rows.iter().find(|r| r.connected && r.model.is_some()).map(|r| (r.container, r.model.unwrap_or(0)))
    }

    fn scan_for_panel(&self) {
        if self.airpods
            && let Some((_, model)) = self.connected_apple()
        {
            self.send(Cmd::Scan { model, ms: SCAN_ON_SHOW_MS });
        }
    }

    fn notice(&mut self, cx: &mut dyn Context, color: Color) {
        if self.notify {
            cx.show_activity(&self.msg, color, 4000);
        }
    }

    /// 從背景狀態更新畫面資料，順便找出要提示的變化。
    fn update(&mut self, cx: &mut dyn Context) {
        let Ok(mut st) = self.shared.state.lock() else { return };
        let scan_ended = std::mem::take(&mut st.scan_ended);
        let failed = st.connect_failed.take();
        let new_pods = st.pods;
        let mut rows: Vec<Row> = st
            .devices
            .iter()
            .map(|d| Row {
                id: d.id.clone(),
                name: d.name.clone(),
                container: d.container,
                connected: d.connected,
                kind: d.kind,
                battery: if d.connected { st.battery(d.container) } else { None },
                model: st.apple_model(d.container),
                status: String::new(),
                busy: false,
            })
            .collect();
        drop(st);
        // 連著的排前面，其餘照名稱
        rows.sort_by(|a, b| b.connected.cmp(&a.connected).then_with(|| a.name.cmp(&b.name)));

        let mut scan: Option<u16> = None;
        for r in &mut rows {
            let Some(old) = self.rows.iter().find(|o| o.id == r.id) else { continue };
            // 送出連線指令後、狀態還沒變之前，維持「連線中…」
            r.busy = old.busy && old.connected == r.connected && failed != Some(r.container);
            if !old.connected && r.connected {
                match r.model {
                    Some(m) if self.airpods => {
                        // Apple 耳機：等廣播的左右耳電量出來再一起提示
                        self.pending_notice = Some(r.container);
                        scan = Some(m);
                    }
                    _ => {
                        logic::activity(&mut self.msg, &r.name, "已連線", r.battery, None);
                        self.notice(cx, Color::Accent);
                    }
                }
            } else if old.connected && !r.connected {
                if self.pending_notice == Some(r.container) {
                    self.pending_notice = None;
                }
                logic::activity(&mut self.msg, &r.name, "已中斷", None, None);
                self.notice(cx, Color::Accent);
            } else if r.connected && logic::crossed_low(old.battery, r.battery, self.low_battery) && r.model.is_none() {
                logic::activity(&mut self.msg, &r.name, "電量低", r.battery, None);
                self.notice(cx, Color::Danger);
            }
        }
        if let Some(c) = failed
            && let Some(r) = rows.iter().find(|r| r.container == c)
        {
            logic::activity(&mut self.msg, &r.name, "無法切換連線", None, None);
            self.notice(cx, Color::Danger);
        }
        self.rows = rows;

        // AirPods 電量：只在自己那副連著時採用
        let apple = self.connected_apple();
        let pods = if apple.is_some() && self.airpods { new_pods } else { None };
        if let (Some((_, _)), Some(p)) = (apple, pods) {
            let old_low = self.pods.as_ref().and_then(logic::pods_low);
            if self.pending_notice.is_none() && logic::crossed_low(old_low, logic::pods_low(&p), self.low_battery) {
                let name = self.rows.iter().find(|r| r.connected && r.model.is_some()).map(|r| r.name.as_str());
                logic::activity(&mut self.msg, name.unwrap_or("AirPods"), "電量低", None, Some(&p));
                self.notice(cx, Color::Danger);
            }
        }
        if apple.is_none() {
            // 斷線後下一副（或下次連上）重新掃，不沿用舊的電量
            if let Ok(mut st) = self.shared.state.lock() {
                st.pods = None;
            }
        }
        self.pods = pods;

        if let Some(c) = self.pending_notice
            && (pods.is_some() || scan_ended && scan.is_none())
        {
            self.pending_notice = None;
            if let Some(r) = self.rows.iter().find(|r| r.container == c) {
                logic::activity(&mut self.msg, &r.name, "已連線", r.battery, pods.as_ref());
                self.notice(cx, Color::Accent);
            }
            if !self.visible {
                self.send(Cmd::StopScan);
            }
        }
        if let Some(model) = scan {
            self.send(Cmd::Scan { model, ms: SCAN_ON_CONNECT_MS });
        }
        self.write_status();
        cx.request_redraw();
    }

    fn write_status(&mut self) {
        for r in &mut self.rows {
            r.status.clear();
            if r.busy {
                r.status.push_str(if r.connected { "中斷中…" } else { "連線中…" });
                continue;
            }
            if !r.connected {
                r.status.push_str("未連線");
                continue;
            }
            r.status.push_str("已連線");
            match (&self.pods, r.model) {
                (Some(p), Some(_)) => {
                    r.status.push_str(" · ");
                    logic::write_pods(&mut r.status, p);
                }
                _ => {
                    if let Some(b) = r.battery {
                        let _ = write!(r.status, " · {b}%");
                    }
                }
            }
        }
    }

    fn click(&mut self, x: f32, y: f32, cx: &mut dyn Context) {
        let Some(i) = row_at(y) else { return };
        if x < WIDTH - PAD - BTN_W - 8.0 {
            return;
        }
        let Some(r) = self.rows.get_mut(i) else { return };
        // 只有音訊裝置能從 Ovelo 連線／中斷（見 audio.rs）
        if r.kind != Kind::Audio || r.busy {
            return;
        }
        r.busy = true;
        let (container, connect) = (r.container, !r.connected);
        self.send(Cmd::Connect { container, connect });
        self.write_status();
        cx.request_redraw();
    }
}

fn row_at(y: f32) -> Option<usize> {
    let i = ((y - PAD) / ROW_H).floor();
    (i >= 0.0 && (i as usize) < MAX_ROWS).then_some(i as usize)
}

impl Drop for Bluetooth {
    fn drop(&mut self) {
        self.send(Cmd::Quit);
    }
}

impl Module for Bluetooth {
    fn id(&self) -> &'static str {
        "bluetooth"
    }

    fn size(&self) -> Size {
        Size { w: WIDTH, h: HEIGHT }
    }

    fn configure(&mut self, table: &Table) -> Result<(), String> {
        let low = table.int("low_battery")?.unwrap_or(20);
        if !(0..=100).contains(&low) {
            return Err("module.bluetooth.low_battery 要在 0 到 100 之間".into());
        }
        let airpods = table.bool("airpods")?.unwrap_or(true);
        let rssi = table.int("rssi_min")?.unwrap_or(-70);
        if !(-100..=-30).contains(&rssi) {
            return Err("module.bluetooth.rssi_min 要在 -100 到 -30 之間".into());
        }
        let notify = table.bool("notify")?.unwrap_or(true);
        self.low_battery = low as u8;
        self.airpods = airpods;
        self.rssi_min = rssi as i32;
        self.notify = notify;
        self.shared.set_rssi_min(self.rssi_min);
        Ok(())
    }

    fn event(&mut self, event: Event, cx: &mut dyn Context) {
        match event {
            Event::Hidden => {
                self.visible = false;
                // 第一個事件：開始監聽，收起時也要能提示連線、斷線、電量偏低
                self.start(cx);
                // 收起就停掃描；剛連上、還在等電量的那次例外（它自己會到期）
                if self.pending_notice.is_none() {
                    self.send(Cmd::StopScan);
                }
            }
            Event::Shown => {
                self.visible = true;
                self.start(cx);
                self.scan_for_panel();
            }
            Event::Wake => self.update(cx),
            Event::Click { x, y } => self.click(x, y, cx),
            Event::Timer(_) => {}
        }
    }

    fn draw(&mut self, c: &mut Canvas) {
        let Size { w, h } = c.size();
        c.fill(Rect::new(0.0, 0.0, w, h), Color::Surface, 14.0);
        if self.rows.is_empty() {
            c.text("沒有已配對的藍牙裝置", Rect::new(0.0, 0.0, w, h), TextStyle::Body, Color::TextDim, Align::Center);
            return;
        }
        for (i, r) in self.rows.iter().take(MAX_ROWS).enumerate() {
            let y = PAD + i as f32 * ROW_H;
            let color = if r.connected { Color::Text } else { Color::TextDim };
            c.text(r.kind.glyph(), Rect::new(12.0, y + 10.0, 24.0, 24.0), TextStyle::Icon, color, Align::Center);
            let text_w = w - 48.0 - BTN_W - PAD - 12.0;
            c.text(&r.name, Rect::new(46.0, y + 5.0, text_w, 18.0), TextStyle::Label, color, Align::Leading);
            let low = r.connected && r.battery.is_some_and(|b| b <= self.low_battery);
            let status_color = if low { Color::Danger } else { Color::TextDim };
            c.text(&r.status, Rect::new(46.0, y + 23.0, text_w, 16.0), TextStyle::Small, status_color, Align::Leading);
            if r.kind == Kind::Audio {
                let b = Rect::new(w - PAD - BTN_W - 4.0, y + (ROW_H - BTN_H) / 2.0, BTN_W, BTN_H);
                c.fill(b, Color::Background, 8.0);
                let label = if r.connected { "中斷" } else { "連線" };
                let fg = if r.busy { Color::TextDim } else { Color::Text };
                c.text(label, b, TextStyle::Small, fg, Align::Center);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ovelo_api::config::parse;

    fn section(src: &str) -> Table {
        let t = parse(src).unwrap();
        t.table("module").and_then(|m| m.table("bluetooth")).unwrap().clone()
    }

    #[test]
    fn configure_validates() {
        let mut m = Bluetooth::new();
        assert!(m.configure(&section("[module.bluetooth]\nlow_battery = 15\nairpods = false\nrssi_min = -60\n")).is_ok());
        assert_eq!((m.low_battery, m.airpods, m.rssi_min), (15, false, -60));
        assert!(m.configure(&section("[module.bluetooth]\nlow_battery = \"x\"\n")).is_err());
        assert!(m.configure(&section("[module.bluetooth]\nrssi_min = -10\n")).is_err());
        assert_eq!(m.low_battery, 15, "錯誤時保留原本的設定");
    }

    #[test]
    fn row_hit_test() {
        assert_eq!(row_at(PAD + 1.0), Some(0));
        assert_eq!(row_at(PAD + ROW_H * 3.5), Some(3));
        assert_eq!(row_at(2.0), None);
        assert_eq!(row_at(HEIGHT - 1.0), None);
    }
}
