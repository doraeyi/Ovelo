//! 核心設定：讀取 `%APPDATA%\Ovelo\config.toml`、驗證、監看變更。
//!
//! 監看用 ReadDirectoryChangesW：背景執行緒阻塞在核心裡等通知，沒有變更時完全不佔 CPU。

use std::path::{Path, PathBuf};

use ovelo_api::config::parse;
use ovelo_api::{Table, Theme};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_FILE_NAME,
    FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING, ReadDirectoryChangesW,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::PCWSTR;

const FILE_NAME: &str = "config.toml";

/// 第一次啟動時寫出的預設設定檔。每個選項都附說明，讓使用者打開就知道能改什麼。
pub const DEFAULT_CONFIG: &str = r##"# Ovelo 設定檔
# 存檔後會自動套用，不需要重新啟動。寫錯時 Ovelo 會沿用上一次正確的設定，並在面板下方顯示哪一行有問題。

[general]
# 滑鼠停在膠囊上多久才展開（毫秒）。太短容易誤觸，太長會覺得遲鈍。
hover_delay_ms = 120
# 滑鼠離開多久才收合（毫秒）。
leave_delay_ms = 220
# 有程式全螢幕（看影片、玩遊戲、簡報）時完全隱藏膠囊，期間的通知延到離開全螢幕後一次告訴你。
hide_in_fullscreen = true
# 全域快捷鍵：按一下展開並固定面板，再按一下收合。例如 "Ctrl+Alt+O"、"Win+Shift+Space"、"Alt+`"；"" 不用快捷鍵。
hotkey = "Ctrl+Alt+O"

[capsule]
# 收合時膠囊的樣子。也可以在設定視窗（系統匣「設定…」）的「瀏海」頁調整。
label = "Ovelo"     # 膠囊中間的文字；空字串 "" 就只留點點
dots = true         # 有多個模式時，左邊顯示模式點點（可以點來切換）
width = 188         # 收合時的寬度（160–300）
top = 8             # 離螢幕上緣的距離（0–24）
monitor = 0         # 顯示在哪個螢幕：0 = 主螢幕，1、2… = 由左到右第幾個螢幕
now_playing = false # 收合時顯示正在播放的歌名（需要音樂模組；沒在播放時顯示時間或上面的文字）
clock = false       # 收合時顯示時間，取代上面的文字；12 小時制跟著下面 [module.clock] 的 hour12（不寫上午／下午）。開著時每分鐘更新一次，全螢幕時停止

[dashboard]
# 副螢幕儀表板：把一個模式的模組放大鋪滿另一個螢幕（例如 Corsair Xeneon Edge 這類長條觸控螢幕），一直顯示、可以用手點。
# 開著時那些模組會一直「看得到」，所以會照常更新（例如音樂進度條），比只用膠囊多用一些 CPU 與記憶體。
enabled = false
monitor = 2         # 放在哪個螢幕：1、2… = 由左到右第幾個螢幕（和 [capsule] monitor 同樣的編號）；螢幕不在時不顯示
mode = ""           # 顯示哪個模式（[page.<名稱>] 的名稱）；"" = 第一個模式

[appearance]
# 顏色格式："#RRGGBB" 或 "#RGB"，一定要加雙引號。底色比文字亮（淺色主題）時，強調色、警示色和模式顏色會自動調暗，才看得清楚。
accent = "#34D399"      # 強調色（狀態燈、重點數字）
background = "#0E0E12"  # 膠囊與面板底色
surface = "#1C1C22"     # 卡片、按鈕底色
text = "#F4F4F6"        # 主要文字
text_dim = "#9A9AA6"    # 次要文字
border = "#34343E"      # 膠囊外圈細邊框，深色桌布上靠它辨識；設成和 background 一樣就等於關閉

[modules]
# 展開面板要顯示哪些模組，依順序由左到右排列。
# 目前可用：clock（時鐘）、media（音樂控制與音量）、lyrics（同步歌詞，會連到 lrclib.net）、claude（Claude 用量，需搭配 Claude Code 設定，見 docs/claude-code.md）、apps（程式切換，可以把工作列設成自動隱藏）、
# notifications（通知列：Windows 各程式的通知，展開面板時讀取，可清除）、
# ime（輸入法中／英：收合膠囊右側顯示「中」「英」，切換程式或輸入框時更新；同一程式內按 Shift 要等下次切換才更新）、
# clipboard（剪貼簿歷史）、shelf（檔案置物架）、resume（回到剛才：被打斷後一點就回到原本的視窗）、
# memo（備忘錄）、outlook（Outlook 會議，傳統版 Outlook）、timer（倒數計時器）、alarm（鬧鐘）、
# privacy（隱私指示燈：麥克風、鏡頭使用中）、bluetooth（藍牙裝置與電量）
enabled = ["clock", "media"]

