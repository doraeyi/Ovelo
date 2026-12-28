//! ovelo-cli：從指令列或腳本叫執行中的 Ovelo 做事。
//!
//! 用法：
//!   ovelo-cli notify <文字> [--danger] [--ms <毫秒>]
//!   ovelo-cli ping
//!   ovelo-cli hook          （給 Claude Code hooks 用，從 stdin 讀事件）
//!   ovelo-cli statusline    （給 Claude Code status line 用，從 stdin 讀資料）
//!
//! 結束代碼：0 成功、1 參數或請求錯誤、2 Ovelo 沒有在執行。
//! hook 與 statusline 一律回傳 0：它們跑在 Claude Code 裡面，Ovelo 沒開或出錯都不能影響 Claude Code。
//!
//! 為什麼不直接用 ovelo.exe：ovelo.exe 是視窗程式，PowerShell 執行它時不會等它結束，
//! 也看不到錯誤訊息；這個主控台程式會等回應並印出結果，Claude Code 的 hooks 等腳本也能判斷成功與否。

#[path = "../../ipc.rs"]
mod ipc;

mod claude;

use ovelo_api::json;

use std::io::Read as _;

use ipc::{ClientError, DEFAULT_DURATION_MS, MAX_DURATION_MS, MIN_DURATION_MS, Notice, Request};

const USAGE: &str = "用法：
  ovelo-cli notify <文字> [--danger] [--ms <毫秒> | --sticky]   讓膠囊顯示一則通知
  ovelo-cli ping                                    確認 Ovelo 是否在執行
  ovelo-cli memo <文字>                             在備忘錄新增一項（下次展開面板就看得到）
  ovelo-cli timer <分鐘> | stop                     計時器開始倒數（1–600 分鐘）或停止；計時器模組要放在某個模式裡
  ovelo-cli widget <名稱> [--text t] [--sub t] [--title t] [--value 0~1] [--badge t] [--notify t] [--danger]
                                                    更新外掛區塊 widget-<名稱> 的內容（見 docs/plugins.md）
  ovelo-cli hook                                    Claude Code hooks 用（從 stdin 讀事件）
  ovelo-cli statusline                              Claude Code status line 用（從 stdin 讀資料）

選項：
  --danger    紅點（警告），預設是強調色
  --ms <n>    顯示多久，500 到 30000 毫秒，預設 3000
  --sticky    一直停留，直到你把滑鼠移到膠囊上展開面板看過為止

範例：
  ovelo-cli notify \"Claude 任務完成\"
  ovelo-cli notify \"建置失敗\" --danger --ms 5000";

/// `ovelo-cli --help`，或指令後面直接接 --help。
fn wants_help(args: &[String]) -> bool {
    let help = |a: &String| a == "-h" || a == "--help";
    args.first().is_some_and(|a| help(a) || a == "help") || args.get(1).is_some_and(help)
}

