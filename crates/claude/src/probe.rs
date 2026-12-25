//! 用量探測：執行 `claude -p` 送一則極短的訊息（Haiku、回「ok」），從輸出的 `rate_limit_event` 讀取用量。
//!
//! 這是 Claude Session Browser／Clawdmeter 在拿不到官方 status line 時使用的做法。
//! **每次探測會消耗一點額度**（實測約 7,600 個 Haiku token、約 0.0014 美元，大部分會被快取），
//! 所以由模組嚴格控制頻率，而且預設關閉，要使用者在設定檔開啟。
//!
//! 登入由 Claude Code 自己處理（終端機版的 `claude /login`），Ovelo 完全不碰任何憑證。

use std::io::Read as _;
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use ovelo_api::json::{self, Json};

/// 不開主控台視窗（Windows 的 CREATE_NO_WINDOW）。
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 正常 2–6 秒就有結果。超過這個時間（例如斷網時 Claude Code 一直重試）就結束它，
/// 不然每次重試都會多留一個行程。要比模組的 `PROBE_STUCK_AFTER` 短。
pub const TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowReading {
    /// 0–100
    pub pct: f64,
    /// Unix 秒
    pub resets_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Ok { five: Option<WindowReading>, week: Option<WindowReading> },
    /// 終端機版 Claude Code 的登入過期，要使用者在終端機執行 `claude /login`。
    NeedsLogin,
    Failed(String),
}

/// 探測的參數：不載入工具、MCP、hooks（避免觸發「Claude 完成」提醒與使用者自己的 hooks）、不留下對話紀錄。
pub fn probe_args() -> [&'static str; 14] {
    [
        "-p",
        "--model",
        "haiku",
        "--output-format",
        "stream-json",
        "--verbose",
        "--no-session-persistence",
        "--strict-mcp-config",
        "--tools",
        "",
        "--settings",
        r#"{"disableAllHooks":true,"autoMemoryEnabled":false}"#,
        "--",
        "Reply with just: ok",
    ]
}

/// 找 Claude Code 執行檔：設定檔指定的 → Claude 桌面 App 內建最新版 → PATH 上的 claude.exe。
/// 只接受 .exe（.ps1／.cmd 要經過 shell，參數跳脫容易出錯）。
pub fn find_claude(configured: Option<&str>) -> Option<PathBuf> {
    if let Some(p) = configured.filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let root = PathBuf::from(appdata).join("Claude").join("claude-code");
        let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
        for ver in std::fs::read_dir(&root).into_iter().flatten().flatten() {
            for build in std::fs::read_dir(ver.path()).into_iter().flatten().flatten() {
                let exe = build.path().join("claude.exe");
                if let Ok(modified) = exe.metadata().and_then(|m| m.modified())
                    && newest.as_ref().is_none_or(|(t, _)| modified > *t)
                {
                    newest = Some((modified, exe));
                }
            }
        }
        if let Some((_, exe)) = newest {
            return Some(exe);
        }
    }
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .map(|dir| dir.join("claude.exe"))
        .find(|p| p.is_file())
}

/// 執行一次探測（阻塞，約 2–6 秒，最多 [`TIMEOUT`]）。只在背景執行緒呼叫。
pub fn run(exe: &Path) -> Outcome {
    let child = Command::new(exe)
        .args(probe_args())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
    match child {
        Ok(c) => match read_output(c, TIMEOUT) {
            Some(out) => parse_stream(&out),
            None => Outcome::Failed("Claude Code 太久沒有回應".into()),
        },
        Err(e) => Outcome::Failed(format!("無法執行 Claude Code：{e}")),
    }
}

/// 讀完標準輸出並等行程結束。超過 `limit` 就強制結束行程，回傳 None。
fn read_output(mut child: Child, limit: Duration) -> Option<String> {
    let stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::Builder::new().name("claude-probe-read".into()).stack_size(64 * 1024).spawn(move || {
        let mut out = String::new();
        // 輸出最多讀 1 MB；正常只有幾 KB
        let _ = stdout.take(1 << 20).read_to_string(&mut out);
        let _ = tx.send(out);
    });
    let out = reader.ok().and_then(|_| rx.recv_timeout(limit).ok());
    // 讀完了就讓它自己收尾，只有逾時才強制結束
    if out.is_none() {
        let _ = child.kill();
    }
    let _ = child.wait();
    out
}

fn window(info: &Json, key: &str) -> Option<WindowReading> {
    let w = info.get(&["unifiedWindows", key])?;
    let util = w.num(&["utilization"])?;
    Some(WindowReading {
        // stream-json 的 utilization 是 0–1（官方 status line 是 0–100）
        pct: (util * 100.0).clamp(0.0, 100.0),
        resets_at: w.num(&["resetsAt"]).map(|t| t as i64),
    })
}

