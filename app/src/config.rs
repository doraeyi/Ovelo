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
const DEFAULT_CONFIG: &str = r##"# Ovelo 設定檔
# 存檔後會自動套用，不需要重新啟動。寫錯時 Ovelo 會沿用上一次正確的設定，並在面板下方顯示哪一行有問題。

[general]
# 滑鼠停在膠囊上多久才展開（毫秒）。太短容易誤觸，太長會覺得遲鈍。
hover_delay_ms = 120
# 滑鼠離開多久才收合（毫秒）。
leave_delay_ms = 220
# 有程式全螢幕（看影片、玩遊戲、簡報）時完全隱藏膠囊，期間的通知延到離開全螢幕後一次告訴你。
hide_in_fullscreen = true

[appearance]
# 顏色格式："#RRGGBB" 或 "#RGB"，一定要加雙引號。
accent = "#34D399"      # 強調色（狀態燈、重點數字）
background = "#0E0E12"  # 膠囊與面板底色
surface = "#1C1C22"     # 卡片、按鈕底色
text = "#F4F4F6"        # 主要文字
text_dim = "#9A9AA6"    # 次要文字
border = "#34343E"      # 膠囊外圈細邊框，深色桌布上靠它辨識；設成和 background 一樣就等於關閉

[modules]
# 展開面板要顯示哪些模組，依順序由左到右排列。
# 目前可用：clock（時鐘）、media（音樂控制與音量）、claude（Claude 用量，需搭配 Claude Code 設定，見 docs/claude-code.md）、apps（程式切換，可以把工作列設成自動隱藏）、
# notifications（通知列：Windows 各程式的通知，展開面板時讀取，可清除）、
# ime（輸入法中／英：收合膠囊右側顯示「中」「英」，切換程式或輸入框時更新；同一程式內按 Shift 要等下次切換才更新）
enabled = ["clock", "media"]

# 頁面（選用）：把模組分成幾頁，膠囊左邊會出現對應顏色的點點，點一下切換頁面。
# 有寫 [page.xxx] 時以頁面為準，上面的 enabled 不再使用；最多 4 頁，依檔案中的順序排列。
# 也可以直接在面板上排：展開後按右鍵進入編輯模式，拖曳模組換位置、拖到點點換頁，會自動存回這裡（註解保留）。
# [page.work]
# color = "#34D399"                  # 點點顏色，省略時用強調色
# modules = ["clock", "notifications"]
# [page.music]
# color = "#60A5FA"
# modules = ["media", "bluetooth"]

[module.clock]
hour12 = false      # true：12 小時制（下午 3:05）；false：24 小時制（15:05）
show_date = true    # 是否顯示日期與星期

[module.media]
announce = true     # 換歌時用即時活動顯示「♪ 曲名 – 歌手」
show_volume = true  # 在音樂卡片底部顯示系統音量條：點音量條設定音量、點喇叭切換靜音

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
rows = 4            # 面板最多顯示幾則（1–6），更多的要清掉前面的才看得到
announce = true     # 外部程式用 send 送給 notifications 的通知，同時用即時活動顯示
line = true         # LINE 電腦版跳出新訊息時，用即時活動提示「LINE 有新訊息」並放進清單（LINE 不提供內容，看不到誰傳了什麼）
# 注意：Windows 不讓未打包的程式即時收到其他 App 的新通知，所以只在展開面板時讀取，不會有即時活動提示。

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
    pub theme: Theme,
    /// 所有要建立的模組（有頁面時是各頁模組的聯集，依第一次出現的順序）。
    pub enabled: Vec<String>,
    /// 頁面。沒寫 `[page.*]` 時只有一頁，內容就是 `enabled`。
    pub pages: Vec<Page>,
    /// `[module]` 區段，底下是各模組的 `[module.<id>]`。
    pub modules: Table,
}

/// 一個頁面：膠囊上的一個點點。
#[derive(Clone, Debug, PartialEq)]
pub struct Page {
    /// 設定檔裡的名稱（`[page.<name>]`）；None 代表沒寫頁面、由 `[modules] enabled` 組成的那一頁。
    pub name: Option<String>,
    /// 點點顏色（0xRRGGBB）；None 用主題的強調色。
    pub color: Option<u32>,
    pub modules: Vec<String>,
}

