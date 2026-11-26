//! 模組註冊表：新增模組時，在這裡加一行，並在 app/Cargo.toml 加入依賴。

use ovelo_api::Module;

/// 所有可用的模組 id（設定檔 `[modules] enabled` 能填的值）。
pub const AVAILABLE: &[&str] = &["clock", "media", "claude", "ime", "apps", "bluetooth", "notifications"];

/// 設定頁上顯示的名稱與一句說明，順序就是設定頁的順序。新增模組時也要加在這裡（測試會檢查）。
#[allow(dead_code)] // ovelo 本體用不到；設定程式（ovelo-settings）與測試用
pub const INFO: &[(&str, &str, &str)] = &[
    ("clock", "時鐘", "時間與日期"),
    ("media", "音樂", "正在播放的歌曲、播放控制與音量"),
    ("notifications", "通知", "Windows 各程式的通知，可清除"),
    ("bluetooth", "藍牙", "藍牙裝置連線與電量，AirPods 左右耳與充電盒"),
    ("claude", "Claude 用量", "Claude Code 的 5 小時與每週用量"),
    ("apps", "程式切換", "開著的視窗，點一下切過去"),
    ("ime", "中英指示", "收合膠囊右側顯示輸入法中／英"),
];

pub fn create(id: &str) -> Option<Box<dyn Module>> {
    match id {
        "clock" => Some(Box::new(ovelo_clock::Clock::new())),
        "media" => Some(Box::new(ovelo_media::Media::new())),
        "claude" => Some(Box::new(ovelo_claude::ClaudeUsage::new())),
        "ime" => Some(Box::new(ovelo_ime::Ime::new())),
        "apps" => Some(Box::new(ovelo_apps::Apps::new())),
        "bluetooth" => Some(Box::new(ovelo_bluetooth::Bluetooth::new())),
        "notifications" => Some(Box::new(ovelo_notifications::Notifications::new())),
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
}