# 頁面（選用）：把模組分成幾頁，膠囊左邊會出現對應顏色的點點，點一下切換頁面。
# 有寫 [page.xxx] 時以頁面為準，上面的 enabled 不再使用；最多 4 頁，依檔案中的順序排列。
# 也可以在設定視窗（系統匣「設定…」或面板右上角的齒輪）新增、編輯模式，拖曳模組排列；存回時只改 [page.*] 區段，其他註解保留。
# [page.work]
# color = "#34D399"                  # 點點顏色，省略時用強調色
# modules = ["clock", "notifications"]
# [page.music]
# color = "#60A5FA"
# modules = ["media", "bluetooth"]

# 外掛區塊（選用）：任何程式每印一行 JSON 就更新一個區塊，把 "widget-<名稱>" 放進模式就會出現。說明見 docs/plugins.md。
# [module.widget-sysinfo]
# title = "系統"
# icon = "\uE7F4"
# command = 'pythonw D:\Ovelo\scripts\plugins\sysinfo.py'   # 有反斜線的路徑用單引號

[module.clock]
hour12 = false      # true：12 小時制（下午 3:05）；false：24 小時制（15:05）
show_date = true    # 是否顯示日期與星期

[module.media]
announce = true     # 換歌時用即時活動顯示「♪ 曲名 – 歌手」
show_volume = true  # 在音樂卡片底部顯示系統音量條：點音量條或在上面滾滾輪調整音量、點喇叭切換靜音

[module.lyrics]
# 歌詞模組預設沒有啟用：把 "lyrics" 加進上面的模組清單（或在設定視窗拖進模式）才會出現。
# 啟用後，面板展開時會用歌手、歌名、專輯與長度向 LRCLIB（https://lrclib.net）查同步歌詞；沒加進面板就完全不連網。
show_next = true    # 在目前這行下面顯示下一行歌詞
# 影片背景：面板展開、正在播放時，擷取播放器視窗（例如播 YouTube 的 Chrome）的畫面放在歌詞後面；視窗最小化或找不到時改用封面。
# 擷取期間會用到顯示卡、多用一些記憶體；收合、暫停或全螢幕時立刻停止。
video = false

[module.claude]
alerts = true       # 5 小時用量達 80%、95%，每週用量達 90% 時用即時活動提醒
# 主動查詢用量：執行 claude -p 送一則極短的 Haiku 訊息讀取用量（Claude 桌面 App 不會執行 status line 時需要）。
# 每次約消耗 0.0014 美元的額度；最多 10 分鐘一次，只在展開面板或 Claude 剛回應完、而且 5 小時週期進行中才查。
# 需要先在終端機執行 claude /login。
probe = false
# claude_path = 'C:\path\to\claude.exe'   # 通常不用填，會自動找 Claude 桌面 App 內建或 PATH 上的 claude.exe

[module.ime]
badge = true        # 在收合膠囊右側顯示「中」「英」

[module.apps]
show_titles = true  # 圖示下方顯示視窗標題；false 只顯示圖示。點圖示切過去，點目前在最前面的程式則最小化

[module.notifications]
rows = 4            # 面板至少顯示幾則（1–6），旁邊的模組比較高時會多顯示幾則；更多的用滾輪捲動
announce = true     # 外部程式用 send 送給 notifications 的通知，同時用即時活動顯示
line = true         # LINE 電腦版跳出新訊息時，用即時活動提示「LINE 有新訊息」並放進清單（LINE 不提供內容，看不到誰傳了什麼）
# 注意：Windows 不讓未打包的程式即時收到其他 App 的新通知，所以只在展開面板時讀取（面板開著或放在副螢幕儀表板上時每 30 秒重讀一次），不會有即時活動提示。

[module.memo]
rows = 4            # 面板至少顯示幾項（2–8），旁邊的模組比較高時會多顯示幾項；更多的用滾輪捲動
# 內容存在同一個資料夾的 memo.txt，一行一項（- [ ] 未完成、- [x] 完成），可以直接用記事本改。
# 新增一項：ovelo-cli memo "買牛奶"

[module.clipboard]
rows = 5            # 面板至少顯示幾則（2–8），旁邊的模組比較高時會多顯示幾則；更多的用滾輪捲動
persist = false     # true：把剪貼簿歷史加密（Windows DPAPI，只有你的帳號能解開）存到磁碟，重新啟動後還在；false：只放記憶體，結束就消失，並刪除之前存的檔案
# 記錄最近 30 則文字（另外最多釘選 10 則），超過 64 KB 的不記錄；密碼管理員這類標示「不要記錄」的內容一律略過。沒放進任何模式就不監聽剪貼簿。

