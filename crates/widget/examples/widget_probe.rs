//! 手動測試外掛行程：`cargo run -p ovelo-widget --example widget_probe -- "<指令>" [毫秒]`
//! 會送 shown 與 click 事件給外掛，印出收到的內容與結束原因。

use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        eprintln!("用法：widget_probe \"<指令>\" [毫秒]");
        std::process::exit(1);
    };
    let ms = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(1500);
    let t = std::time::Instant::now();
    match ovelo_widget::probe(cmd, Duration::from_millis(ms), &[r#"{"event":"shown"}"#, r#"{"event":"click","x":10,"y":10,"w":240,"h":84}"#]) {
        Ok((u, exited)) => println!("{u:#?}\nexited = {exited:?}\n({} ms)", t.elapsed().as_millis()),
        Err(e) => println!("啟動失敗：{e}"),
    }
}