/// 頁面上限：點點排在膠囊左側、品牌名之前，放得下 4 個。
pub const MAX_PAGES: usize = 4;

impl Default for Config {
    fn default() -> Self {
        Config {
            hover_delay_ms: 120,
            leave_delay_ms: 220,
            hide_in_fullscreen: true,
            theme: Theme::default(),
            enabled: vec!["clock".to_owned(), "media".to_owned()],
            pages: vec![Page { name: None, color: None, modules: vec!["clock".to_owned(), "media".to_owned()] }],
            modules: Table::new("module"),
        }
    }
}

impl Config {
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

/// 讀取並驗證設定檔。
/// - 語法錯誤：回傳 `Err`，呼叫端應沿用舊設定。
/// - 個別欄位錯誤：該欄位用預設值，錯誤訊息放在回傳的 Vec 裡。
pub fn load(path: &Path) -> Result<(Config, Vec<String>), String> {
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Config::default(), Vec::new()));
        }
        Err(e) => return Err(format!("讀不到設定檔：{e}")),
    };
    let root = parse(&src).map_err(|e| format!("設定檔{e}"))?;
    Ok(from_table(&root))
}

fn from_table(root: &Table) -> (Config, Vec<String>) {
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
    cfg.pages = vec![Page { name: None, color: None, modules: cfg.enabled.clone() }];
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
                Ok(Some(m)) => m.into_iter().map(str::to_owned).collect(),
                Ok(None) => Vec::new(),
                Err(e) => {
                    errors.push(e);
                    Vec::new()
                }
            };
            list.push(Page { name: Some(name.to_owned()), color, modules });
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

// ── 寫回設定檔 ────────────────────────────────────────────
//
// 拖曳排列模組後要把新的順序存回去。只換掉那一個陣列的文字，其他內容（註解、空行、排版、換行字元）原樣保留，
// 所以不需要引入 toml_edit 之類的 crate。

/// 頁面在設定檔裡對應的區段與欄位：`[page.<name>] modules`，或沒寫頁面時的 `[modules] enabled`。
pub fn page_location(page: &Page) -> (String, &'static str) {
    match &page.name {
        Some(name) => (format!("page.{name}"), "modules"),
        None => ("modules".to_owned(), "enabled"),
    }
}

/// 把 `[section]` 裡的 `key = [...]` 換成 `values`。
/// key 不存在時加在區段標題的下一行；區段不存在時加在檔案最後。陣列可以跨行、可以有註解。
pub fn set_array(src: &str, section: &str, key: &str, values: &[String]) -> String {
    let mut text = String::from("[");
    for (i, v) in values.iter().enumerate() {
        if i > 0 {
            text.push_str(", ");
        }
        text.push('"');
        text.push_str(v);
        text.push('"');
    }
    text.push(']');
    let nl = if src.contains("\r\n") { "\r\n" } else { "\n" };

    // 逐行找區段，記住每一行在原文中的起點
    let mut current = String::new();
    let mut header_end = None;
    let mut offset = 0;
    for line in src.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let t = line.trim();
        if t.starts_with('[') && !t.starts_with("[[") {
            current = t.trim_start_matches('[').split(']').next().unwrap_or("").trim().to_owned();
            if current == section {
                header_end = Some(offset);
            }
            continue;
        }
        if current != section {
            continue;
        }
        let Some(rest) = t.strip_prefix(key) else { continue };
        if !rest.trim_start().starts_with('=') {
            continue;
        }
        // 找到 key：從 '=' 之後的 '[' 開始，找對應的 ']'（略過字串與註解裡的括號）
        let eq = start + line.find('=').expect("剛確認過");
        let Some(open) = src[eq..].find('[').map(|i| eq + i) else { continue };
        if let Some(close) = matching_bracket(src, open) {
            let mut out = String::with_capacity(src.len() + text.len());
            out.push_str(&src[..open]);
            out.push_str(&text);
            out.push_str(&src[close + 1..]);
            return out;
        }
    }
    let line = format!("{key} = {text}{nl}");
    match header_end {
        Some(at) => {
            let mut out = src.to_owned();
            // 標題是最後一行且沒有換行時先補一個
            if !out[..at].ends_with('\n') {
                out.insert_str(at, nl);
                out.insert_str(at + nl.len(), &line);
            } else {
                out.insert_str(at, &line);
            }
            out
        }
        None => {
            let mut out = src.to_owned();
            if !out.is_empty() && !out.ends_with('\n') {
                out.push_str(nl);
            }
            out.push_str(nl);
            out.push('[');
            out.push_str(section);
            out.push(']');
            out.push_str(nl);
            out.push_str(&line);
            out
        }
    }
}