fn parse_args(args: &[String]) -> Result<Request, String> {
    match args.first().map(String::as_str) {
        Some("ping") if args.len() == 1 => Ok(Request::Ping),
        Some("ping") => Err("ping 後面不用接東西".into()),
        Some("notify") => {
            let mut text: Option<String> = None;
            let mut danger = false;
            let mut duration_ms = DEFAULT_DURATION_MS;
            let mut rest = args[1..].iter();
            while let Some(a) = rest.next() {
                match a.as_str() {
                    "--danger" => danger = true,
                    "--sticky" => duration_ms = 0,
                    "--ms" => {
                        let v = rest.next().ok_or("--ms 後面要接毫秒數")?;
                        let ms: i64 = v.parse().map_err(|_| format!("--ms 的值「{v}」不是整數"))?;
                        if ms != 0 && !(MIN_DURATION_MS..=MAX_DURATION_MS).contains(&ms) {
                            return Err(format!("--ms 請填 {MIN_DURATION_MS} 到 {MAX_DURATION_MS}；要一直停留請用 --sticky"));
                        }
                        duration_ms = ms as u32;
                    }
                    s if s.starts_with("--") => return Err(format!("不認得的選項 {s}")),
                    s if text.is_none() => text = Some(s.to_owned()),
                    s => return Err(format!("多了一個參數「{s}」；文字有空白時請用引號包起來")),
                }
            }
            let text = text.filter(|t| !t.trim().is_empty()).ok_or("notify 需要通知文字，例如 ovelo-cli notify \"完成\"")?;
            Ok(Request::Notify(Notice { text, danger, duration_ms }))
        }
        Some("timer") => {
            let arg = args.get(1).ok_or("timer 後面要接分鐘數或 stop，例如 ovelo-cli timer 25")?;
            if let Some(extra) = args.get(2) {
                return Err(format!("多了一個參數「{extra}」"));
            }
            let body = if arg == "stop" {
                "stop = true".to_owned()
            } else {
                let m: u32 = arg.parse().map_err(|_| format!("「{arg}」不是分鐘數"))?;
                if !(1..=600).contains(&m) {
                    return Err("分鐘數請填 1 到 600".into());
                }
                format!("minutes = {m}")
            };
            let data = ovelo_api::config::parse(&body).map_err(|e| e.to_string())?;
            Ok(Request::Send { module: "timer".into(), data })
        }
        Some("widget") => {
            let name = args.get(1).filter(|n| !n.starts_with("--")).ok_or("widget 後面要接名稱，例如 ovelo-cli widget weather --text 23°C")?;
            let module = format!("widget-{name}");
            if !ovelo_widget::logic::valid_name(&module) {
                return Err(format!("外掛名稱「{name}」只能用小寫英文、數字和 -"));
            }
            let mut body = String::new();
            let mut danger = None;
            let mut rest = args[2..].iter();
            while let Some(a) = rest.next() {
                let key = match a.as_str() {
                    "--danger" => {
                        danger = Some(true);
                        continue;
                    }
                    "--text" | "--sub" | "--title" | "--badge" | "--notify" | "--value" => &a[2..],
                    s => return Err(format!("不認得的選項 {s}")),
                };
                let v = rest.next().ok_or(format!("{a} 後面要接值"))?;
                if key == "text" {
                    // 新的主要內容沒說是警示就回到一般顏色：上次「失敗」的紅色不會留到這次「通過」
                    danger = danger.or(Some(false));
                }
                if key == "value" {
                    let n = v.parse().ok().filter(|n: &f64| n.is_finite()).ok_or_else(|| format!("--value 的值「{v}」不是數字"))?;
                    body.push_str(&format!("value = {n:?}\n"));
                } else {
                    // 先截短：區塊只留這麼多字，太長的請求也送不出去
                    let v: String = v.chars().take(ovelo_widget::logic::MAX_FIELD).collect();
                    body.push_str(&format!("{key} = {}\n", ipc::toml_string(&v)));
                }
            }
            if let Some(d) = danger {
                body.push_str(&format!("danger = {d}\n"));
            }
            if body.is_empty() {
                return Err("widget 至少要給一個選項，例如 --text".into());
            }
            let data = ovelo_api::config::parse(&body).map_err(|e| e.to_string())?;
            Ok(Request::Send { module, data })
        }
        None => Err(String::new()),
        Some(other) => Err(format!("不認得的指令「{other}」")),
    }
}

/// 讀 stdin（Claude Code 傳來的 JSON），最多 1 MB。
fn read_stdin_json() -> Option<json::Json> {
    let mut buf = Vec::new();
    std::io::stdin().take(1 << 20).read_to_end(&mut buf).ok()?;
    json::parse(&decode_text(&buf)).ok()
}

/// Claude Code（Node）送的是 UTF-8；但從 Windows PowerShell 手動測試時可能帶 BOM 或是 UTF-16，都接受。
fn decode_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        return String::from_utf16_lossy(&units);
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}

fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// 記下最後一次被 Claude Code 呼叫的狀況，排查「為什麼沒反應」用。
/// 每種指令只有一個檔案、每次覆寫，不會越長越大：%LOCALAPPDATA%\Ovelo\last-<指令>.txt
fn record_last(kind: &str, summary: &str) {
    let Some(base) = std::env::var_os("LOCALAPPDATA") else { return };
    let dir = std::path::PathBuf::from(base).join("Ovelo");
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join(format!("last-{kind}.txt")), format!("unix={}\n{summary}\n", now_unix()));
}

fn ipc_outcome(r: &Result<String, ClientError>) -> &str {
    match r {
        Ok(reply) => reply,
        Err(ClientError::NotRunning) => "Ovelo 沒有在執行",
        Err(ClientError::Io(_)) => "連線失敗",
    }
}

/// Claude Code hook：決定要不要通知，送出後一律結束代碼 0。
fn run_hook() -> ! {
    let j = read_stdin_json();
    let event = j.as_ref().and_then(|j| j.str(&["hook_event_name"])).unwrap_or("（讀不到事件）").to_owned();
    let outcome = match j.as_ref().and_then(claude::hook_notice) {
        Some(notice) => {
            let text = notice.text.clone();
            format!("通知「{text}」：{}", ipc_outcome(&ipc::send(&Request::Notify(notice))))
        }
        None => "不需要通知".into(),
    };
    if let Some(req) = j.as_ref().and_then(claude::activity_request) {
        let _ = ipc::send(&req);
    }
    record_last("hook", &format!("event={event}\n{outcome}"));
    std::process::exit(0);
}

