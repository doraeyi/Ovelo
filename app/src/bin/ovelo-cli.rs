//! ovelo-cli：從指令列或腳本叫執行中的 Ovelo 做事。
//!
//! 用法：
//!   ovelo-cli notify <文字> [--danger] [--ms <毫秒>]
//!   ovelo-cli ping
//!
//! 結束代碼：0 成功、1 參數或請求錯誤、2 Ovelo 沒有在執行。
//!
//! 為什麼不直接用 ovelo.exe：ovelo.exe 是視窗程式，PowerShell 執行它時不會等它結束，
//! 也看不到錯誤訊息；這個主控台程式會等回應並印出結果，Claude Code 的 hooks 等腳本也能判斷成功與否。

#[path = "../ipc.rs"]
mod ipc;

use ipc::{ClientError, DEFAULT_DURATION_MS, Notice, Request};

const USAGE: &str = "用法：
  ovelo-cli notify <文字> [--danger] [--ms <毫秒>]   讓膠囊顯示一則通知
  ovelo-cli ping                                    確認 Ovelo 是否在執行

選項：
  --danger    紅點（警告），預設是強調色
  --ms <n>    顯示多久，500 到 30000 毫秒，預設 3000

範例：
  ovelo-cli notify \"Claude 任務完成\"
  ovelo-cli notify \"建置失敗\" --danger --ms 5000";

fn parse_args(args: &[String]) -> Result<Request, String> {
    match args.first().map(String::as_str) {
        Some("ping") if args.len() == 1 => Ok(Request::Ping),
        Some("notify") => {
            let mut text: Option<String> = None;
            let mut danger = false;
            let mut duration_ms = DEFAULT_DURATION_MS;
            let mut rest = args[1..].iter();
            while let Some(a) = rest.next() {
                match a.as_str() {
                    "--danger" => danger = true,
                    "--ms" => {
                        let v = rest.next().ok_or("--ms 後面要接毫秒數")?;
                        duration_ms = v.parse().map_err(|_| format!("--ms 的值「{v}」不是數字"))?;
                    }
                    s if s.starts_with("--") => return Err(format!("不認得的選項 {s}")),
                    s if text.is_none() => text = Some(s.to_owned()),
                    s => return Err(format!("多了一個參數「{s}」；文字有空白時請用引號包起來")),
                }
            }
            let text = text.ok_or("notify 需要通知文字")?;
            Ok(Request::Notify(Notice { text, danger, duration_ms }))
        }
        Some("-h" | "--help" | "help") | None => Err(String::new()),
        Some(other) => Err(format!("不認得的指令「{other}」")),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let req = match parse_args(&args) {
        Ok(r) => r,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("{e}\n");
            }
            eprintln!("{USAGE}");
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
    }

    #[test]
    fn explains_mistakes() {
        assert!(parse_args(&args(&["notify"])).unwrap_err().contains("需要"));
        assert!(parse_args(&args(&["notify", "a", "b"])).unwrap_err().contains("引號"));
        assert!(parse_args(&args(&["notify", "a", "--ms"])).unwrap_err().contains("毫秒"));
        assert!(parse_args(&args(&["notify", "a", "--ms", "x"])).unwrap_err().contains("不是數字"));
        assert!(parse_args(&args(&["notify", "a", "--loud"])).unwrap_err().contains("--loud"));
        assert!(parse_args(&args(&["fly"])).unwrap_err().contains("fly"));
        assert_eq!(parse_args(&args(&[])), Err(String::new()));
    }
}