/// `src[open]` 是 '['：回傳對應的 ']' 的位置。
fn matching_bracket(src: &str, open: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let (mut depth, mut i) = (0usize, open);
    while i < bytes.len() {
        match bytes[i] {
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            q @ (b'"' | b'\'') => {
                i += 1;
                while i < bytes.len() && bytes[i] != q {
                    if q == b'"' && bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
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
    fn default_file_matches_default_struct() {
        let (cfg, errors) = from_table(&parse(DEFAULT_CONFIG).unwrap());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(cfg.hover_delay_ms, Config::default().hover_delay_ms);
        assert_eq!(cfg.leave_delay_ms, Config::default().leave_delay_ms);
        assert_eq!(cfg.hide_in_fullscreen, Config::default().hide_in_fullscreen);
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
    fn without_pages_one_page_holds_enabled() {
        let (cfg, errors) = from_table(&parse("[modules]\nenabled = [\"clock\"]\n").unwrap());
        assert!(errors.is_empty());
        assert_eq!(cfg.pages, vec![Page { name: None, color: None, modules: vec!["clock".into()] }]);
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
    fn too_many_pages_and_bad_color_are_reported() {
        let mut src = String::new();
        for i in 0..6 {
            src.push_str(&format!("[page.p{i}]\nmodules = [\"clock\"]\ncolor = \"nope\"\n"));
        }
        let (cfg, errors) = from_table(&parse(&src).unwrap());
        assert_eq!(cfg.pages.len(), MAX_PAGES);
        assert_eq!(errors.len(), MAX_PAGES + 1, "{errors:?}");
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn set_array_keeps_comments_and_layout() {
        let src = "# 頂端註解\r\n[page.work]\r\ncolor = \"#f00\"  # 紅\r\nmodules = [\"clock\", # 時鐘\r\n  \"media\"]  # 尾巴\r\n\r\n[page.fun]\r\nmodules = [\"bluetooth\"]\r\n";
        let out = set_array(src, "page.work", "modules", &ids(&["media", "clock"]));
        assert_eq!(
            out,
            "# 頂端註解\r\n[page.work]\r\ncolor = \"#f00\"  # 紅\r\nmodules = [\"media\", \"clock\"]  # 尾巴\r\n\r\n[page.fun]\r\nmodules = [\"bluetooth\"]\r\n"
        );
        // 解析回來要一樣
        let (cfg, errors) = from_table(&parse(&out).unwrap());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(cfg.pages[0].modules, ids(&["media", "clock"]));
        assert_eq!(cfg.pages[1].modules, ids(&["bluetooth"]));
    }

    #[test]
    fn set_array_only_touches_named_section() {
        let src = "[page.a]\nmodules = [\"x\"]\n[page.b]\nmodules = [\"y\"]\n";
        let out = set_array(src, "page.b", "modules", &ids(&["y", "x"]));
        assert_eq!(out, "[page.a]\nmodules = [\"x\"]\n[page.b]\nmodules = [\"y\", \"x\"]\n");
        // 括號出現在字串和註解裡也不會搞錯
        let tricky = "[modules]\nenabled = [\"a]\", # ] 註解\n \"b\"]\nx = 1\n";
        assert_eq!(set_array(tricky, "modules", "enabled", &ids(&["b"])), "[modules]\nenabled = [\"b\"]\nx = 1\n");
    }

    #[test]
    fn set_array_adds_missing_key_or_section() {
        assert_eq!(set_array("[page.a]\ncolor = \"#fff\"\n", "page.a", "modules", &ids(&["c"])), "[page.a]\nmodules = [\"c\"]\ncolor = \"#fff\"\n");
        assert_eq!(set_array("[general]\nx = 1", "modules", "enabled", &ids(&[])), "[general]\nx = 1\n\n[modules]\nenabled = []\n");
    }

    #[test]
    fn module_table_missing_is_empty_with_path() {
        let cfg = Config::default();
        let t = cfg.module_table("media");
        assert!(t.is_empty());
        assert_eq!(t.path(), "module.media");
    }
}