/// Claude Code status line：把用量送給 Ovelo，並印出狀態列文字。
fn run_statusline() -> ! {
    match read_stdin_json() {
        Some(j) => {
            let outcome = match claude::usage_request(&j, now_unix()) {
                Some(req) => format!("送出用量：{}", ipc_outcome(&ipc::send(&req))),
                None => "沒有 rate_limits（不是訂閱方案，或這個工作階段還沒有回應過）".into(),
            };
            let text = claude::status_text(&j);
            record_last("statusline", &format!("{outcome}\n顯示：{text}"));
            println!("{text}");
        }
        None => record_last("statusline", "讀不到 stdin 的 JSON"),
    }
    std::process::exit(0);
}

/// 把 `text` 加成備忘錄檔案的最後一項。讀不懂原本的內容就不寫：記事本可能存成 UTF-16，
/// 直接接上 UTF-8 會把檔案弄壞。
fn append_memo(path: &std::path::Path, text: &str) -> Result<(), String> {
    use std::io::ErrorKind;
    let existing = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        Err(e) if e.kind() == ErrorKind::InvalidData => {
            return Err(format!("沒有加入：{} 不是 UTF-8。請用記事本另存新檔，編碼選 UTF-8", path.display()));
        }
        Err(e) => return Err(format!("沒有加入：讀不到 {}：{e}", path.display())),
    };
    let line = ovelo_memo::append_line(&existing, text);
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, line.as_bytes()))
        .map_err(|e| format!("寫入 {} 失敗：{e}", path.display()))
}

/// 多行文字接成一行：檔案裡一行就是一項。
fn one_line(text: &str) -> String {
    text.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ")
}

