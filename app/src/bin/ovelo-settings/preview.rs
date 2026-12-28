//! 「預覽」頁：用模組自己的 `draw` 畫出面板展開後真正的樣子。
//!
//! - 只在第一次打開預覽頁時建立模組（設定程式關掉就整個結束，不影響 Ovelo 本體）。
//! - 模組照常收到 `Shown`、`Wake`、`Timer`，所以時間、歌曲、電量都是真的；點擊不轉給模組（只是預覽）。
//! - 即時活動、標記、卡片都忽略：那些是膠囊上的東西，預覽只畫面板。
//! - 面板外框與品牌列用和本體相同的 `Layout` 計算位置。

use ovelo_api::{Align, Canvas, Color, Context, Event, Module, Placement, Rect, Resources, Size, Table, TextStyle, Value, Waker};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::{D2D1_ROUNDED_RECT, ID2D1DeviceContext};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer, WM_APP};

use windows_numerics::Matrix3x2;

use crate::config::Config;
use crate::layout::{DOT, EXPANDED_RADIUS, Geometry, Layout};
use crate::modules;

/// 模組的背景執行緒喚醒設定視窗用的訊息；wParam 是模組編號。
pub const WM_APP_WAKE: u32 = WM_APP + 1;
/// 模組計時器的 id：`TIMER_BASE + 模組編號 * 16 + 計時器編號`。
pub const TIMER_BASE: usize = 0x1000;

struct Slot {
    module: Box<dyn Module>,
}

pub struct Preview {
    hwnd: HWND,
    slots: Vec<Slot>,
    /// 模組目前用的設定；不一樣了就重新套用。
    applied: Option<Config>,
}

struct Cx {
    hwnd: HWND,
    slot: usize,
    redraw: bool,
}

impl Context for Cx {
    fn request_redraw(&mut self) {
        self.redraw = true;
    }
    fn set_timer(&mut self, id: u8, ms: u32) -> bool {
        unsafe { SetTimer(Some(self.hwnd), TIMER_BASE + self.slot * 16 + id as usize, ms.max(1), None) != 0 }
    }
    fn kill_timer(&mut self, id: u8) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_BASE + self.slot * 16 + id as usize);
        }
    }
    fn waker(&self) -> Waker {
        Waker::new(self.hwnd, WM_APP_WAKE, self.slot)
    }
    fn show_activity(&mut self, _text: &str, _color: Color, _duration_ms: u32) {}
    fn set_badge(&mut self, _text: &str) {}
    fn show_rich_activity(&mut self, _duration_ms: u32, _placement: Placement) {}
}

/// 模組的設定，但關掉畫面以外的動作：Ovelo 本體已經在做，預覽再做一次就重複了。
fn quiet_table(cfg: &Config, id: &str) -> Table {
    let mut t = cfg.module_table(id);
    let off: &[&str] = match id {
        // 主動查用量會花額度
        "claude" => &["probe", "alerts"],
        // 時間到只由本體響
        "alarm" => &["sound"],
        // 不要跟本體搶著連線、暫停音樂或占住音訊通道
        "bluetooth" => &["auto_connect", "ear_detection", "low_latency"],
        _ => &[],
    };
    for key in off {
        t.set(key, Value::Bool(false));
    }
    // 外掛區塊：只看樣子，不真的啟動外掛程式
    if id.starts_with("widget-") {
        t.set("command", Value::Str(String::new()));
    }
    t
}

impl Preview {
    pub fn new(hwnd: HWND) -> Self {
        Preview { hwnd, slots: Vec::new(), applied: None }
    }

    fn dispatch(&mut self, i: usize, event: Event) -> bool {
        let Some(slot) = self.slots.get_mut(i) else { return false };
        let mut cx = Cx { hwnd: self.hwnd, slot: i, redraw: false };
        slot.module.event(event, &mut cx);
        cx.redraw
    }

    /// 建立模式裡用到、還沒建立的模組，套用設定並送 `Shown`。
    /// 設定改過（例如在「模組選項」頁）就重新套用到已經建立的模組。每次繪製都會呼叫，沒改時只比較一次。
    pub fn ensure(&mut self, cfg: &Config) {
        if self.applied.as_ref() == Some(cfg) {
            return;
        }
        for i in 0..self.slots.len() {
            let module = &mut self.slots[i].module;
            let table = quiet_table(cfg, module.id());
            let _ = module.configure(&table);
            self.dispatch(i, Event::Shown);
        }
        self.applied = Some(cfg.clone());
        for page in &cfg.pages {
            for id in &page.modules {
                if self.slots.iter().any(|s| s.module.id() == id) {
                    continue;
                }
                let Some(mut module) = modules::create(id) else { continue };
                let _ = module.configure(&quiet_table(cfg, id));
                self.slots.push(Slot { module });
                let i = self.slots.len() - 1;
                self.dispatch(i, Event::Shown);
            }
        }
    }

    /// 背景執行緒喚醒。回傳是否要重畫。
    pub fn wake(&mut self, i: usize) -> bool {
        self.dispatch(i, Event::Wake)
    }

