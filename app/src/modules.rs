//! 模組註冊表：新增模組時，在這裡加一行，並在 app/Cargo.toml 加入依賴。

use ovelo_api::Module;

/// 所有可用的模組 id（設定檔 `[modules] enabled` 能填的值）。
pub const AVAILABLE: &[&str] = &["clock", "media", "claude", "ime", "apps", "bluetooth", "notifications"];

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
        }
    }
}