/// 在備忘錄（memo.txt）最後加一項。直接寫檔，不經過 Ovelo：沒在執行也能記，備忘錄模組展開時會重讀。
fn run_memo(args: &[String]) -> ! {
    if matches!(args, [a] if a == "-h" || a == "--help") {
        println!("{USAGE}");
        std::process::exit(0);
    }
    let text = one_line(&args.join(" "));
    if text.is_empty() {
        eprintln!("memo 需要文字，例如：ovelo-cli memo \"買牛奶\"");
        std::process::exit(1);
    }
    let path = ovelo_memo::path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    match append_memo(&path, &text) {
        Ok(()) => {
            // Ovelo 開著的話請備忘錄模組重讀（面板開著或在儀表板上時馬上看到）；沒開或失敗都不影響結果
            if let Ok(data) = ovelo_api::config::parse("reload = true") {
                let _ = ipc::send(&Request::Send { module: "memo".into(), data });
            }
            println!("ok 已加入備忘錄：{text}");
            std::process::exit(0);
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("hook") => run_hook(),
        Some("statusline") => run_statusline(),
        Some("memo") => run_memo(&args[1..]),
        _ => {}
    }
    if wants_help(&args) {
        println!("{USAGE}");
        return;
    }
    let req = match parse_args(&args) {
        Ok(r) => r,
        Err(e) => {
            // 不接整份用法：錯誤訊息會被擠到畫面上面看不到
            if e.is_empty() {
                eprintln!("{USAGE}");
            } else {
                eprintln!("{e}\n用 ovelo-cli --help 看所有用法");
            }
            std::process::exit(1);
        }
    };
    match ipc::send(&req) {
        Ok(reply) if reply.starts_with("ok") => println!("{reply}"),
        Ok(reply) => {
            eprintln!("{reply}");
            std::process::exit(1);
        }
        Err(ClientError::NotRunning) => {
            eprintln!("Ovelo 沒有在執行");
            std::process::exit(2);
        }
        Err(ClientError::Io(e)) => {
            eprintln!("無法連線到 Ovelo：{e}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn parses_notify_options() {
        assert_eq!(
            parse_args(&args(&["notify", "建置失敗", "--danger", "--ms", "5000"])),
            Ok(Request::Notify(Notice { text: "建置失敗".into(), danger: true, duration_ms: 5000 }))
        );
        assert_eq!(
            parse_args(&args(&["notify", "完成"])),
            Ok(Request::Notify(Notice { text: "完成".into(), danger: false, duration_ms: DEFAULT_DURATION_MS }))
        );
        assert_eq!(parse_args(&args(&["ping"])), Ok(Request::Ping));
        let Ok(Request::Send { module, data }) = parse_args(&args(&["timer", "25"])) else { panic!() };
        assert_eq!((module.as_str(), data.int("minutes")), ("timer", Ok(Some(25))));
        assert!(matches!(parse_args(&args(&["timer", "stop"])), Ok(Request::Send { .. })));
        assert!(parse_args(&args(&["timer", "0"])).unwrap_err().contains("1 到 600"));
        assert!(parse_args(&args(&["timer", "abc"])).unwrap_err().contains("不是"));
        let Ok(Request::Send { module, data }) =
            parse_args(&args(&["widget", "cpu", "--text", "37%", "--value", "0.37", "--danger"]))
        else {
            panic!()
        };
        assert_eq!(module, "widget-cpu");
        assert_eq!(data.str("text"), Ok(Some("37%")));
        assert_eq!(data.float("value"), Ok(Some(0.37)));
        assert_eq!(data.bool("danger"), Ok(Some(true)));
        // 新的內容沒加 --danger 就回到一般顏色；只更新進度或說明時顏色不變
        for (options, danger) in [
            (&["--text", "通過"][..], Some(false)),
            (&["--danger", "--text", "失敗"], Some(true)),
            (&["--text", "失敗", "--danger"], Some(true)),
            (&["--value", "0.5", "--sub", "一半"], None),
            (&["--danger"], Some(true)),
        ] {
            let Ok(Request::Send { data, .. }) = parse_args(&args(&[&["widget", "cpu"], options].concat())) else {
                panic!("{options:?}")
            };
            assert_eq!(data.bool("danger").unwrap(), danger, "{options:?}");
        }
        assert!(parse_args(&args(&["widget", "Bad", "--text", "x"])).is_err());
        assert!(parse_args(&args(&["widget", "cpu"])).is_err());
    }

    #[test]
    fn explains_mistakes() {
        assert!(parse_args(&args(&["notify"])).unwrap_err().contains("需要"));
        assert!(parse_args(&args(&["notify", "a", "b"])).unwrap_err().contains("引號"));
        assert!(parse_args(&args(&["notify", "a", "--ms"])).unwrap_err().contains("毫秒"));
        assert!(parse_args(&args(&["notify", "a", "--ms", "x"])).unwrap_err().contains("不是整數"));
        assert!(parse_args(&args(&["notify", "a", "--loud"])).unwrap_err().contains("--loud"));
        assert!(parse_args(&args(&["fly"])).unwrap_err().contains("fly"));
        assert_eq!(parse_args(&args(&[])), Err(String::new()));
        assert!(parse_args(&args(&["notify", " "])).unwrap_err().contains("需要"));
        assert!(parse_args(&args(&["notify", "a", "--ms", "99"])).unwrap_err().contains("--ms 請填 500 到 30000"));
        assert!(parse_args(&args(&["notify", "a", "--ms", "0"])).is_ok(), "0 和 --sticky 一樣");
        assert!(parse_args(&args(&["ping", "x"])).unwrap_err().contains("ping"));
        assert!(parse_args(&args(&["timer", "5", "x"])).unwrap_err().contains("「x」"));
        assert!(parse_args(&args(&["widget", "a", "--value", "nan"])).unwrap_err().contains("「nan」不是數字"));
    }

    #[test]
    fn help_works_alone_and_after_a_command() {
        for a in [&["--help"][..], &["-h"], &["help"], &["notify", "--help"], &["widget", "-h"]] {
            assert!(wants_help(&args(a)), "{a:?}");
        }
        assert!(!wants_help(&args(&["notify", "help"])));
        assert!(!wants_help(&args(&["widget", "a", "--text", "--help"])));
    }

    #[test]
    fn long_widget_text_is_shortened_to_fit_in_one_request() {
        let long = "\u{1F389}".repeat(5000);
        let req = parse_args(&args(&["widget", "a", "--text", &long, "--sub", &long, "--title", &long, "--badge", &long, "--notify", &long])).unwrap();
        assert!(ipc::encode(&req).len() < ipc::MAX_MESSAGE);
    }

    #[test]
    fn memo_is_one_line_and_never_corrupts_the_file() {
        assert_eq!(one_line("第一行\r\n\n  第二行\n"), "第一行 第二行");
        assert_eq!(one_line(" \n "), "");

        let path = std::env::temp_dir().join(format!("ovelo-cli-memo-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&path);
        append_memo(&path, "甲").unwrap();
        append_memo(&path, "乙").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "- [ ] 甲\r\n- [ ] 乙\r\n");

        // 記事本存成 UTF-16：不寫，原本的內容一個位元組都不變
        let utf16: Vec<u8> = "\u{feff}- [ ] 甲\r\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        std::fs::write(&path, &utf16).unwrap();
        assert!(append_memo(&path, "乙").unwrap_err().contains("UTF-8"));
        assert_eq!(std::fs::read(&path).unwrap(), utf16);
        let _ = std::fs::remove_file(&path);
    }
}
