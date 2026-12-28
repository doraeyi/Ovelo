//! 藍牙裝置模組：已配對裝置（耳機、滑鼠、鍵盤…不限廠牌）的連線狀態與電量，AirPods 另外顯示左右耳與充電盒。
//!
//! 效能重點（詳見 docs/decisions.md）：
//! - 連線狀態與電量都靠系統推送（DeviceWatcher），不輪詢；閒置時 0 喚醒。
//! - AirPods 的左右耳電量要聽 BLE 廣播，只在「Apple 耳機剛連上」（最多 10 秒，收到電量就停）
//!   與「面板展開中」（最多 30 秒，收起就停）才掃描。
//! - 開盒自動連線：只在 Apple 耳機已配對但沒連上時常駐開盒偵測，由藍牙堆疊過濾與節流，連上就停。
//! - 繪製時不配置記憶體：每列的文字在資料改變時寫好，`draw` 只畫。

#[doc(hidden)]
pub mod audio;
mod logic;
mod worker;

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::mpsc::Sender;

use logic::{Kind, Pods};
use ovelo_api::{
    Align, Canvas, Color, Context, Event, Image, Intro, Layer, Module, Placement, Rect, Size, Table, TextStyle,
};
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
/// 按了連線或中斷之後等多久。系統只在狀態「改變」時通知，連不上不會有任何事件，要自己到期。
const BUSY_MS: u32 = 20_000;
/// 上面那個期限的計時器（一次性，只在按了按鈕之後才有）。
const TIMER_BUSY: u8 = 0;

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
    /// 打開充電盒時自動連到這台電腦（會把耳機從 iPhone 搶過來）。
    auto_connect: bool,
    /// 目前開盒偵測在聽的型號（只在變化時送指令）。
    listening: Option<u16>,
    /// 低延遲模式：連著 Apple 耳機時開一條靜音串流，按播放馬上有聲（代價見 decisions.md，預設關）。
    low_latency: bool,
    /// 目前開著靜音串流的裝置。
    keeping: Option<GUID>,
    /// 入耳偵測：拿下耳機自動暫停、戴回去恢復（戴著時每分鐘約 50 ms CPU，預設關）。
    ear_detection: bool,
    /// 目前入耳偵測在聽的型號。
    ear_listening: Option<u16>,

    shared: Arc<Shared>,
    tx: Option<Sender<Cmd>>,
    visible: bool,
    rows: Vec<Row>,
    pods: Option<Pods>,
    /// 等 AirPods 電量出來才顯示「已連線」提示的裝置。
    pending_notice: Option<GUID>,
    msg: String,
    /// AirPods 連線時用卡片（大型即時活動）顯示；false 時用一行文字。
    card: bool,
    card_data: Card,
    /// 卡片的零件（盒蓋、耳機、電量填色），電量改變時跟著 card_data 更新。
    card_layers: [Layer; 2],
}

/// AirPods 卡片顯示多久。
const CARD_MS: u32 = 5000;

/// 卡片要畫的內容，事先寫好字串，`draw_activity` 不配置記憶體。
#[derive(Default)]
struct Card {
    title: String,
    /// 第二行：「已連線」「連線中…」，空字串就不畫。
    status: String,
    /// 左耳、右耳、充電盒。
    parts: [CardPart; 3],
}

#[derive(Default)]
struct CardPart {
    level: Option<u8>,
    /// 「80%」，不明時「--」。
    pct: String,
    charging: bool,
    low: bool,
}

/// 連著的排前面，再來是耳機、喇叭（只有它們有「連線」按鈕），其餘照名稱。
/// 面板只放得下 [`MAX_ROWS`] 個，配對很多裝置時，能操作的不能被滑鼠、鍵盤擠掉。
fn row_order(a: &Row, b: &Row) -> std::cmp::Ordering {
    let key = |r: &Row| (!r.connected, r.kind != Kind::Audio);
    key(a).cmp(&key(b)).then_with(|| a.name.cmp(&b.name))
}

impl Card {
    fn set(&mut self, name: &str, status: &str, p: &Pods, low: u8) {
        self.title.clear();
        self.title.push_str(name);
        self.status.clear();
        self.status.push_str(status);
        for (slot, part) in self.parts.iter_mut().zip([p.left, p.right, p.case]) {
            slot.level = part.level;
            slot.pct.clear();
            match part.level {
                Some(l) => {
                    let _ = write!(slot.pct, "{l}%");
                }
                None => slot.pct.push_str("--"),
            }
            slot.charging = part.charging;
            slot.low = !part.charging && part.level.is_some_and(|l| l <= low);
        }
    }
}

