//! 純邏輯（可單元測試）：解析外掛送來的更新、合併、拆指令列。

use ovelo_api::{Table, one_line};
use ovelo_api::json::Json;

/// 一行最多幾個位元組；超過的整行丟掉（外掛寫錯時不會吃掉記憶體）。
pub const MAX_LINE: usize = 4096;
/// 每個欄位最多幾個字元（畫面只顯示一行，太長也看不到）。
pub const MAX_FIELD: usize = 120;

/// 外掛送來的一次更新。沒寫的欄位是 None，代表「不變」；字串寫 "" 代表清掉。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Update {
    pub title: Option<String>,
    pub text: Option<String>,
    pub sub: Option<String>,
    /// 0～1 的進度條；負數代表不顯示。
    pub value: Option<f32>,
    pub badge: Option<String>,
    /// 用即時活動提醒一句話（不保存在畫面上）。
    pub notify: Option<String>,
    /// 警示色（紅）；false 是強調色。
    pub danger: Option<bool>,
}

impl Update {
    pub fn is_empty(&self) -> bool {
        *self == Update::default()
    }

    /// 把較新的更新疊上去（新的有寫的欄位蓋掉舊的）。外掛一次送很多行時，主執行緒只處理合併後的結果。
    pub fn merge(&mut self, newer: Update) {
        fn take<T>(old: &mut Option<T>, new: Option<T>) {
            if new.is_some() {
                *old = new;
            }
        }
        take(&mut self.title, newer.title);
        take(&mut self.text, newer.text);
        take(&mut self.sub, newer.sub);
        take(&mut self.value, newer.value);
        take(&mut self.badge, newer.badge);
        take(&mut self.notify, newer.notify);
        take(&mut self.danger, newer.danger);
    }
}

fn clip(s: &str) -> String {
    one_line(s).chars().filter(|c| !c.is_control()).take(MAX_FIELD).collect()
}

fn color_is_danger(s: &str) -> Option<bool> {
    match s {
        "danger" | "red" => Some(true),
        "accent" | "normal" => Some(false),
        _ => None,
    }
}

/// 外掛標準輸出的一行 JSON，例如 `{"text": "23°C", "sub": "晴", "value": 0.4}`。不是物件就回傳 None。
pub fn from_json(line: &str) -> Option<Update> {
    let j = ovelo_api::json::parse(line.trim()).ok()?;
    if !matches!(j, Json::Obj(_)) {
        return None;
    }
    let s = |k: &str| j.str(&[k]).map(clip);
    Some(Update {
        title: s("title"),
        text: s("text"),
        sub: s("sub"),
        value: match j.get(&["value"]) {
            Some(Json::Num(n)) => Some(*n as f32),
            Some(Json::Null) => Some(-1.0),
            _ => None,
        },
        badge: s("badge"),
        notify: s("notify"),
        danger: j.bool(&["danger"]).or_else(|| j.str(&["color"]).and_then(color_is_danger)),
    })
}

/// 本機 API（`ovelo-cli widget ...` 或 `cmd = "send"`）送來的資料。
pub fn from_table(t: &Table) -> Update {
    let s = |k: &str| t.str(k).ok().flatten().map(clip);
    Update {
        title: s("title"),
        text: s("text"),
        sub: s("sub"),
        value: t.float("value").ok().flatten().map(|v| v as f32),
        badge: s("badge"),
        notify: s("notify"),
        danger: t.bool("danger").ok().flatten().or_else(|| t.str("color").ok().flatten().and_then(color_is_danger)),
    }
}

/// 把指令列拆成「程式」與「其餘參數（原樣傳給程式）」。程式路徑有空白時用雙引號包起來。
pub fn split_command(cmd: &str) -> Option<(&str, &str)> {
    let cmd = cmd.trim();
    if cmd.is_empty() {
        return None;
    }
    if let Some(rest) = cmd.strip_prefix('"') {
        let end = rest.find('"')?;
        let prog = &rest[..end];
        return (!prog.is_empty()).then(|| (prog, rest[end + 1..].trim_start()));
    }
    Some(match cmd.find(' ') {
        Some(i) => (&cmd[..i], cmd[i + 1..].trim_start()),
        None => (cmd, ""),
    })
}