[module.shelf]
rows = 4            # 面板至少顯示幾個（2–6），旁邊的模組比較高時會多顯示幾個；更多的用滾輪捲動
# 從檔案總管把檔案或資料夾拖到膠囊上就暫存（最多 50 個），點一下開啟，也可以拖到其他程式。只記住位置，不搬移、不複製、不刪除原檔；結束 Ovelo 就清空。

[module.resume]
cue = true          # 剛關掉一個視窗（例如通話結束）、或鎖定 3 分鐘以上回來時，如果主要在做的事不在眼前，膠囊顯示「回到 報告.docx・12 分鐘前」，點一下就回去
rows = 4            # 面板至少列出最近離開的幾個視窗（2–6），旁邊的模組比較高時會多顯示幾個；更多的用滾輪捲動，點一下切過去
# 看了 5 分鐘以上、離開 3 分鐘以上才會提醒，同一次離開只提醒一次；平常切換視窗不會提醒。只記視窗標題與時間，放在記憶體，結束就消失。

[module.outlook]
rows = 3            # 至少顯示今天接下來的幾個會議（1–5），旁邊的模組比較高時會多顯示幾個；更多的用滾輪捲動
# 只支援傳統版 Outlook，而且要開著（不會替你啟動 Outlook）；新版 Outlook 沒有可以讀取的介面。

[module.timer]
announce = true     # 時間到時用停留型即時活動提醒（展開面板看過才收起）
sound = true        # 時間到時播放系統的「鬧鐘」音效
# 計時中收合膠囊右側顯示結束的時刻（例如 ⏱15:30）；和隱私指示燈共用同一個位置，麥克風／鏡頭使用中的紅色圖示優先。

[module.alarm]
times = []          # 每天響的時間，最多 4 個，例如 ["07:30", "13:00"]；只要放在任何一個模式裡，收合時也會響
sound = true        # 響的時候播放系統的「鬧鐘」音效（控制台的音效配置可以換）

[module.privacy]
badge = true        # 有程式在用麥克風或鏡頭時，收合膠囊右側亮紅色的麥克風／鏡頭圖示（只要放在任何一個模式裡就會運作）
announce = true     # 開始使用的那一刻用即時活動顯示是哪個程式

[module.bluetooth]
low_battery = 20    # 電量（%）跌到這個值以下時用即時活動提示；連線、中斷也會提示
notify = true       # false：不顯示連線／中斷／電量低的即時活動
card = true         # AirPods 連線時用卡片顯示左耳、右耳、充電盒電量；false 用一行文字
auto_connect = true # 打開 AirPods 充電盒時自動連到這台電腦（會從 iPhone 搶過來）；false 只在面板按「連線」
ear_detection = false # 入耳偵測：拿下 AirPods 自動暫停、戴回去恢復（戴著時每分鐘約 50 ms CPU）
low_latency = false # 低延遲：連著 AirPods 時保持音訊通道開著，按播放馬上有聲（系統混音每分鐘約多 0.8 秒 CPU、耳機較耗電）
airpods = true      # AirPods 等 Apple 耳機另外顯示左耳、右耳、充電盒電量（剛連上與面板展開時短暫掃描 BLE 廣播）
rssi_min = -70      # 只採用訊號強於這個值（dBm）的 AirPods 廣播，避免讀到附近別人的；讀不到時可調低到 -80
"##;

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub hover_delay_ms: u32,
    pub leave_delay_ms: u32,
    pub hide_in_fullscreen: bool,
    /// 全域快捷鍵的文字（見 hotkey.rs），空字串＝不用。
    pub hotkey: String,
    pub capsule: Capsule,
    pub dashboard: Dashboard,
    pub theme: Theme,
    /// 所有要建立的模組（有頁面時是各頁模組的聯集，依第一次出現的順序）。
    pub enabled: Vec<String>,
    /// 頁面。沒寫 `[page.*]` 時只有一頁，內容就是 `enabled`。
    pub pages: Vec<Page>,
    /// `[module]` 區段，底下是各模組的 `[module.<id>]`。
    pub modules: Table,
}

