//! 外掛區塊：讓任何程式（Python、PowerShell、Node、自己寫的 exe…）在面板上放一個自己的區塊。
//!
//! 一個外掛就是設定檔裡的一個 `[module.widget-<名稱>]` 區段，把 `widget-<名稱>` 放進模式就會出現。內容有兩種來源：
//! - **`command`**：Ovelo 啟動這個程式，它每印一行 JSON（`{"text": "23°C", "sub": "晴"}`）畫面就更新；
//!   面板展開、收合、被點擊時，Ovelo 會寫一行 JSON 事件到它的標準輸入（`{"event": "click", ...}`）。
//! - **本機 API**：`ovelo-cli widget <名稱> --text "..."`，或 named pipe 的 `cmd = "send"`。適合排程、建置腳本這類偶爾才更新的。
//!
//! 協定細節見 docs/plugins.md。
//!
//! 效能重點（CLAUDE.md 第 2 節第 5 條：核心不准被外掛拖慢）：
//! - 外掛在獨立行程，壞掉或卡住都不影響膠囊；讀寫各在自己的執行緒，主執行緒從不等外掛。
//! - 外掛狂印時只保留合併後的最新狀態，同一時間最多一則喚醒在排隊；畫面只在面板展開時畫。
//! - 提醒（`notify`）每個外掛最快 3 秒一則，多的丟掉，不會洗版。
//! - 字串欄位重複使用，`draw` 不配置記憶體。

pub mod logic;
mod proc;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ovelo_api::{Align, Canvas, Color, Context, Event, Module, Rect, Size, Table, TextStyle};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::HSTRING;

use logic::Update;

const H: f32 = 84.0;
const PAD: f32 = 14.0;
const ICON: f32 = 32.0;
/// 同一個外掛兩則提醒至少間隔多久。
const NOTIFY_GAP: Duration = Duration::from_secs(3);

pub struct Widget {
    id: &'static str,
    width: f32,
    /// 設定的圖示（Segoe Fluent Icons 字元），空字串＝不顯示。
    icon: String,
    /// 設定檔裡的標題（外掛沒送 title 時用它）。
    default_title: String,
    command: String,
    on_click: String,
    badge_on: bool,

    title: String,
    text: String,
    sub: String,
    value: f32,
    danger: bool,
    status: String,
    /// 有 `status` 時的提示：原因常常比一行長，畫面上會被截斷，滑上去要看得到全文。
    status_tip: String,

    shared: Arc<proc::Shared>,
    plugin: Option<proc::Plugin>,
    /// 已經試著啟動過（失敗也算）；改了 command 才重來。
    started: bool,
    /// 第一個事件時記下來：設定檔改了 command 時馬上重新啟動，不必等下一個事件。
    waker: Option<ovelo_api::Waker>,
    /// 設定改了，膠囊上的標記要收掉（`configure` 裡沒有 Context，等 `Wake` 再做）。
    drop_badge: bool,
    last_notify: Option<Instant>,
}

impl Widget {
    /// `id` 必須是 `widget-<名稱>`（核心在建立前已檢查，見 [`logic::valid_name`]）。
    pub fn new(id: &'static str) -> Self {
        Widget {
            id,
            width: 240.0,
            icon: String::new(),
            default_title: String::new(),
            command: String::new(),
            on_click: String::new(),
            badge_on: true,
            title: String::with_capacity(32),
            text: String::with_capacity(64),
            sub: String::with_capacity(64),
            value: -1.0,
            danger: false,
            status: String::new(),
            status_tip: String::new(),
            shared: new_shared(),
            plugin: None,
            started: false,
            waker: None,
            drop_badge: false,
            last_notify: None,
        }
    }

    fn dir() -> PathBuf {
        let base = std::env::var_os("APPDATA").map_or_else(std::env::temp_dir, PathBuf::from);
        base.join("Ovelo")
    }

    fn start(&mut self, cx: &mut dyn Context) {
        self.waker = Some(cx.waker());
        self.spawn();
        cx.request_redraw();
    }

    fn spawn(&mut self) {
        self.started = true;
        self.plugin = None;
        self.status.clear();
        // 每次啟動用新的收件匣：舊外掛結束時的「已結束」寫進舊的，不會被當成新外掛結束
        self.shared = new_shared();
        // 換外掛（或重新啟動）：清掉上一個外掛留下的內容
        if !self.command.is_empty() {
            self.clear_content();
        }
        let Some(waker) = self.waker else { return };
        if self.command.is_empty() {
            return;
        }
        match proc::Plugin::spawn(&self.command, &Self::dir(), self.shared.clone(), waker) {
            Ok(p) => self.plugin = Some(p),
            Err(e) => self.stopped(e),
        }
    }

    fn clear_content(&mut self) {
        self.title.clear();
        self.title.push_str(&self.default_title);
        self.text.clear();
        self.sub.clear();
        self.value = -1.0;
        self.danger = false;
    }

