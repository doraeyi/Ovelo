//! 模組註冊表：新增模組時，在這裡加一行，並在 app/Cargo.toml 加入依賴。

use ovelo_api::Module;

/// 所有可用的模組 id（設定檔 `[modules] enabled` 能填的值）。
pub const AVAILABLE: &[&str] = &["clock", "media", "lyrics", "claude", "ime", "apps", "bluetooth", "notifications", "memo", "outlook", "privacy", "timer", "alarm", "clipboard", "shelf", "resume"];

/// 設定頁上顯示的名稱與一句說明，順序就是設定頁的順序。新增模組時也要加在這裡（測試會檢查）。
#[allow(dead_code)] // ovelo 本體用不到；設定程式（ovelo-settings）與測試用
pub const INFO: &[(&str, &str, &str)] = &[
    ("clock", "時鐘", "時間與日期"),
    ("media", "音樂", "正在播放的歌曲、播放控制與音量"),
    ("lyrics", "歌詞", "正在播放的歌曲的同步歌詞（開啟後會連到 lrclib.net 查歌詞）"),
    ("notifications", "通知", "Windows 各程式的通知，可清除"),
    ("memo", "備忘錄", "待辦清單，點一下打勾；用記事本或 ovelo-cli memo 新增"),
    ("clipboard", "剪貼簿", "最近複製的文字，點一下再複製；可以釘選、刪除。只放在記憶體，密碼管理員的內容不記錄"),
    ("shelf", "置物架", "把檔案拖到膠囊上暫存，之後再拖出去；只記住位置，不搬移也不刪除原檔"),
    ("resume", "回到剛才", "剛才在看的視窗，點一下回去；通話或會議結束、解鎖回來時提醒。只放在記憶體"),
    ("outlook", "Outlook 會議", "今天接下來的會議與倒數（傳統版 Outlook，需要開著）"),
    ("timer", "計時器", "倒數計時：5／15／25 分鐘或自訂（± 分鐘），可暫停；時間到提醒；膠囊右側顯示結束時刻"),
    ("alarm", "鬧鐘", "每天固定時間提醒並響鈴，收合時也會響；時間在模組選項設定"),
    ("privacy", "隱私指示燈", "有程式在用麥克風或鏡頭時，膠囊亮紅色圖示並說是誰；點麥克風那列可以靜音"),
    ("bluetooth", "藍牙", "藍牙裝置連線與電量，AirPods 左右耳與充電盒"),
    ("claude", "Claude 用量", "Claude Code 的 5 小時與每週用量"),
    ("apps", "程式切換", "開著的視窗，點一下切過去"),
    ("ime", "中英指示", "收合膠囊右側顯示輸入法中／英"),
];

/// 外掛區塊（`widget-<名稱>`）的 id 要是 `&'static str`：每個名稱只保留一份（設定重載不會一直累積）。
pub fn intern(id: &str) -> &'static str {
    static NAMES: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(n) = names.iter().find(|n| **n == id) {
        return n;
    }
    let n: &'static str = Box::leak(id.to_owned().into_boxed_str());
    names.push(n);
    n
}

pub fn create(id: &str) -> Option<Box<dyn Module>> {
    if ovelo_widget::logic::valid_name(id) {
        return Some(Box::new(ovelo_widget::Widget::new(intern(id))));
    }
    match id {
        "clock" => Some(Box::new(ovelo_clock::Clock::new())),
        "media" => Some(Box::new(ovelo_media::Media::new())),
        "lyrics" => Some(Box::new(ovelo_lyrics::LyricsModule::new())),
        "claude" => Some(Box::new(ovelo_claude::ClaudeUsage::new())),
        "ime" => Some(Box::new(ovelo_ime::Ime::new())),
        "apps" => Some(Box::new(ovelo_apps::Apps::new())),
        "bluetooth" => Some(Box::new(ovelo_bluetooth::Bluetooth::new())),
        "notifications" => Some(Box::new(ovelo_notifications::Notifications::new())),
        "memo" => Some(Box::new(ovelo_memo::Memo::new())),
        "outlook" => Some(Box::new(ovelo_outlook::Outlook::new())),
        "privacy" => Some(Box::new(ovelo_privacy::Privacy::new())),
        "timer" => Some(Box::new(ovelo_timer::Timer::new())),
        "alarm" => Some(Box::new(ovelo_alarm::Alarm::new())),
        "clipboard" => Some(Box::new(ovelo_clipboard::Clipboard::new())),
        "shelf" => Some(Box::new(ovelo_shelf::Shelf::new())),
        "resume" => Some(Box::new(ovelo_resume::Resume::new())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_available_module_can_be_created_with_matching_id() {
        for id in AVAILABLE {
            let m = create(id).unwrap_or_else(|| panic!("{id} 列在 AVAILABLE 但 create 建不出來"));
            assert_eq!(m.id(), *id);
            assert!(INFO.iter().any(|(i, _, _)| i == id), "{id} 沒有寫在 INFO（設定頁的名稱與說明）");
        }
        assert_eq!(INFO.len(), AVAILABLE.len());
    }

    /// 只用記事本改設定的人，靠預設設定檔裡的這份清單知道有哪些模組可以填。
    #[test]
    fn default_config_lists_every_module() {
        for id in AVAILABLE {
            assert!(crate::config::DEFAULT_CONFIG.contains(&format!("{id}（")), "預設設定檔的「目前可用」沒有列出 {id}");
        }
    }

    #[test]
    fn widgets_are_created_from_their_name_and_interned() {
        let a = create("widget-weather").expect("widget-<名稱> 要建得出來");
        let b = create("widget-weather").unwrap();
        assert_eq!(a.id(), "widget-weather");
        assert!(std::ptr::eq(a.id(), b.id()), "同名只保留一份字串");
        assert!(create("widget-").is_none());
        assert!(create("widget-Bad").is_none());
    }
}