// ── 卡片版面（DIP，卡片大小為 RICH_ACTIVITY）──────────────
// 與 iPhone 相同：左邊一對耳機、右邊充電盒，兩者一直旋轉（sprite sheet，換格由 DComp 執行）；
// 下面各一個電量圓環與百分比（耳機取左右耳較低的那個）。底圖（draw_activity）畫標題與圓環。

/// AirPods Pro 旋轉圖：一圈 96 格，每列 12 格。由 scripts/make_airpods_sprite.py 產生，來源與授權見 assets/CREDITS.md。
static BUDS_PNG: &[u8] = include_bytes!("../assets/pro_buds.png");
static CASE_PNG: &[u8] = include_bytes!("../assets/pro_case.png");
const SPIN_FRAMES: u16 = 96;
const SPIN_COLS: u16 = 12;
/// 一圈 4 秒。
const SPIN_FPS: f32 = 24.0;
const BUDS_W: f32 = 104.0;
const BUDS_H: f32 = 90.0;
const CASE_W: f32 = 104.0;
const CASE_H: f32 = 80.0;
const COL_X: [f32; 2] = [92.0, 248.0];
const SPRITE_BOTTOM: f32 = 126.0;
const RING_Y: f32 = 140.0;
const RING_R: f32 = 10.0;

/// 耳機與充電盒各一個圓環：比例、顏色、⚡ 與百分比。
fn draw_ring(c: &mut Canvas, cx: f32, level: Option<u8>, charging: bool, low: bool, pct: &str) {
    let frac = level.map_or(0.0, |l| l as f32 / 100.0);
    let color = if low { Color::Danger } else { Color::Accent };
    c.ring((cx, RING_Y), RING_R, 2.5, frac, color, Color::Surface);
    if charging {
        c.text("⚡\u{FE0E}", Rect::new(cx - 8.0, RING_Y - 9.0, 16.0, 18.0), TextStyle::Small, color, Align::Center);
    }
    let fg = if level.is_some() { Color::Text } else { Color::TextDim };
    c.text(pct, Rect::new(cx - 30.0, RING_Y + RING_R + 2.0, 60.0, 18.0), TextStyle::Small, fg, Align::Center);
}

/// 零件：耳機與充電盒的旋轉動畫。
fn card_layers() -> [Layer; 2] {
    let spin = Intro::Frames { count: SPIN_FRAMES, cols: SPIN_COLS, fps: SPIN_FPS, delay: 0.0, looping: true };
    [
        Layer { rect: Rect::new(COL_X[0] - BUDS_W / 2.0, SPRITE_BOTTOM - BUDS_H, BUDS_W, BUDS_H), intro: spin },
        Layer { rect: Rect::new(COL_X[1] - CASE_W / 2.0, SPRITE_BOTTOM - CASE_H, CASE_W, CASE_H), intro: spin },
    ]
}

