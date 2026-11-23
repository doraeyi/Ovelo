//! Claude Code 橋接：把 hook 事件與 status line 的資料轉成 Ovelo 的請求。
//! 這裡只有純邏輯（輸入 JSON → 要送什麼），方便單元測試；實際讀 stdin、送出在 main.rs。

use std::fmt::Write as _;

use crate::ipc::{Notice, Request};
use ovelo_api::json::Json;

pub const MODULE_ID: &str = "claude";
/// 「Claude 完成」顯示多久。4 秒太短，讀完回覆抬頭時常常已經消失了。
const STOP_MS: u32 = 8000;

/// 從路徑取最後一段當專案名稱（Windows 與 Unix 分隔符號都接受）。
fn project_name(cwd: &str) -> &str {
    cwd.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().filter(|s| !s.is_empty()).unwrap_or(cwd)
}

/// Claude Code hook 事件 → 要顯示的通知。回傳 None 代表這個事件不用打擾使用者。
pub fn hook_notice(j: &Json) -> Option<Notice> {
    let project = project_name(j.str(&["cwd"]).unwrap_or(""));
    let suffix = if project.is_empty() { String::new() } else { format!("・{project}") };
    match j.str(&["hook_event_name"])? {
        // stop_hook_active：Claude 是因為某個 stop hook 要求才繼續的，不是真的完成，不通知
        "Stop" if j.bool(&["stop_hook_active"]) != Some(true) => {
            Some(Notice { text: format!("Claude 完成{suffix}"), danger: false, duration_ms: STOP_MS })
        }
        "Notification" => match j.str(&["notification_type"])? {
            // 等你按「允許」或回答問題：紅點，而且一直停留到你展開面板看過為止，不會錯過
            "permission_prompt" | "elicitation_dialog" | "elicitation_url_dialog" | "agent_needs_input" => {
                Some(Notice { text: format!("Claude 需要你回應{suffix}"), danger: true, duration_ms: 0 })
            }
            // idle_prompt 是完成後 60 秒沒動作的提醒，Stop 已經通知過了；其他類型（登入成功等）不打擾
            _ => None,
        },
        _ => None,
    }
}

/// Stop 事件 → 告訴 Claude 模組「使用者剛用過 Claude」（模組據此判斷 5 小時週期正在進行，資料舊了就探測）。
pub fn activity_request(j: &Json) -> Option<Request> {
    if j.str(&["hook_event_name"]) != Some("Stop") || j.bool(&["stop_hook_active"]) == Some(true) {
        return None;
    }
    let data = ovelo_api::config::parse(&format!("cmd = \"send\"\nmodule = \"{MODULE_ID}\"\nactivity = \"stop\"\n")).ok()?;
    Some(Request::Send { module: MODULE_ID.into(), data })
}

/// status line 的 JSON → 送給 Claude 模組的用量資料（TOML）。沒有用量資料（例如 API 用戶）時回傳 None。
pub fn usage_request(j: &Json, now_unix: u64) -> Option<Request> {
    let mut toml = format!("cmd = \"send\"\nmodule = \"{MODULE_ID}\"\nsent_at = {now_unix}\n");
    let mut any = false;
    for (window, key) in [("five_hour", "five_hour"), ("seven_day", "seven_day")] {
        if let Some(pct) = j.num(&["rate_limits", window, "used_percentage"]).filter(|p| p.is_finite()) {
            let _ = writeln!(toml, "{key}_pct = {:?}", pct.clamp(0.0, 100.0));
            if let Some(at) = j.num(&["rate_limits", window, "resets_at"]).filter(|t| t.is_finite() && *t > 0.0) {
                let _ = writeln!(toml, "{key}_resets_at = {}", at as i64);
            }
            any = true;
        }
    }
    if !any {
        return None;
    }
    let data = ovelo_api::config::parse(&toml).ok()?;
    Some(Request::Send { module: MODULE_ID.into(), data })
}