/// `[capsule]`：收合時膠囊的樣子。
#[derive(Clone, Debug, PartialEq)]
pub struct Capsule {
    /// 膠囊中間的文字；空字串就不顯示。
    pub label: String,
    /// 有多個模式時顯示模式點點。
    pub dots: bool,
    /// 收合時的寬度（DIP）。
    pub width: u32,
    /// 離螢幕上緣的距離（DIP）。
    pub top: u32,
    /// 顯示在哪個螢幕：0 = 主螢幕，1、2… = 由左到右第幾個（見 monitors.rs）。
    pub monitor: u32,
    /// 收合時顯示模組提供的一行文字（音樂模組的歌名），取代 `label`。
    pub now_playing: bool,
    /// 收合時顯示時間，取代 `label`（歌名優先）。每分鐘喚醒一次，所以預設關閉。
    pub clock: bool,
}

impl Default for Capsule {
    fn default() -> Self {
        Capsule { label: "Ovelo".to_owned(), dots: true, width: 188, top: 8, monitor: 0, now_playing: false, clock: false }
    }
}

/// `[dashboard]`：副螢幕儀表板（見 dashboard.rs）。
#[derive(Clone, Debug, PartialEq)]
pub struct Dashboard {
    pub enabled: bool,
    /// 第幾個螢幕（1、2…，同 `Capsule::monitor` 的編號；不接受 0，儀表板不放主螢幕的預設位置）。
    pub monitor: u32,
    /// 顯示哪個模式（`[page.<name>]`）；空字串＝第一個。
    pub mode: String,
}

impl Default for Dashboard {
    fn default() -> Self {
        Dashboard { enabled: false, monitor: 2, mode: String::new() }
    }
}

pub const DASHBOARD_MONITOR: (u32, u32) = (1, 9);

/// 收合寬度與上緣距離的範圍。寬度上限比即時活動的寬度（340）小，活動時膠囊才會變寬。
pub const CAPSULE_WIDTH: (u32, u32) = (160, 300);
pub const CAPSULE_TOP: (u32, u32) = (0, 24);
/// 最多選到第幾個螢幕。
pub const CAPSULE_MONITOR: (u32, u32) = (0, 9);

/// 一個頁面：膠囊上的一個點點。
#[derive(Clone, Debug, PartialEq)]
pub struct Page {
    /// 設定檔裡的名稱（`[page.<name>]`）；None 代表沒寫頁面、由 `[modules] enabled` 組成的那一頁。
    pub name: Option<String>,
    /// 顯示用的名稱（`name = "工作"`），可以是中文；設定視窗用。區段名稱只用英數字當代號。
    pub label: Option<String>,
    /// 點點顏色（0xRRGGBB）；None 用主題的強調色。
    pub color: Option<u32>,
    pub modules: Vec<String>,
}

/// 頁面上限：點點排在膠囊左側、品牌名之前，放得下 4 個。
pub const MAX_PAGES: usize = 4;

/// 每個模式最多幾個模組：展開面板一次最多 3–4 個區塊（CLAUDE.md 第 7 節）。
pub const MAX_MODULES: usize = 4;

impl Default for Config {
    fn default() -> Self {
        Config {
            hover_delay_ms: 120,
            leave_delay_ms: 220,
            hide_in_fullscreen: true,
            hotkey: "Ctrl+Alt+O".to_owned(),
            capsule: Capsule::default(),
            dashboard: Dashboard::default(),
            theme: Theme::default(),
            enabled: vec!["clock".to_owned(), "media".to_owned()],
            pages: vec![Page { name: None, label: None, color: None, modules: vec!["clock".to_owned(), "media".to_owned()] }],
            modules: Table::new("module"),
        }
    }
}

impl Config {
    /// 儀表板要顯示的模組；沒開儀表板時為 None。
    pub fn dashboard_modules(&self) -> Option<&[String]> {
        if !self.dashboard.enabled {
            return None;
        }
        let d = &self.dashboard.mode;
        let page = self.pages.iter().find(|p| !d.is_empty() && p.name.as_deref() == Some(d.as_str())).or(self.pages.first())?;
        Some(&page.modules)
    }

    pub fn module_table(&self, id: &str) -> Table {
        self.modules.table(id).cloned().unwrap_or_else(|| Table::new(&format!("module.{id}")))
    }
}

pub fn dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map_or_else(std::env::temp_dir, PathBuf::from);
    base.join("Ovelo")
}

pub fn path() -> PathBuf {
    dir().join(FILE_NAME)
}

/// 設定檔不存在時寫出預設檔。失敗（例如沒有寫入權限）不影響執行，只是使用預設值。
pub fn ensure_exists() {
    let p = path();
    if !p.exists() {
        let _ = std::fs::create_dir_all(dir());
        let _ = std::fs::write(&p, DEFAULT_CONFIG);
    }
}