/// 用 WIC 把內嵌的 PNG 解成 premultiplied BGRA。只在卡片要畫時呼叫，畫完就丟（不常駐約 2.7 MB）。
fn decode_sprite(png: &[u8]) -> Option<Image> {
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory, IWICPalette,
        WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
    };
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = wic.CreateStream().ok()?;
        stream.InitializeFromMemory(png).ok()?;
        let decoder = wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let conv = wic.CreateFormatConverter().ok()?;
        conv.Initialize(
            &frame,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None::<&IWICPalette>,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
        .ok()?;
        let (mut w, mut h) = (0, 0);
        conv.GetSize(&mut w, &mut h).ok()?;
        let mut px = vec![0u8; (w * h * 4) as usize];
        conv.CopyPixels(std::ptr::null(), w * 4, &mut px).ok()?;
        Image::from_bgra(w, h, px)
    }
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
            auto_connect: true,
            listening: None,
            low_latency: false,
            keeping: None,
            ear_detection: false,
            ear_listening: None,
            shared: Arc::new(Shared::default()),
            tx: None,
            visible: false,
            rows: Vec::new(),
            pods: None,
            pending_notice: None,
            msg: String::with_capacity(96),
            card: true,
            card_data: Card::default(),
            card_layers: card_layers(),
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
        let Ok(mut st) = self.shared.state.lock() else {
            return;
        };
        let scan_ended = std::mem::take(&mut st.scan_ended);
        let failed = st.connect_failed.take();
        let lid = st.lid_opened.take();
        let ear = st.ear.take();
        if std::mem::take(&mut st.keep_alive_failed) {
            // 端點還沒準備好：下次狀態更新（電量、連線事件）再試
            self.keeping = None;
        }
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
        rows.sort_by(row_order);

        let mut scan: Option<u16> = None;
        for r in &mut rows {
            let Some(old) = self.rows.iter().find(|o| o.id == r.id) else {
                continue;
            };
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
                match pods {
                    // 有左右耳電量：用卡片（左耳、右耳、充電盒三個電量環）
                    Some(p) if self.notify && self.card => {
                        self.card_data.set(&r.name, "已連線", &p, self.low_battery);
                        cx.show_rich_activity(CARD_MS, Placement::BottomRight);
                    }
                    _ => {
                        logic::activity(&mut self.msg, &r.name, "已連線", r.battery, pods.as_ref());
                        self.notice(cx, Color::Accent);
                    }
                }
            }
            if !self.visible {
                self.send(Cmd::StopScan);
            }
        }
        if let Some(model) = scan {
            self.send(Cmd::Scan { model, ms: SCAN_ON_CONNECT_MS });
        }

        // 開盒：自己那副還沒連上就連過來；連上之後照原本流程跳出電量卡片
        // 開盒：馬上用廣播裡的電量跳出卡片；還沒連上就順便連過來（連上後卡片會換成「已連線」重畫一次）
        if let Some(p) = lid
            && let Some(i) = self.rows.iter().position(|r| r.model == Some(p.model))
        {
            let (connected, container) = (self.rows[i].connected, self.rows[i].container);
            let connect = !connected && self.auto_connect;
            if self.notify && self.card {
                let status = if connected {
                    ""
                } else if connect {
                    "連線中…"
                } else {
                    "未連線"
                };
                self.card_data.set(&self.rows[i].name, status, &p, self.low_battery);
                cx.show_rich_activity(CARD_MS, Placement::BottomRight);
            }
            if connect {
                // 背景自動連線不標「連線中…」：沒被接受（耳機被別台佔著、又收回盒子）時沒有事件能把標記清掉
                self.send(Cmd::Connect { container, connect: true });
            }
        }
        self.update_listen();
        self.update_keep_alive();
        self.update_ear();
        if let Some(worn) = ear
            && self.ear_listening.is_some()
        {
            self.send(Cmd::EarMedia(worn));
        }
        self.write_status();
        cx.request_redraw();
    }

    /// 有已配對的 Apple 耳機、且要自動連線或開盒卡片時開著開盒偵測。
    /// 連著時耳機戴在耳上也會廣播，但同一位址被藍牙堆疊節流成每 60 秒最多一次，代價很小（見 decisions.md）。
    fn update_listen(&mut self) {
        let want = if self.airpods && (self.auto_connect || self.notify && self.card) {
            self.rows.iter().find_map(|r| r.model)
        } else {
            None
        };
        if want != self.listening {
            self.listening = want;
            self.send(Cmd::Listen(want));
        }
    }

    /// 入耳偵測只在 Apple 耳機連著、且開了設定時聽廣播。
    fn update_ear(&mut self) {
        let want = if self.ear_detection && self.airpods { self.connected_apple().map(|(_, m)| m) } else { None };
        if want != self.ear_listening {
            self.ear_listening = want;
            self.send(Cmd::Ear(want));
        }
    }

    fn update_keep_alive(&mut self) {
        let want = if self.low_latency { self.connected_apple().map(|(c, _)| c) } else { None };
        if want != self.keeping {
            self.keeping = want;
            self.send(Cmd::KeepAlive(want));
        }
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
        let Some(r) = self.rows.get_mut(i) else {
            return;
        };
        // 只有音訊裝置能從 Ovelo 連線／中斷（見 audio.rs）
        // 連線中再按一次就重送：上一次可能沒被接受（例如耳機當時正被 iPhone 佔著），不能讓「連線中…」卡住按鈕
        if r.kind != Kind::Audio || (r.busy && r.connected) {
            return;
        }
        r.busy = true;
        let (container, connect) = (r.container, !r.connected);
        self.send(Cmd::Connect { container, connect });
        cx.set_timer(TIMER_BUSY, BUSY_MS);
        self.write_status();
        cx.request_redraw();
    }

    /// 等太久了：收掉「連線中…」並告訴使用者。面板固定著或放在儀表板上時，不會有重新打開面板的機會來清它。
    fn give_up(&mut self, cx: &mut dyn Context) {
        let Some(r) = self.rows.iter().find(|r| r.busy) else { return };
        let what = if r.connected { "沒有中斷" } else { "連不上，請確認已開機並在附近" };
        logic::activity(&mut self.msg, &r.name, what, None, None);
        self.notice(cx, Color::Danger);
        self.rows.iter_mut().for_each(|r| r.busy = false);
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
        let card = table.bool("card")?.unwrap_or(true);
        let auto_connect = table.bool("auto_connect")?.unwrap_or(true);
        let low_latency = table.bool("low_latency")?.unwrap_or(false);
        let ear_detection = table.bool("ear_detection")?.unwrap_or(false);
        self.low_battery = low as u8;
        self.airpods = airpods;
        self.rssi_min = rssi as i32;
        self.notify = notify;
        self.card = card;
        self.auto_connect = auto_connect;
        self.low_latency = low_latency;
        self.ear_detection = ear_detection;
        self.update_keep_alive();
        self.update_ear();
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
                // 上次按的「連線中…」若一直沒結果（沒有事件會清它），重新打開面板時清掉
                if self.rows.iter().any(|r| r.busy) {
                    self.rows.iter_mut().for_each(|r| r.busy = false);
                    self.write_status();
                    cx.request_redraw();
                }
                self.scan_for_panel();
            }
            Event::Wake => self.update(cx),
            Event::Click { x, y } => self.click(x, y, cx),
            Event::Timer(TIMER_BUSY) => self.give_up(cx),
            Event::Wheel { .. } => {}
            _ => {}
        }
    }

    /// `demo_card = true`：用假資料跳出電量卡片（測試卡片外觀與動畫，不必真的開盒）。
    fn receive(&mut self, data: &Table, cx: &mut dyn Context) {
        if data.bool("demo_card") == Ok(Some(true)) {
            let part = |level, charging| logic::Part { level: Some(level), charging };
            let p = logic::Pods { model: 0x2014, left: part(80, false), right: part(75, false), case: part(40, true) };
            self.card_data.set("AirPods Pro（示範）", "", &p, self.low_battery);
            cx.show_rich_activity(CARD_MS, Placement::BottomRight);
        }
    }

    fn draw_activity(&mut self, c: &mut Canvas) {
        let Size { w, .. } = c.size();
        let card = &self.card_data;
        // 上方 34 DIP 是收合膠囊原本的位置：放標題；狀態放在下一行
        c.text(&card.title, Rect::new(16.0, 4.0, w - 32.0, 30.0), TextStyle::Title, Color::Text, Align::Center);
        if !card.status.is_empty() {
            c.text(
                &card.status,
                Rect::new(16.0, 32.0, w - 32.0, 16.0),
                TextStyle::Small,
                Color::TextDim,
                Align::Center,
            );
        }
        // 耳機：左右耳較低的那個（只知道一邊就用那邊），任一邊充電就標 ⚡
        let [l, r, case] = &card.parts;
        let buds = match (l.level, r.level) {
            (Some(a), Some(b)) if a <= b => l,
            (Some(_), Some(_)) | (None, Some(_)) => r,
            _ => l,
        };
        draw_ring(c, COL_X[0], buds.level, l.charging || r.charging, buds.low, &buds.pct);
        draw_ring(c, COL_X[1], case.level, case.charging, case.low, &case.pct);
    }

    fn activity_layers(&self) -> &[Layer] {
        &self.card_layers
    }

    fn draw_activity_layer(&mut self, index: usize, c: &mut Canvas) {
        let png = if index == 0 { BUDS_PNG } else { CASE_PNG };
        // 解碼後畫進 surface 就丟掉，不常駐像素
        if let Some(mut img) = decode_sprite(png) {
            let Size { w, h } = c.size();
            c.image(&mut img, Rect::new(0.0, 0.0, w, h), 0.0);
        }
    }

    fn tooltip(&self, x: f32, y: f32) -> Option<&str> {
        let r = self.rows.get(row_at(y)?)?;
        if x < WIDTH - PAD - BTN_W - 8.0 || r.kind != Kind::Audio {
            return None;
        }
        Some(if r.connected { "中斷連線" } else { "連線" })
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
        assert!(
            m.configure(&section("[module.bluetooth]\nlow_battery = 15\nairpods = false\nrssi_min = -60\n")).is_ok()
        );
        assert_eq!((m.low_battery, m.airpods, m.rssi_min), (15, false, -60));
        assert!(m.configure(&section("[module.bluetooth]\nlow_battery = \"x\"\n")).is_err());
        assert!(m.configure(&section("[module.bluetooth]\nrssi_min = -10\n")).is_err());
        assert_eq!(m.low_battery, 15, "錯誤時保留原本的設定");
    }

    #[test]
    fn card_text() {
        let mut card = Card::default();
        let p = Pods {
            model: 0x2024,
            left: logic::Part { level: Some(80), charging: false },
            right: logic::Part { level: Some(10), charging: false },
            case: logic::Part { level: None, charging: true },
        };
        card.set("AirPods Pro", "已連線", &p, 20);
        assert_eq!((card.title.as_str(), card.status.as_str()), ("AirPods Pro", "已連線"));
        assert_eq!((card.parts[0].pct.as_str(), card.parts[0].low), ("80%", false));
        assert!(card.parts[1].low, "10% 低於門檻");
        assert_eq!((card.parts[2].pct.as_str(), card.parts[2].charging), ("--", true));
    }

    struct Cx {
        timer: Option<(u8, u32)>,
        said: Vec<String>,
    }

    impl Context for Cx {
        fn request_redraw(&mut self) {}
        fn set_timer(&mut self, id: u8, ms: u32) -> bool {
            self.timer = Some((id, ms));
            true
        }
        fn kill_timer(&mut self, _: u8) {}
        fn waker(&self) -> ovelo_api::Waker {
            ovelo_api::Waker::new(Default::default(), 0, 0)
        }
        fn show_activity(&mut self, text: &str, _: Color, _: u32) {
            self.said.push(text.to_owned());
        }
        fn set_badge(&mut self, _: &str) {}
        fn show_rich_activity(&mut self, _: u32, _: Placement) {}
    }

    #[test]
    fn connecting_gives_up_after_a_while() {
        let mut m = Bluetooth::new();
        let mut cx = Cx { timer: None, said: Vec::new() };
        let row = |name: &str| Row {
            id: HSTRING::from(name),
            name: name.to_owned(),
            container: GUID::zeroed(),
            connected: false,
            kind: Kind::Audio,
            battery: None,
            model: None,
            status: String::new(),
            busy: false,
        };
        m.rows = vec![row("耳機"), row("喇叭")];
        m.event(Event::Click { x: WIDTH - PAD - 5.0, y: PAD + 5.0 }, &mut cx);
        assert_eq!((m.rows[0].status.as_str(), cx.timer), ("連線中…", Some((TIMER_BUSY, BUSY_MS))));
        m.event(Event::Timer(TIMER_BUSY), &mut cx);
        assert_eq!(m.rows[0].status, "未連線", "按鈕恢復，可以再按");
        assert!(!m.rows[0].busy && cx.said.len() == 1 && cx.said[0].starts_with("耳機 連不上"));
        // 期限到之前已經連上：什麼都不說
        m.event(Event::Timer(TIMER_BUSY), &mut cx);
        assert_eq!(cx.said.len(), 1);
    }

    #[test]
    fn row_hit_test() {
        assert_eq!(row_at(PAD + 1.0), Some(0));
        assert_eq!(row_at(PAD + ROW_H * 3.5), Some(3));
        assert_eq!(row_at(2.0), None);
        assert_eq!(row_at(HEIGHT - 1.0), None);
    }

    #[test]
    fn devices_you_can_connect_are_not_pushed_out_by_mice_and_keyboards() {
        let row = |name: &str, connected, kind| Row {
            id: Default::default(),
            name: name.into(),
            container: Default::default(),
            connected,
            kind,
            battery: None,
            model: None,
            status: String::new(),
            busy: false,
        };
        let mut rows = [
            row("A 鍵盤", false, Kind::Keyboard),
            row("B 滑鼠", true, Kind::Mouse),
            row("C 手機", false, Kind::Phone),
            row("Y 喇叭", false, Kind::Audio),
            row("X 耳機", false, Kind::Audio),
            row("Z 耳機", true, Kind::Audio),
        ];
        rows.sort_by(row_order);
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Z 耳機", "B 滑鼠", "X 耳機", "Y 喇叭", "A 鍵盤", "C 手機"]);
    }
}