    /// 模組計時器到期（主程式先確認 id ≥ TIMER_BASE）。回傳是否要重畫。
    pub fn timer(&mut self, id: usize) -> bool {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), id);
        }
        let n = id - TIMER_BASE;
        self.dispatch(n / 16, Event::Timer((n % 16) as u8))
    }

    /// 在 `area` 裡置中畫出第 `page` 個模式展開後的面板。
    pub fn draw(&mut self, c: &mut Canvas, cfg: &Config, page: usize, area: Rect) {
        let Some(p) = cfg.pages.get(page) else { return };
        let idx: Vec<usize> =
            p.modules.iter().filter_map(|id| self.slots.iter().position(|s| s.module.id() == id)).collect();
        let sizes: Vec<Size> = idx.iter().map(|&i| self.slots[i].module.size()).collect();
        let cap = &cfg.capsule;
        let geo = Geometry { width: cap.width as f32, top: 0.0 };
        let mon = windows::Win32::Foundation::RECT { left: 0, top: 0, right: 3840, bottom: 2160 };
        let mut l = Layout::compute(mon, 96, &sizes, false, Size::default(), geo);
        for (n, &i) in idx.iter().enumerate() {
            if self.slots[i].module.anchor_top() {
                l.anchor_top(n);
            }
            if self.slots[i].module.fill_card() {
                l.fill_card(n);
            }
        }
        let panel = Rect::new(l.expanded.left, 0.0, l.expanded.right - l.expanded.left, l.expanded.bottom);
        // 面板放不下就縮小（很少見：四個寬模組）
        let fit = (area.w / panel.w).min(area.h / panel.h).min(1.0);
        let ox = area.x + (area.w - panel.w * fit) / 2.0 - panel.x * fit;
        let oy = area.y + 8.0;
        let dc: &ID2D1DeviceContext = c.d2d();
        let res: &Resources = c.resources();
        let mut scratch = Vec::new();
        unsafe {
            let mut old = Matrix3x2::default();
            dc.GetTransform(&mut old);
            dc.SetTransform(&Matrix3x2 { M11: fit, M12: 0.0, M21: 0.0, M22: fit, M31: ox, M32: oy });
            let mut root = Canvas::new(dc, res, 0.0, 0.0, Size { w: 4000.0, h: 2000.0 }, &mut scratch);
            // 面板外框
            root.fill(panel, Color::Background, EXPANDED_RADIUS);
            if let Ok(border) = dc.CreateSolidColorBrush(&ovelo_api::rgb(cfg.theme.border), None) {
                let r = D2D_RECT_F { left: panel.x + 0.5, top: 0.5, right: panel.x + panel.w - 0.5, bottom: panel.h - 0.5 };
                let rr = D2D1_ROUNDED_RECT { rect: r, radiusX: EXPANDED_RADIUS, radiusY: EXPANDED_RADIUS };
                dc.DrawRoundedRectangle(&rr, &border, 1.0, None);
            }
            // 品牌列：點點、文字、齒輪
            if cap.dots
                && let Ok(brush) = dc.CreateSolidColorBrush(&ovelo_api::rgb(0), None)
            {
                let n = cfg.pages.len().clamp(1, crate::config::MAX_PAGES);
                for i in 0..n {
                    let d = l.dot_dip(i);
                    let mut rgba = ovelo_api::rgb(cfg.theme.readable(cfg.pages.get(i).and_then(|p| p.color).unwrap_or(cfg.theme.accent)));
                    if i != page {
                        rgba.a = 0.35;
                    }
                    brush.SetColor(&rgba);
                    let rect = D2D_RECT_F { left: d.x, top: d.y, right: d.x + d.w, bottom: d.y + d.h };
                    dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect, radiusX: DOT / 2.0, radiusY: DOT / 2.0 }, &brush);
                }
            }
            let mut time = String::new();
            if cap.clock {
                let hour12 = cfg.module_table("clock").bool("hour12").ok().flatten().unwrap_or(false);
                crate::clock::format(&GetLocalTime(), hour12, &mut time);
            }
            let label = if cap.clock { &time } else { &cap.label };
            if !label.is_empty() {
                root.text(label, l.collapsed_dip(), TextStyle::Label, Color::Text, Align::Center);
            }
            root.text("\u{E713}", l.gear_dip(), TextStyle::Icon, Color::TextDim, Align::Center);
            if sizes.is_empty() {
                root.text("這個模式還沒有模組：到「模式」頁把模組拖進來", l.content, TextStyle::Small, Color::TextDim, Align::Center);
            }
            // 和 Ovelo 本體一樣：先畫等高的卡片，模組畫在上面
            for &card in &l.cards {
                root.fill(card, Color::Surface, crate::layout::CARD_RADIUS);
            }
            for (n, &i) in idx.iter().enumerate() {
                let r = l.slots[n];
                self.slots[i].module.set_height(r.h);
                let mut mc = Canvas::new(dc, res, r.x, r.y, Size { w: r.w, h: r.h }, &mut scratch);
                self.slots[i].module.draw(&mut mc);
            }
            dc.SetTransform(&old);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_modules_do_not_act_on_their_own() {
        let root = ovelo_api::config::parse(
            "[module.alarm]\ntimes = [\"07:30\"]\nsound = true\n[module.bluetooth]\nauto_connect = true\nlow_battery = 30\n[module.claude]\nprobe = true\n[module.widget-a]\ntitle = \"A\"\ncommand = \"a.exe\"\n",
        )
        .unwrap();
        let cfg = crate::config::from_table(&root).0;
        let alarm = quiet_table(&cfg, "alarm");
        assert_eq!(alarm.bool("sound"), Ok(Some(false)));
        assert_eq!(alarm.str_array("times"), Ok(Some(vec!["07:30"])), "其他設定照舊");
        let bluetooth = quiet_table(&cfg, "bluetooth");
        assert_eq!((bluetooth.bool("auto_connect"), bluetooth.int("low_battery")), (Ok(Some(false)), Ok(Some(30))));
        assert_eq!(bluetooth.bool("low_latency"), Ok(Some(false)), "沒寫在設定檔裡的也要關");
        assert_eq!(quiet_table(&cfg, "claude").bool("probe"), Ok(Some(false)));
        let widget = quiet_table(&cfg, "widget-a");
        assert_eq!((widget.str("title"), widget.str("command")), (Ok(Some("A")), Ok(Some(""))));
    }
}
