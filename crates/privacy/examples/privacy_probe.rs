//! 手動測試：印出現在正在用麥克風／鏡頭的程式。`cargo run -p ovelo-privacy --example privacy_probe`

fn main() {
    let start = std::time::Instant::now();
    let u = ovelo_privacy::probe();
    println!("麥克風：{:?}\n鏡頭：{:?}\n掃描耗時 {} µs", u.mic, u.cam, start.elapsed().as_micros());
    println!("麥克風靜音：{:?}", ovelo_privacy::probe_mute());
}