/// 在 Claude Code 底部顯示的狀態列文字。純文字，不用顏色，任何終端機都正常。
pub fn status_text(j: &Json) -> String {
    let mut out = String::new();
    if let Some(model) = j.str(&["model", "display_name"]) {
        out.push_str(model);
    }
    for (window, label) in [("five_hour", "5h"), ("seven_day", "本週")] {
        if let Some(pct) = j.num(&["rate_limits", window, "used_percentage"]) {
            if !out.is_empty() {
                out.push_str(" · ");
            }
            let _ = write!(out, "{label} {}%", pct.round() as i64);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ovelo_api::json::parse;

    #[test]
    fn project_names() {
        assert_eq!(project_name(r"D:\Workspace\Ovelo"), "Ovelo");
        assert_eq!(project_name("/home/me/app/"), "app");
        assert_eq!(project_name(""), "");
    }

    #[test]
    fn stop_and_permission_notify_others_stay_quiet() {
        let stop = parse(r#"{"hook_event_name":"Stop","cwd":"D:\\Workspace\\Ovelo","stop_hook_active":false}"#).unwrap();
        assert_eq!(hook_notice(&stop).unwrap().text, "Claude 完成・Ovelo");

        let looping = parse(r#"{"hook_event_name":"Stop","cwd":"x","stop_hook_active":true}"#).unwrap();
        assert_eq!(hook_notice(&looping), None);

        let perm = parse(r#"{"hook_event_name":"Notification","cwd":"/a/b","notification_type":"permission_prompt","message":"Claude needs your permission"}"#).unwrap();
        let n = hook_notice(&perm).unwrap();
        assert!(n.danger && n.text == "Claude 需要你回應・b");
        assert_eq!(n.duration_ms, 0, "需要回應的通知要停留到使用者看過");
        assert_eq!(hook_notice(&stop).unwrap().duration_ms, STOP_MS);

        for quiet in [
            r#"{"hook_event_name":"Notification","notification_type":"idle_prompt"}"#,
            r#"{"hook_event_name":"Notification","notification_type":"auth_success"}"#,
            r#"{"hook_event_name":"Notification"}"#,
            r#"{"hook_event_name":"PreToolUse","tool_name":"Bash"}"#,
            r#"{}"#,
        ] {
            assert_eq!(hook_notice(&parse(quiet).unwrap()), None, "{quiet}");
        }
    }

    #[test]
    fn stop_tells_the_module_claude_is_in_use() {
        let stop = parse(r#"{"hook_event_name":"Stop","cwd":"x"}"#).unwrap();
        let Some(Request::Send { module, data }) = activity_request(&stop) else { panic!() };
        assert_eq!(module, "claude");
        assert_eq!(data.str("activity"), Ok(Some("stop")));
        let looping = parse(r#"{"hook_event_name":"Stop","stop_hook_active":true}"#).unwrap();
        assert!(activity_request(&looping).is_none());
        let perm = parse(r#"{"hook_event_name":"Notification","notification_type":"permission_prompt"}"#).unwrap();
        assert!(activity_request(&perm).is_none());
    }

    #[test]
    fn usage_from_status_line() {
        let j = parse(r#"{"model":{"display_name":"Opus"},"rate_limits":{"five_hour":{"used_percentage":23.5,"resets_at":1738425600},"seven_day":{"used_percentage":41,"resets_at":1738857600}}}"#).unwrap();
        let Some(Request::Send { module, data }) = usage_request(&j, 1738420000) else { panic!() };
        assert_eq!(module, "claude");
        assert_eq!(data.float("five_hour_pct"), Ok(Some(23.5)));
        assert_eq!(data.int("five_hour_resets_at"), Ok(Some(1738425600)));
        assert_eq!(data.float("seven_day_pct"), Ok(Some(41.0)));
        assert_eq!(data.int("sent_at"), Ok(Some(1738420000)));
        assert_eq!(status_text(&j), "Opus · 5h 24% · 本週 41%");
    }

    #[test]
    fn no_rate_limits_means_nothing_to_send() {
        let j = parse(r#"{"model":{"display_name":"Sonnet"}}"#).unwrap();
        assert!(usage_request(&j, 0).is_none());
        assert_eq!(status_text(&j), "Sonnet");
        // 只有一個窗口也要能送
        let only_week = parse(r#"{"rate_limits":{"seven_day":{"used_percentage":5}}}"#).unwrap();
        assert!(usage_request(&only_week, 0).is_some());
    }
}