/// 進度條要畫多寬（0～1）；None = 不畫。
pub fn bar_fraction(value: f32) -> Option<f32> {
    (value >= 0.0 && value.is_finite()).then(|| value.min(1.0))
}

/// 外掛名稱（`widget-` 後面那段）是否合法：小寫英文、數字、`-`，1～32 個字。
pub fn valid_name(id: &str) -> bool {
    let Some(name) = id.strip_prefix("widget-") else {
        return false;
    };
    (1..=32).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_in_the_system_encoding_is_accepted() {
        use crate::proc::decode;
        assert_eq!(decode("晴".as_bytes()).as_deref(), Some("晴"));
        // 「功」「許」的 Big5 第二個位元組和 `\` 一樣，要先轉碼再解析 JSON
        if unsafe { windows::Win32::Globalization::GetACP() } == 950 {
            let line = decode(b"{\"text\": \"\xA5\\\xAF\xE0\xB3\\\xA5i\"}").unwrap();
            assert_eq!(from_json(&line).unwrap().text.as_deref(), Some("功能許可"));
        }
    }

    #[test]
    fn json_line_becomes_partial_update() {
        let u = from_json(r#"{"text": "23°C", "value": 0.4, "color": "danger"}"#).unwrap();
        assert_eq!(u.text.as_deref(), Some("23°C"));
        assert_eq!(u.value, Some(0.4));
        assert_eq!(u.danger, Some(true));
        assert_eq!(u.title, None, "沒寫的欄位不變");
        assert!(from_json("hello").is_none());
        assert!(from_json("[1,2]").is_none());
        assert_eq!(from_json(r#"{"value": null}"#).unwrap().value, Some(-1.0));
    }

    #[test]
    fn newer_fields_win_and_missing_ones_stay() {
        let mut a = from_json(r#"{"title": "天氣", "text": "20°C"}"#).unwrap();
        a.merge(from_json(r#"{"text": "21°C"}"#).unwrap());
        assert_eq!(a.title.as_deref(), Some("天氣"));
        assert_eq!(a.text.as_deref(), Some("21°C"));
    }

    #[test]
    fn long_and_control_text_is_clipped() {
        let long = "字".repeat(500);
        let u = from_json(&format!(r#"{{"text": "{long}\nx"}}"#)).unwrap();
        let t = u.text.unwrap();
        assert_eq!(t.chars().count(), MAX_FIELD);
        assert!(!t.contains('\n'));
        // 換行變成空白，前後的字不會黏在一起
        assert_eq!(from_json(r#"{"sub": "3 passed\n1 failed"}"#).unwrap().sub.as_deref(), Some("3 passed 1 failed"));
    }

    #[test]
    fn command_line_is_split_into_program_and_args() {
        assert_eq!(split_command("python weather.py --city 台北"), Some(("python", "weather.py --city 台北")));
        assert_eq!(split_command(r#""C:\Program Files\x\a.exe" -v"#), Some((r"C:\Program Files\x\a.exe", "-v")));
        assert_eq!(split_command("notepad"), Some(("notepad", "")));
        assert_eq!(split_command("  "), None);
        assert_eq!(split_command("\"unclosed"), None);
    }

    #[test]
    fn names_and_bars() {
        assert!(valid_name("widget-weather"));
        assert!(valid_name("widget-cpu-2"));
        assert!(!valid_name("widget-"));
        assert!(!valid_name("widget-Weather"));
        assert!(!valid_name("clock"));
        assert_eq!(bar_fraction(-1.0), None);
        assert_eq!(bar_fraction(1.5), Some(1.0));
        assert_eq!(bar_fraction(f32::NAN), None);
    }
}