/// 解析 `--output-format stream-json` 的輸出（每行一個 JSON）。
pub fn parse_stream(stdout: &str) -> Outcome {
    let mut last_info: Option<Json> = None;
    let mut result_text = String::new();
    for line in stdout.lines().map(str::trim).filter(|l| l.starts_with('{')) {
        let Ok(j) = json::parse(line) else { continue };
        match j.str(&["type"]) {
            Some("rate_limit_event") => last_info = j.get(&["rate_limit_info"]).cloned(),
            Some("result") => result_text = j.str(&["result"]).unwrap_or("").to_owned(),
            _ => {}
        }
    }
    if let Some(info) = last_info {
        let (five, week) = (window(&info, "five_hour"), window(&info, "seven_day"));
        if five.is_some() || week.is_some() {
            return Outcome::Ok { five, week };
        }
    }
    let lower = result_text.to_ascii_lowercase();
    if lower.contains("authenticate") || lower.contains("oauth") || lower.contains("login") {
        Outcome::NeedsLogin
    } else if result_text.is_empty() {
        Outcome::Failed("Claude Code 沒有回傳用量".into())
    } else {
        Outcome::Failed(result_text.chars().take(80).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(line: &str) -> Child {
        Command::new("cmd").args(["/c", line]).stdout(Stdio::piped()).creation_flags(CREATE_NO_WINDOW).spawn().unwrap()
    }

    #[test]
    fn a_stuck_process_is_ended() {
        assert_eq!(read_output(cmd("echo hi"), Duration::from_secs(20)).as_deref().map(str::trim), Some("hi"));
        let t = std::time::Instant::now();
        // 等標準輸入：stdin 是開著的 pipe，不會自己結束
        let mut c = Command::new("sort");
        let c = c.stdin(Stdio::piped()).stdout(Stdio::piped()).creation_flags(CREATE_NO_WINDOW).spawn().unwrap();
        assert_eq!(read_output(c, Duration::from_millis(300)), None);
        assert!(t.elapsed() < Duration::from_secs(20));
        assert!((TIMEOUT.as_secs() as i64) < crate::PROBE_STUCK_AFTER, "先結束舊的，才會再開一次");
    }

    /// 實際探測的輸出（2026-11-23，已刪掉無關欄位）。
    const REAL: &str = r#"{"type":"system","subtype":"init"}
{"type":"assistant","message":{"content":[{"type":"text","text":"ok"}]}}
{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning","resetsAt":1795428000,"rateLimitType":"seven_day","utilization":0.94,"unifiedWindows":{"five_hour":{"utilization":0.13,"resetsAt":1795431000,"status":"allowed"},"seven_day":{"utilization":0.94,"resetsAt":1795428000,"status":"allowed_warning","surpassedThreshold":0.75}}}}
{"type":"result","result":"ok","is_error":false}
"#;

    #[test]
    fn parses_real_probe_output() {
        let Outcome::Ok { five, week } = parse_stream(REAL) else { panic!("{:?}", parse_stream(REAL)) };
        let five = five.unwrap();
        assert!((five.pct - 13.0).abs() < 1e-6);
        assert_eq!(five.resets_at, Some(1795431000));
        let week = week.unwrap();
        assert!((week.pct - 94.0).abs() < 1e-6);
        assert_eq!(week.resets_at, Some(1795428000));
    }

    #[test]
    fn detects_expired_login() {
        let out = r#"{"type":"system"}
{"type":"result","result":"Failed to authenticate: OAuth session expired and could not be refreshed","is_error":true}"#;
        assert_eq!(parse_stream(out), Outcome::NeedsLogin);
    }

    #[test]
    fn other_failures_are_reported_briefly() {
        assert_eq!(parse_stream(""), Outcome::Failed("Claude Code 沒有回傳用量".into()));
        let out = r#"{"type":"result","result":"API Error: 529 overloaded","is_error":true}"#;
        assert!(matches!(parse_stream(out), Outcome::Failed(m) if m.contains("529")));
        // 壞掉的行要略過，不能讓整個解析失敗
        assert!(matches!(parse_stream("garbage\n{bad json\n"), Outcome::Failed(_)));
    }

    #[test]
    fn args_disable_hooks_and_persistence() {
        let a = probe_args();
        assert!(a.contains(&"--no-session-persistence"));
        assert!(a.iter().any(|x| x.contains("disableAllHooks")));
        assert_eq!(a[a.len() - 2], "--", "提示文字之前要有 --，避免被當成選項");
    }
}