/// 設定檔的內容；沒有檔案時為 None。錯誤訊息要讓使用者知道怎麼修。
pub fn read(path: &Path) -> Result<Option<String>, String> {
    use std::io::ErrorKind;
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        // 舊版記事本的 ANSI、或存成 UTF-16；系統給的說明是英文，也看不出怎麼修
        Err(e) if e.kind() == ErrorKind::InvalidData => {
            Err("設定檔不是 UTF-8。請用記事本另存新檔，編碼選 UTF-8".into())
        }
        Err(e) => Err(format!("讀不到設定檔：{}", why(&e))),
    }
}

/// 檔案讀寫失敗的原因。最常見的兩種寫成白話，其他用系統的說明。
pub fn why(e: &std::io::Error) -> String {
    // winerror.h：ERROR_ACCESS_DENIED、ERROR_SHARING_VIOLATION
    match e.raw_os_error() {
        Some(5) => "沒有權限，檔案可能是唯讀的或正被別的程式使用".into(),
        Some(32) => "正被別的程式使用，請稍後再試".into(),
        _ => e.to_string(),
    }
}

/// 讀取並驗證設定檔。
/// - 語法錯誤：回傳 `Err`，呼叫端應沿用舊設定。
/// - 個別欄位錯誤：該欄位用預設值，錯誤訊息放在回傳的 Vec 裡。
pub fn load(path: &Path) -> Result<(Config, Vec<String>), String> {
    let Some(src) = read(path)? else {
        return Ok((Config::default(), Vec::new()));
    };
    let root = parse(&src).map_err(|e| format!("設定檔{e}"))?;
    Ok(from_table(&root))
}

