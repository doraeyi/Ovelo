//! 手動測試：向執行中的傳統版 Outlook 讀今天接下來的會議並印出來。
//! `cargo run -p ovelo-outlook --example outlook_probe`

fn main() {
    let start = std::time::Instant::now();
    let result = ovelo_outlook::probe();
    println!("{result}\n耗時 {} ms", start.elapsed().as_millis());
}