    fn apply(&mut self, u: Update, cx: &mut dyn Context) {
        fn set(dst: &mut String, src: Option<String>) -> bool {
            match src {
                Some(s) if *dst != s => {
                    dst.clear();
                    dst.push_str(&s);
                    true
                }
                _ => false,
            }
        }
        let mut changed = set(&mut self.title, u.title);
        changed |= set(&mut self.text, u.text);
        changed |= set(&mut self.sub, u.sub);
        if let Some(v) = u.value
            && v != self.value
        {
            self.value = v;
            changed = true;
        }
        if let Some(d) = u.danger
            && d != self.danger
        {
            self.danger = d;
            changed = true;
        }
        if let Some(b) = u.badge
            && self.badge_on
        {
            cx.set_badge(&b);
        }
        if let Some(n) = u.notify.filter(|n| !n.is_empty()) {
            let now = Instant::now();
            if self.last_notify.is_none_or(|t| now.duration_since(t) >= NOTIFY_GAP) {
                self.last_notify = Some(now);
                cx.show_activity(&n, if self.danger { Color::Danger } else { Color::Accent }, 3000);
            }
        }
        if changed {
            cx.request_redraw();
        }
    }

    /// 外掛沒在執行：記下原因。
    fn stopped(&mut self, why: String) {
        self.status_tip = format!("{why}\n點一下重新啟動外掛");
        self.status = why;
    }

    fn send_event(&self, line: String) {
        if let Some(p) = &self.plugin {
            p.send(line);
        }
    }
}

fn new_shared() -> Arc<proc::Shared> {
    Arc::new(proc::Shared { inbox: Mutex::new(proc::Inbox::default()), queued: AtomicBool::new(false) })
}