pub(crate) fn from_table(root: &Table) -> (Config, Vec<String>) {
    let mut cfg = Config::default();
    let mut errors = Vec::new();
    let empty = Table::new("");

    let general = root.table("general").unwrap_or(&empty);
    let delay = |key: &str, slot: &mut u32, errors: &mut Vec<String>| match general.int(key) {
        Ok(None) => {}
        Ok(Some(v)) if (0..=2000).contains(&v) => *slot = v as u32,
        Ok(Some(v)) => errors.push(format!("[general] {key} = {v} 超出範圍，請填 0 到 2000")),
        Err(e) => errors.push(e),
    };
    delay("hover_delay_ms", &mut cfg.hover_delay_ms, &mut errors);
    delay("leave_delay_ms", &mut cfg.leave_delay_ms, &mut errors);
    match general.bool("hide_in_fullscreen") {
        Ok(Some(v)) => cfg.hide_in_fullscreen = v,
        Ok(None) => {}
        Err(e) => errors.push(e),
    }
    match general.str("hotkey") {
        Ok(Some(v)) => match crate::hotkey::parse(v) {
            Ok(_) => cfg.hotkey = v.trim().to_owned(),
            Err(e) => errors.push(format!("[general] hotkey：{e}")),
        },
        Ok(None) => {}
        Err(e) => errors.push(e),
    }

    let capsule = root.table("capsule").unwrap_or(&empty);
    match capsule.str("label") {
        Ok(Some(v)) => cfg.capsule.label = v.chars().take(20).collect(),
        Ok(None) => {}
        Err(e) => errors.push(e),
    }
    match capsule.bool("dots") {
        Ok(Some(v)) => cfg.capsule.dots = v,
        Ok(None) => {}
        Err(e) => errors.push(e),
    }
    match capsule.bool("now_playing") {
        Ok(Some(v)) => cfg.capsule.now_playing = v,
        Ok(None) => {}
        Err(e) => errors.push(e),
    }
    match capsule.bool("clock") {
        Ok(Some(v)) => cfg.capsule.clock = v,
        Ok(None) => {}
        Err(e) => errors.push(e),
    }
    let ranged = [
        ("width", &mut cfg.capsule.width, CAPSULE_WIDTH),
        ("top", &mut cfg.capsule.top, CAPSULE_TOP),
        ("monitor", &mut cfg.capsule.monitor, CAPSULE_MONITOR),
    ];
    for (key, slot, (lo, hi)) in ranged {
        match capsule.int(key) {
            Ok(None) => {}
            Ok(Some(v)) if (i64::from(lo)..=i64::from(hi)).contains(&v) => *slot = v as u32,
            Ok(Some(v)) => errors.push(format!("[capsule] {key} = {v} 超出範圍，請填 {lo} 到 {hi}")),
            Err(e) => errors.push(e),
        }
    }

    let dashboard = root.table("dashboard").unwrap_or(&empty);
    match dashboard.bool("enabled") {
        Ok(Some(v)) => cfg.dashboard.enabled = v,
        Ok(None) => {}
        Err(e) => errors.push(e),
    }
    match dashboard.int("monitor") {
        Ok(None) => {}
        Ok(Some(v)) if (i64::from(DASHBOARD_MONITOR.0)..=i64::from(DASHBOARD_MONITOR.1)).contains(&v) => {
            cfg.dashboard.monitor = v as u32;
        }
        Ok(Some(v)) => errors.push(format!(
            "[dashboard] monitor = {v} 超出範圍，請填 {} 到 {}",
            DASHBOARD_MONITOR.0, DASHBOARD_MONITOR.1
        )),
        Err(e) => errors.push(e),
    }
    match dashboard.str("mode") {
        Ok(Some(v)) => cfg.dashboard.mode = v.trim().to_owned(),
        Ok(None) => {}
        Err(e) => errors.push(e),
    }

    let appearance = root.table("appearance").unwrap_or(&empty);
    let t = &mut cfg.theme;
    for (key, slot) in [
        ("accent", &mut t.accent),
        ("background", &mut t.background),
        ("surface", &mut t.surface),
        ("text", &mut t.text),
        ("text_dim", &mut t.text_dim),
        ("danger", &mut t.danger),
        ("border", &mut t.border),
    ] {
        match appearance.str(key) {
            Ok(None) => {}
            Ok(Some(s)) => match parse_color(s) {
                Some(c) => *slot = c,
                None => errors.push(format!("[appearance] {key} = \"{s}\" 不是合法的顏色，請用 \"#RRGGBB\"")),
            },
            Err(e) => errors.push(e),
        }
    }

    if let Some(modules) = root.table("modules") {
        match modules.str_array("enabled") {
            Ok(Some(list)) => cfg.enabled = list.into_iter().map(str::to_owned).collect(),
            Ok(None) => {}
            Err(e) => errors.push(e),
        }
    }
    cfg.pages = vec![Page { name: None, label: None, color: None, modules: cfg.enabled.clone() }];
    if let Some(pages) = root.table("page") {
        let mut list = Vec::new();
        for name in pages.keys() {
            let Some(t) = pages.table(name) else {
                errors.push(format!("[page] 底下的「{name}」應該寫成 [page.{name}] 區段"));
                continue;
            };
            if list.len() == MAX_PAGES {
                errors.push(format!("頁面最多 {MAX_PAGES} 頁，[page.{name}] 之後的都略過"));
                break;
            }
            let label = match t.str("name") {
                Ok(v) => v.map(str::to_owned),
                Err(e) => {
                    errors.push(e);
                    None
                }
            };
            let color = match t.str("color") {
                Ok(None) => None,
                Ok(Some(s)) => parse_color(s).or_else(|| {
                    errors.push(format!("[page.{name}] color = \"{s}\" 不是合法的顏色，請用 \"#RRGGBB\""));
                    None
                }),
                Err(e) => {
                    errors.push(e);
                    None
                }
            };
            let modules = match t.str_array("modules") {
                Ok(Some(m)) if m.len() > MAX_MODULES => {
                    errors.push(format!("[page.{name}] 最多放 {MAX_MODULES} 個模組，後面的略過"));
                    m.into_iter().take(MAX_MODULES).map(str::to_owned).collect()
                }
                Ok(Some(m)) => m.into_iter().map(str::to_owned).collect(),
                Ok(None) => Vec::new(),
                Err(e) => {
                    errors.push(e);
                    Vec::new()
                }
            };
            list.push(Page { name: Some(name.to_owned()), label, color, modules });
        }
        if !list.is_empty() {
            let mut union: Vec<String> = Vec::new();
            for id in list.iter().flat_map(|p| &p.modules) {
                if !union.contains(id) {
                    union.push(id.clone());
                }
            }
            cfg.enabled = union;
            cfg.pages = list;
        }
    }
    if !cfg.dashboard.mode.is_empty() && !cfg.pages.iter().any(|p| p.name.as_deref() == Some(&cfg.dashboard.mode)) {
        errors.push(format!("[dashboard] mode = \"{}\" 找不到這個模式，改用第一個模式", cfg.dashboard.mode));
    }
    if let Some(m) = root.table("module") {
        cfg.modules = m.clone();
    }
    (cfg, errors)
}

/// "#RRGGBB"、"#RGB"（# 可省略）→ 0xRRGGBB
pub fn parse_color(s: &str) -> Option<u32> {
    let hex = s.trim().trim_start_matches('#');
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        6 => u32::from_str_radix(hex, 16).ok(),
        3 => {
            let v = u32::from_str_radix(hex, 16).ok()?;
            let (r, g, b) = ((v >> 8) & 0xF, (v >> 4) & 0xF, v & 0xF);
            Some((r * 0x11) << 16 | (g * 0x11) << 8 | (b * 0x11))
        }
        _ => None,
    }
}

