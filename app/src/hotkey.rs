//! 全域快捷鍵（CLAUDE.md 第 7 節）：按一下展開並固定面板，再按一下收合。
//!
//! 用 `RegisterHotKey`，系統在按下時送 `WM_HOTKEY` 給主視窗：不掛鍵盤 hook、不輪詢，平常 0 成本。
//! 設定檔 `[general] hotkey = "Ctrl+Alt+O"`，空字串 "" 代表不用快捷鍵。

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, UnregisterHotKey,
};

/// RegisterHotKey 的 id。
pub const ID: i32 = 1;

/// 解析好的快捷鍵：修飾鍵（MOD_*）與虛擬鍵碼。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hotkey {
    pub mods: u32,
    pub vk: u32,
}

/// 「Ctrl+Alt+O」→ Hotkey。不分大小寫，空白忽略。至少要一個修飾鍵（單一按鍵當全域快捷鍵會吃掉正常輸入）。
pub fn parse(s: &str) -> Result<Option<Hotkey>, String> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(None);
    }
    let mut mods = 0;
    let mut vk = None;
    for part in s.split('+').map(str::trim) {
        let upper = part.to_ascii_uppercase();
        match upper.as_str() {
            "CTRL" | "CONTROL" => mods |= MOD_CONTROL.0,
            "ALT" => mods |= MOD_ALT.0,
            "SHIFT" => mods |= MOD_SHIFT.0,
            "WIN" | "WINDOWS" => mods |= MOD_WIN.0,
            _ if vk.is_some() => return Err(format!("快捷鍵「{s}」只能有一個主要按鍵")),
            _ => vk = Some(key(&upper).ok_or_else(|| format!("快捷鍵「{s}」裡的「{part}」不認得"))?),
        }
    }
    let vk = vk.ok_or_else(|| format!("快捷鍵「{s}」缺少主要按鍵，例如 Ctrl+Alt+O"))?;
    if mods == 0 {
        return Err(format!("快捷鍵「{s}」至少要有 Ctrl、Alt、Shift 或 Win 其中一個"));
    }
    Ok(Some(Hotkey { mods, vk }))
}

fn key(name: &str) -> Option<u32> {
    let b = name.as_bytes();
    match name {
        _ if b.len() == 1 && (b[0].is_ascii_uppercase() || b[0].is_ascii_digit()) => Some(u32::from(b[0])),
        "SPACE" => Some(0x20),
        "`" | "~" => Some(0xC0), // VK_OEM_3
        _ if b.len() >= 2 && b[0] == b'F' => match name[1..].parse::<u32>() {
            Ok(n @ 1..=24) => Some(0x70 + n - 1), // VK_F1
            _ => None,
        },
        _ => None,
    }
}

/// 換成新的快捷鍵（`None` = 取消）。失敗（被別的程式佔用）回傳錯誤訊息，舊的已經取消。
pub fn set(hwnd: HWND, key: Option<Hotkey>, text: &str) -> Result<(), String> {
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), ID);
        if let Some(k) = key {
            RegisterHotKey(Some(hwnd), ID, HOT_KEY_MODIFIERS(k.mods | MOD_NOREPEAT.0), k.vk)
                .map_err(|_| format!("快捷鍵 {text} 已經被其他程式使用，請在設定視窗換一個"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_combinations() {
        assert_eq!(parse("Ctrl+Alt+O"), Ok(Some(Hotkey { mods: MOD_CONTROL.0 | MOD_ALT.0, vk: u32::from(b'O') })));
        assert_eq!(parse(" win + shift + space "), Ok(Some(Hotkey { mods: MOD_WIN.0 | MOD_SHIFT.0, vk: 0x20 })));
        assert_eq!(parse("Alt+`"), Ok(Some(Hotkey { mods: MOD_ALT.0, vk: 0xC0 })));
        assert_eq!(parse("Ctrl+F12").unwrap().unwrap().vk, 0x7B);
        assert_eq!(parse(""), Ok(None));
    }

    #[test]
    fn rejects_bad_input() {
        assert!(parse("O").unwrap_err().contains("至少"));
        assert!(parse("Ctrl+Alt").unwrap_err().contains("缺少"));
        assert!(parse("Ctrl+A+B").unwrap_err().contains("只能"));
        assert!(parse("Ctrl+Hyper").unwrap_err().contains("不認得"));
        assert!(parse("Ctrl+F25").is_err());
    }
}