/// 給 examples/widget_probe.rs 用：啟動 `command`、等 `wait`、把收到的內容（合併後）與結束原因交回來，然後關掉外掛。
#[doc(hidden)]
pub fn probe(command: &str, wait: Duration, events: &[&str]) -> Result<(Update, Option<String>), String> {
    let shared = new_shared();
    let waker = ovelo_api::Waker::new(windows::Win32::Foundation::HWND::default(), 0, 0);
    let plugin = proc::Plugin::spawn(command, &std::env::current_dir().map_err(|e| e.to_string())?, shared.clone(), waker)?;
    for e in events {
        plugin.send(format!("{e}
"));
    }
    std::thread::sleep(wait);
    drop(plugin);
    std::thread::sleep(Duration::from_millis(300));
    let inbox = std::mem::take(&mut *shared.inbox.lock().unwrap_or_else(|e| e.into_inner()));
    Ok((inbox.update, inbox.exited))
}

impl Module for Widget {
    fn id(&self) -> &'static str {
        self.id
    }

    fn size(&self) -> Size {
        Size { w: self.width, h: H }
    }

    fn configure(&mut self, table: &Table) -> Result<(), String> {
        let path = table.path().to_owned();
        let width = table.int("width")?.unwrap_or(240);
        if !(160..=480).contains(&width) {
            return Err(format!("[{path}] width 要在 160 到 480 之間"));
        }
        let icon = table.str("icon")?.unwrap_or("").to_owned();
        let title = table.str("title")?.unwrap_or("").to_owned();
        let command = table.str("command")?.unwrap_or("").trim().to_owned();
        let on_click = table.str("on_click")?.unwrap_or("").trim().to_owned();
        let badge_on = table.bool("badge")?.unwrap_or(true);
        self.width = width as f32;
        self.icon = icon;
        if self.title.is_empty() || self.title == self.default_title {
            self.title.clear();
            self.title.push_str(&title);
        }
        self.default_title = title;
        self.on_click = on_click;
        // 關掉標記，或換了外掛：舊的標記不會再更新
        if let Some(w) = self.waker
            && ((self.badge_on && !badge_on) || command != self.command)
        {
            self.drop_badge = true;
            w.wake();
        }
        self.badge_on = badge_on;
        if command != self.command {
            self.command = command;
            if self.waker.is_some() {
                // 拿掉 command 也要清：外掛已經關掉，留著的數字看起來像還在更新
                self.clear_content();
                // 已經在運作：馬上換成新的外掛（畫面在下一次重繪時更新）
                self.spawn();
            } else {
                // 還沒收到第一個事件：等第一個事件再啟動
                self.started = false;
                self.plugin = None;
            }
        }
        Ok(())
    }

    fn event(&mut self, event: Event, cx: &mut dyn Context) {
        if !self.started {
            self.start(cx);
        }
        match event {
            Event::Shown => self.send_event("{\"event\":\"shown\"}\n".to_owned()),
            Event::Hidden => self.send_event("{\"event\":\"hidden\"}\n".to_owned()),
            Event::Wake => {
                if std::mem::take(&mut self.drop_badge) {
                    cx.set_badge("");
                }
                self.shared.queued.store(false, Ordering::Release);
                let inbox = std::mem::take(&mut *self.shared.inbox.lock().unwrap_or_else(|e| e.into_inner()));
                if !inbox.update.is_empty() {
                    self.apply(inbox.update, cx);
                }
                if let Some(why) = inbox.exited
                    && self.plugin.is_some()
                {
                    self.plugin = None;
                    self.stopped(why);
                    // 不會再更新了：收掉它在膠囊上的標記，免得一直顯示舊的數字
                    cx.set_badge("");
                    cx.request_redraw();
                }
            }
            Event::Click { x, y } => {
                // 外掛結束了：點一下重新啟動
                if self.plugin.is_none() && !self.command.is_empty() {
                    self.start(cx);
                    return;
                }
                self.send_event(format!("{{\"event\":\"click\",\"x\":{x:.0},\"y\":{y:.0},\"w\":{:.0},\"h\":{H:.0}}}\n", self.width));
                if let Some((prog, args)) = logic::split_command(&self.on_click) {
                    let dir = HSTRING::from(Self::dir().to_string_lossy().as_ref());
                    unsafe {
                        ShellExecuteW(None, &HSTRING::from("open"), &HSTRING::from(prog), &HSTRING::from(args), &dir, SW_SHOWNORMAL);
                    }
                }
            }
            Event::Wheel { notches, .. } => {
                self.send_event(format!("{{\"event\":\"wheel\",\"notches\":{notches:.2}}}\n"));
            }
            _ => {}
        }
    }

    /// `ovelo-cli widget <名稱> --text ...` 或 `cmd = "send"`、`module = "widget-<名稱>"`。
    fn receive(&mut self, data: &Table, cx: &mut dyn Context) {
        let u = logic::from_table(data);
        if !u.is_empty() {
            self.apply(u, cx);
        }
    }

    fn tooltip(&self, _x: f32, _y: f32) -> Option<&str> {
        if !self.status.is_empty() && !self.command.is_empty() {
            Some(&self.status_tip)
        } else if !self.on_click.is_empty() {
            Some(self.on_click.as_str())
        } else if !self.sub.is_empty() {
            Some(self.sub.as_str())
        } else {
            None
        }
    }

    fn draw(&mut self, c: &mut Canvas) {
        let Size { w, h } = c.size();
        c.fill(Rect::new(0.0, 0.0, w, h), Color::Surface, 14.0);
        let accent = if self.danger { Color::Danger } else { Color::Accent };
        let mut left = PAD;
        if !self.icon.is_empty() {
            c.text(&self.icon, Rect::new(PAD, (h - ICON) / 2.0, ICON, ICON), TextStyle::Icon, accent, Align::Center);
            left += ICON + 8.0;
        }
        let tw = w - left - PAD;
        if self.text.is_empty() && self.sub.is_empty() {
            let title = if self.title.is_empty() { self.id } else { self.title.as_str() };
            c.text(title, Rect::new(left, 14.0, tw, 22.0), TextStyle::Label, Color::Text, Align::Leading);
            let hint = if !self.status.is_empty() {
                self.status.as_str()
            } else if self.command.is_empty() {
                "等待 ovelo-cli widget 送資料"
            } else {
                "等待外掛輸出…"
            };
            c.text(hint, Rect::new(left, 40.0, tw, 20.0), TextStyle::Small, Color::TextDim, Align::Leading);
            return;
        }
        c.text(&self.title, Rect::new(left, 8.0, tw, 18.0), TextStyle::Small, Color::TextDim, Align::Leading);
        c.text(&self.text, Rect::new(left, 26.0, tw, 26.0), TextStyle::Title, Color::Text, Align::Leading);
        let sub = if self.status.is_empty() { &self.sub } else { &self.status };
        c.text(sub, Rect::new(left, 52.0, tw, 18.0), TextStyle::Small, Color::TextDim, Align::Leading);
        if let Some(f) = logic::bar_fraction(self.value) {
            let bar = Rect::new(left, h - 10.0, tw, 4.0);
            c.fill(bar, Color::Background, 2.0);
            if f > 0.0 {
                c.fill(Rect::new(bar.x, bar.y, bar.w * f, bar.h), accent, 2.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltip_shows_the_whole_reason_and_what_to_do() {
        let mut m = Widget::new("widget-x");
        m.configure(&ovelo_api::config::parse("command = 'C:\\nope.exe'").unwrap()).unwrap();
        assert_eq!(m.tooltip(5.0, 5.0), None);
        m.stopped("找不到程式：C:\\nope.exe".into());
        assert_eq!(m.tooltip(5.0, 5.0), Some("找不到程式：C:\\nope.exe\n點一下重新啟動外掛"));
    }
}