/// 開一條背景執行緒監看設定檔所在資料夾；`config.toml` 有變動時送 `msg` 給視窗。
/// 編輯器存檔時常會連續觸發好幾次，去抖動交給主執行緒處理。
pub fn watch(hwnd: HWND, msg: u32) {
    use std::os::windows::ffi::OsStrExt;
    let hwnd_raw = hwnd.0 as isize;
    let dir: Vec<u16> = dir().as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // 這條執行緒只等核心通知，給很小的堆疊，省記憶體。
    let _ = std::thread::Builder::new().name("config-watch".into()).stack_size(64 * 1024).spawn(move || unsafe {
        let Ok(handle) = CreateFileW(
            PCWSTR(dir.as_ptr()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        ) else {
            return;
        };
        let target: Vec<u16> = FILE_NAME.encode_utf16().collect();
        // FILE_NOTIFY_INFORMATION 需要 4 位元組對齊，用 u32 陣列當緩衝區
        let mut buf = [0u32; 1024];
        loop {
            let mut returned = 0u32;
            let ok = ReadDirectoryChangesW(
                handle,
                buf.as_mut_ptr().cast(),
                std::mem::size_of_val(&buf) as u32,
                false,
                FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_FILE_NAME,
                Some(&mut returned),
                None,
                None,
            );
            if ok.is_err() {
                return;
            }
            if returned == 0 || notifies_about(&buf, &target) {
                // returned == 0：緩衝區溢位，不知道改了什麼，保守起見當作有變動
                let _ = PostMessageW(Some(HWND(hwnd_raw as _)), msg, WPARAM(0), LPARAM(0));
            }
        }
    });
}

/// 檢查通知裡有沒有指定的檔名（不分大小寫）。
unsafe fn notifies_about(buf: &[u32], name: &[u16]) -> bool {
    let base = buf.as_ptr().cast::<u8>();
    let mut offset = 0usize;
    loop {
        let info = unsafe { &*base.add(offset).cast::<FILE_NOTIFY_INFORMATION>() };
        let len = info.FileNameLength as usize / 2;
        let file = unsafe { std::slice::from_raw_parts(info.FileName.as_ptr(), len) };
        if file.len() == name.len() && file.iter().zip(name).all(|(a, b)| lower(*a) == lower(*b)) {
            return true;
        }
        if info.NextEntryOffset == 0 {
            return false;
        }
        offset += info.NextEntryOffset as usize;
    }
}

fn lower(c: u16) -> u16 {
    if (u16::from(b'A')..=u16::from(b'Z')).contains(&c) { c + 32 } else { c }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreadable_file_says_how_to_fix_it() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let p = std::env::temp_dir().join(format!("ovelo-read-{}.toml", std::process::id()));
        assert_eq!(read(&p), Ok(None), "沒有檔案");
        // 舊版記事本的 ANSI（Big5 的「中」）、UTF-16
        for bytes in [&b"[capsule]\nlabel = \"\xA4\xA4\"\n"[..], b"\xFF\xFE[\0"] {
            std::fs::write(&p, bytes).unwrap();
            let e = load(&p).unwrap_err();
            assert!(e.contains("另存新檔") && e.contains("UTF-8"), "{e}");
        }
        {
            let _held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&p).unwrap();
            assert_eq!(read(&p), Err("讀不到設定檔：正被別的程式使用，請稍後再試".into()));
        }
        std::fs::remove_file(&p).unwrap();
    }

    /// 註解裡的範例拿掉「# 」就要能直接用：使用者會照著改，寫錯的話整份設定檔都不會套用。
    #[test]
    fn commented_examples_are_valid() {
        let mut found = 0;
        let src: String = DEFAULT_CONFIG
            .lines()
            .map(|line| {
                let example = line.strip_prefix("# ").filter(|l| {
                    l.starts_with('[') || l.split_once(" = ").is_some_and(|(k, _)| k.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
                });
                found += usize::from(example.is_some());
                format!("{}\n", example.unwrap_or(line))
            })
            .collect();
        assert!(found >= 10, "只找到 {found} 行範例");
        let root = parse(&src).unwrap_or_else(|e| panic!("{e}"));
        let (cfg, errors) = from_table(&root);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(cfg.pages.len(), 2);
        assert_eq!(cfg.module_table("widget-sysinfo").str("command"), Ok(Some(r"pythonw D:\Ovelo\scripts\plugins\sysinfo.py")));
    }

    #[test]
    fn default_file_matches_default_struct() {
        let (cfg, errors) = from_table(&parse(DEFAULT_CONFIG).unwrap());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(cfg.hover_delay_ms, Config::default().hover_delay_ms);
        assert_eq!(cfg.leave_delay_ms, Config::default().leave_delay_ms);
        assert_eq!(cfg.hide_in_fullscreen, Config::default().hide_in_fullscreen);
        assert_eq!(cfg.capsule, Capsule::default());
        assert_eq!(cfg.theme, Theme::default());
        assert_eq!(cfg.enabled, Config::default().enabled);
        assert_eq!(cfg.module_table("clock").bool("hour12"), Ok(Some(false)));
    }

    #[test]
    fn colors() {
        assert_eq!(parse_color("#34D399"), Some(0x34D399));
        assert_eq!(parse_color("34d399"), Some(0x34D399));
        assert_eq!(parse_color("#fff"), Some(0xFFFFFF));
        assert_eq!(parse_color("#f0a"), Some(0xFF00AA));
        assert_eq!(parse_color("#12345"), None);
        assert_eq!(parse_color("red"), None);
    }

    #[test]
    fn bad_fields_fall_back_to_defaults() {
        let src = "[general]\nhover_delay_ms = 99999\nleave_delay_ms = \"fast\"\n[appearance]\naccent = \"green\"\n";
        let (cfg, errors) = from_table(&parse(src).unwrap());
        assert_eq!(errors.len(), 3, "{errors:?}");
        assert_eq!(cfg.hover_delay_ms, 120);
        assert_eq!(cfg.theme.accent, Theme::default().accent);
    }

    #[test]
    fn dashboard_picks_named_mode_or_first() {
        let src = "[dashboard]\nenabled = true\nmonitor = 3\nmode = \"fun\"\n\
                   [page.work]\nmodules = [\"clock\"]\n[page.fun]\nmodules = [\"media\"]\n";
        let (cfg, errors) = from_table(&parse(src).unwrap());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(cfg.dashboard.monitor, 3);
        assert_eq!(cfg.dashboard_modules(), Some(&["media".to_owned()][..]));
        let (cfg, errors) = from_table(&parse(&src.replace("\"fun\"", "\"nope\"")).unwrap());
        assert_eq!(errors.len(), 1);
        assert_eq!(cfg.dashboard_modules(), Some(&["clock".to_owned()][..]));
        let (cfg, errors) = from_table(&parse("[dashboard]\nmonitor = 0\n").unwrap());
        assert_eq!(errors.len(), 1, "0 是主螢幕的預設位置，儀表板不接受");
        assert_eq!(cfg.dashboard_modules(), None);
    }

    #[test]
    fn without_pages_one_page_holds_enabled() {
        let (cfg, errors) = from_table(&parse("[modules]\nenabled = [\"clock\"]\n").unwrap());
        assert!(errors.is_empty());
        assert_eq!(cfg.pages, vec![Page { name: None, label: None, color: None, modules: vec!["clock".into()] }]);
    }

    #[test]
    fn pages_in_file_order_and_enabled_is_union() {
        let src = "[modules]\nenabled = [\"apps\"]\n\
                   [page.work]\ncolor = \"#f00\"\nmodules = [\"clock\", \"notifications\"]\n\
                   [page.fun]\nmodules = [\"media\", \"clock\"]\n";
        let (cfg, errors) = from_table(&parse(src).unwrap());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(cfg.pages.len(), 2);
        assert_eq!(cfg.pages[0].color, Some(0xFF0000));
        assert_eq!(cfg.pages[1].color, None);
        assert_eq!(cfg.enabled, ["clock", "notifications", "media"]);
    }

    #[test]
    fn too_many_modules_in_a_page_are_cut() {
        let (cfg, errors) = from_table(&parse("[page.a]\nmodules = [\"a\", \"b\", \"c\", \"d\", \"e\"]\n").unwrap());
        assert_eq!(cfg.pages[0].modules.len(), MAX_MODULES);
        assert_eq!(errors.len(), 1, "{errors:?}");
    }

    #[test]
    fn too_many_pages_and_bad_color_are_reported() {
        let mut src = String::new();
        for i in 0..6 {
            src.push_str(&format!("[page.p{i}]\nmodules = [\"clock\"]\ncolor = \"nope\"\n"));
        }
        let (cfg, errors) = from_table(&parse(&src).unwrap());
        assert_eq!(cfg.pages.len(), MAX_PAGES);
        assert_eq!(errors.len(), MAX_PAGES + 1, "{errors:?}");
    }

    #[test]
    fn module_table_missing_is_empty_with_path() {
        let cfg = Config::default();
        let t = cfg.module_table("media");
        assert!(t.is_empty());
        assert_eq!(t.path(), "module.media");
    }
}
