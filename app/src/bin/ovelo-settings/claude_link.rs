//! 「連接 Claude Code」：把 Ovelo 的 hook 與 status line 寫進 Claude Code 的 `settings.json`，或拿掉。
//!
//! - 連接：`Stop`、`Notification` 各加一組執行 `ovelo-cli.exe hook` 的 hook；沒有 status line 時設成
//!   `ovelo-cli.exe statusline`。**已經有別的 status line 就不動**（只能有一個，不搶使用者的）。
//! - 中斷：只拿掉指向 ovelo-cli 的項目，使用者其他的 hook 原封不動。
//! - 每次寫入前先把原檔備份成 `settings.json.ovelo-backup`，再寫到暫存檔、改名取代，寫一半當機也不會壞掉。
//! - 讀不懂的檔案（不是合法 JSON）一律不碰。
//!
//! 只需要「照原順序讀、改幾個鍵、照原順序寫回」，自己寫一個保留原始文字的小 JSON 樹（約 150 行），
//! 不引入 serde_json（CLAUDE.md 第 5 節）。數字與字串保留原本的寫法，寫回時用和 Claude Code 相同的
//! 兩格縮排，Claude Code 自己寫的檔案改完只有 Ovelo 那幾行不同。

use std::path::{Path, PathBuf};

use windows::Win32::Storage::FileSystem::GetShortPathNameW;
use windows::core::HSTRING;

/// JSON 值。數字與字串保留原文（字串是引號內未解碼的文字），寫回時不會改變寫法。
#[derive(Clone, Debug, PartialEq)]
enum V {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<V>),
    Obj(Vec<(String, V)>),
}

impl V {
    fn get(&self, key: &str) -> Option<&V> {
        match self {
            V::Obj(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        match self {
            V::Obj(m) => m.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn remove(&mut self, key: &str) {
        if let V::Obj(m) = self {
            m.retain(|(k, _)| k != key);
        }
    }

    /// 設定鍵的值：已經有就原位置取代，沒有就加在最後。
    fn set(&mut self, key: &str, v: V) {
        if let V::Obj(m) = self {
            match m.iter_mut().find(|(k, _)| k == key) {
                Some((_, old)) => *old = v,
                None => m.push((key.to_owned(), v)),
            }
        }
    }

    /// 字串的實際內容（解開跳脫字元）。
    fn text(&self) -> Option<String> {
        let V::Str(raw) = self else { return None };
        let mut out = String::with_capacity(raw.len());
        let mut it = raw.chars();
        while let Some(c) = it.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match it.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                'b' => out.push('\u{8}'),
                'f' => out.push('\u{c}'),
                'u' => {
                    let hex: String = it.by_ref().take(4).collect();
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?).unwrap_or('\u{fffd}'));
                }
                other => out.push(other),
            }
        }
        Some(out)
    }

    fn string(s: &str) -> V {
        let mut raw = String::with_capacity(s.len());
        for c in s.chars() {
            match c {
                '"' => raw.push_str("\\\""),
                '\\' => raw.push_str("\\\\"),
                '\n' => raw.push_str("\\n"),
                c if (c as u32) < 0x20 => raw.push_str(&format!("\\u{:04x}", c as u32)),
                c => raw.push(c),
            }
        }
        V::Str(raw)
    }
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn eat(&mut self, b: u8) -> Result<(), String> {
        self.ws();
        if self.s.get(self.i) == Some(&b) {
            self.i += 1;
            Ok(())
        } else {
            Err(format!("第 {} 個字元附近應該是 '{}'", self.i, b as char))
        }
    }

    fn raw_string(&mut self) -> Result<String, String> {
        self.eat(b'"')?;
        let start = self.i;
        while self.i < self.s.len() {
            match self.s[self.i] {
                b'\\' => self.i += 2,
                b'"' => {
                    let raw = std::str::from_utf8(&self.s[start..self.i]).map_err(|e| e.to_string())?.to_owned();
                    self.i += 1;
                    return Ok(raw);
                }
                _ => self.i += 1,
            }
        }
        Err("字串沒有結束".into())
    }

    fn value(&mut self) -> Result<V, String> {
        self.ws();
        match self.s.get(self.i).copied() {
            Some(b'{') => {
                self.i += 1;
                let mut m = Vec::new();
                self.ws();
                if self.s.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    return Ok(V::Obj(m));
                }
                loop {
                    let k = self.raw_string()?;
                    self.eat(b':')?;
                    m.push((k, self.value()?));
                    self.ws();
                    match self.s.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(V::Obj(m));
                        }
                        _ => return Err(format!("第 {} 個字元附近缺少 ',' 或 '}}'", self.i)),
                    }
                }
            }
            Some(b'[') => {
                self.i += 1;
                let mut a = Vec::new();
                self.ws();
                if self.s.get(self.i) == Some(&b']') {
                    self.i += 1;
                    return Ok(V::Arr(a));
                }
                loop {
                    a.push(self.value()?);
                    self.ws();
                    match self.s.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(V::Arr(a));
                        }
                        _ => return Err(format!("第 {} 個字元附近缺少 ',' 或 ']'", self.i)),
                    }
                }
            }
            Some(b'"') => Ok(V::Str(self.raw_string()?)),
            Some(b't') if self.s[self.i..].starts_with(b"true") => {
                self.i += 4;
                Ok(V::Bool(true))
            }
            Some(b'f') if self.s[self.i..].starts_with(b"false") => {
                self.i += 5;
                Ok(V::Bool(false))
            }
            Some(b'n') if self.s[self.i..].starts_with(b"null") => {
                self.i += 4;
                Ok(V::Null)
            }
            Some(b'-' | b'0'..=b'9') => {
                let start = self.i;
                while self.i < self.s.len() && matches!(self.s[self.i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                    self.i += 1;
                }
                Ok(V::Num(String::from_utf8_lossy(&self.s[start..self.i]).into_owned()))
            }
            _ => Err(format!("第 {} 個字元看不懂", self.i)),
        }
    }
}

fn parse(text: &str) -> Result<V, String> {
    let mut p = Parser { s: text.as_bytes(), i: 0 };
    let v = p.value()?;
    p.ws();
    if p.i != p.s.len() {
        return Err("JSON 後面還有多餘的內容".into());
    }
    if !matches!(v, V::Obj(_)) {
        return Err("最外層不是物件".into());
    }
    Ok(v)
}

/// 和 `JSON.stringify(v, null, 2)` 相同的格式。
fn write(v: &V, depth: usize, out: &mut String) {
    let pad = |out: &mut String, d: usize| out.extend(std::iter::repeat_n("  ", d));
    match v {
        V::Null => out.push_str("null"),
        V::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        V::Num(n) => out.push_str(n),
        V::Str(s) => {
            out.push('"');
            out.push_str(s);
            out.push('"');
        }
        V::Arr(a) if a.is_empty() => out.push_str("[]"),
        V::Obj(m) if m.is_empty() => out.push_str("{}"),
        V::Arr(a) => {
            out.push_str("[\n");
            for (k, x) in a.iter().enumerate() {
                pad(out, depth + 1);
                write(x, depth + 1, out);
                out.push_str(if k + 1 < a.len() { ",\n" } else { "\n" });
            }
            pad(out, depth);
            out.push(']');
        }
        V::Obj(m) => {
            out.push_str("{\n");
            for (k, (key, x)) in m.iter().enumerate() {
                pad(out, depth + 1);
                out.push('"');
                out.push_str(key);
                out.push_str("\": ");
                write(x, depth + 1, out);
                out.push_str(if k + 1 < m.len() { ",\n" } else { "\n" });
            }
            pad(out, depth);
            out.push('}');
        }
    }
}

// ── Ovelo 的項目 ────────────────────────────────────────

/// Ovelo 加的 hook 事件：完成（Stop）與需要回應（Notification），見 docs/claude-code.md。
const EVENTS: [&str; 2] = ["Stop", "Notification"];

fn same_path(a: &str, b: &str) -> bool {
    a.replace('\\', "/").eq_ignore_ascii_case(&b.replace('\\', "/"))
}

/// 這行指令只執行 ovelo-cli（任何位置，含舊的安裝位置）時，回傳後面的參數。
/// 和別的指令串在一起的是使用者自己寫的，不算。
fn cli_args(command: &str) -> Option<String> {
    let c = command.to_ascii_lowercase();
    let (before, after) = c.rsplit_once("ovelo-cli")?;
    if before.contains(['|', ';', '&', '>', '<', '\n']) {
        return None;
    }
    Some(after.trim_start_matches(".exe").trim_start_matches(['"', '\'']).trim().to_owned())
}

/// 是不是 Ovelo 加的 hook handler：執行 `ovelo-cli hook`。
/// 使用者自己寫的 `ovelo-cli notify …` 之類的 hook 不算，不能拿掉。
fn is_ovelo_handler(v: &V) -> bool {
    let Some(inline) = v.get("command").and_then(V::text).and_then(|c| cli_args(&c)) else { return false };
    match v.get("args") {
        Some(V::Arr(a)) => inline.is_empty() && a.first().and_then(V::text).as_deref() == Some("hook"),
        _ => inline == "hook",
    }
}

fn is_ovelo_status_line(v: &V) -> bool {
    v.get("command").and_then(V::text).and_then(|c| cli_args(&c)).as_deref() == Some("statusline")
}

/// status line 的指令。Claude Code 把整行交給 Git Bash 執行，沒裝就用 PowerShell，所以路徑有空白或括號時
/// （例如使用者名稱有空白）不能直接寫：先換成資料夾的 8.3 短路徑，兩種 shell 都能執行；
/// 磁碟沒有短路徑時加引號，這時只有 Git Bash 能執行。
fn status_command(cli: &str) -> String {
    let plain = |p: &str| p.chars().all(|c| c.is_alphanumeric() || "/:._-~+".contains(c));
    if plain(cli) {
        return format!("{cli} statusline");
    }
    match short_folder(cli) {
        Some(short) if plain(&short) => format!("{short} statusline"),
        _ => format!("\"{cli}\" statusline"),
    }
}

/// 把資料夾換成短路徑，檔名不變（之後靠檔名認出是 Ovelo 的項目）。
fn short_folder(cli: &str) -> Option<String> {
    let (folder, name) = cli.rsplit_once('/')?;
    let mut buf = [0u16; 1024];
    let len = unsafe { GetShortPathNameW(&HSTRING::from(folder.replace('/', "\\")), Some(&mut buf)) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    Some(format!("{}/{name}", String::from_utf16_lossy(&buf[..len]).replace('\\', "/")))
}

fn handler(cli: &str) -> V {
    V::Obj(vec![
        ("type".into(), V::string("command")),
        ("command".into(), V::string(cli)),
        ("args".into(), V::Arr(vec![V::string("hook")])),
        ("timeout".into(), V::Num("5".into())),
    ])
}

/// 這個事件有沒有一組正確格式（`{ "hooks": [ … ] }`）、指向目前這個 ovelo-cli 的 hook。
fn has_hook(root: &V, event: &str, cli: &str) -> bool {
    let Some(V::Arr(groups)) = root.get("hooks").and_then(|h| h.get(event)) else { return false };
    groups.iter().any(|g| match g.get("hooks") {
        Some(V::Arr(hs)) => hs.iter().any(|h| {
            h.get("command").and_then(V::text).is_some_and(|c| same_path(&c, cli))
                && matches!(h.get("args"), Some(V::Arr(a)) if a.first().and_then(V::text).as_deref() == Some("hook"))
        }),
        _ => false,
    })
}

/// 拿掉所有 Ovelo 的 hook 與 status line。只動 Ovelo 的項目；拿完變空的分組、事件、`hooks` 一併拿掉。
/// 也會清掉格式寫錯、直接放在事件陣列裡（少了外層 `"hooks"`）的 Ovelo handler。
fn remove_ovelo(root: &mut V) {
    if let Some(hooks) = root.get_mut("hooks") {
        if let V::Obj(events) = hooks {
            for (_, groups) in events.iter_mut() {
                let V::Arr(list) = groups else { continue };
                list.retain_mut(|g| {
                    if is_ovelo_handler(g) {
                        return false;
                    }
                    if let Some(V::Arr(hs)) = g.get_mut("hooks") {
                        let before = hs.len();
                        hs.retain(|h| !is_ovelo_handler(h));
                        return !(hs.is_empty() && before > 0);
                    }
                    true
                });
            }
            events.retain(|(_, g)| !matches!(g, V::Arr(a) if a.is_empty()));
        }
        if matches!(hooks, V::Obj(m) if m.is_empty()) {
            root.remove("hooks");
        }
    }
    if root.get("statusLine").is_some_and(is_ovelo_status_line) {
        root.remove("statusLine");
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// hook 與 status line 都指向目前這個 ovelo-cli。
    Connected,
    /// hook 已連接，但 status line 是別的程式的（沒有用量，只有提醒；可改開「主動查詢用量」）。
    HooksOnly,
    NotConnected,
    /// 沒有 `.claude` 資料夾：這台電腦沒用過 Claude Code。
    NoClaude,
    /// settings.json 不是合法 JSON：不碰它。
    Unreadable,
    /// 設定視窗旁邊找不到 ovelo-cli.exe（hook 要執行它）。
    NoCli,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Connected => "Claude Code：已連接",
            Status::HooksOnly => "Claude Code：已連接提醒",
            Status::NotConnected => "Claude Code：未連接",
            Status::NoClaude => "找不到 Claude Code",
            Status::Unreadable => "Claude Code 設定檔讀不懂",
            Status::NoCli => "找不到 ovelo-cli.exe",
        }
    }

    pub fn button(self) -> &'static str {
        match self {
            Status::Connected | Status::HooksOnly => "中斷連接",
            Status::NotConnected => "連接",
            _ => "重新檢查",
        }
    }

    pub fn tooltip(self) -> &'static str {
        match self {
            Status::Connected => "Claude 完成、需要你回應時提醒，用量從 status line 傳來。\n點一下中斷：只拿掉 Ovelo 加的項目，原檔先備份成 settings.json.ovelo-backup",
            Status::HooksOnly => "完成、需要回應的提醒已連接；status line 是別的程式在用，Ovelo 不搶，所以終端機版拿不到用量（可開「主動查詢用量」）。\n點一下中斷：只拿掉 Ovelo 加的項目",
            Status::NotConnected => "把 Ovelo 的提醒（hook）與用量（status line）加進 Claude Code 的 settings.json。\n你原本的 hook 會保留；已經有別的 status line 就不動。原檔先備份成 settings.json.ovelo-backup",
            Status::NoClaude => "這台電腦還沒用過 Claude Code（找不到 .claude 資料夾）。裝好、登入一次後再點這裡",
            Status::Unreadable => "Claude Code 的 settings.json 不是合法的 JSON，Ovelo 不會修改它。修好後再點這裡",
            Status::NoCli => "ovelo-cli.exe 要和 ovelo-settings.exe 放在同一個資料夾",
        }
    }
}

fn inspect_text(text: &str, cli: &str) -> Status {
    let Ok(root) = parse(text) else { return Status::Unreadable };
    if !EVENTS.iter().all(|e| has_hook(&root, e, cli)) {
        return Status::NotConnected;
    }
    // 要和現在會寫的指令相同：舊版寫的、有空白卻沒加引號的指令不能執行，要算沒連接，再按一次就會換掉
    let ours = |c: &str| same_path(c.trim(), &status_command(cli));
    match root.get("statusLine") {
        Some(s) if is_ovelo_status_line(s) && s.get("command").and_then(V::text).is_some_and(|c| ours(&c)) => Status::Connected,
        Some(s) if !is_ovelo_status_line(s) => Status::HooksOnly,
        _ => Status::NotConnected,
    }
}

/// 連接（`connect = true`）或中斷後的新檔案內容。
fn apply_text(text: &str, cli: &str, connect: bool) -> Result<String, String> {
    let mut root = parse(text)?;
    remove_ovelo(&mut root);
    if connect {
        if !matches!(root.get("hooks"), Some(V::Obj(_))) {
            root.set("hooks", V::Obj(Vec::new()));
        }
        let hooks = root.get_mut("hooks").expect("剛設定過");
        for event in EVENTS {
            if !matches!(hooks.get(event), Some(V::Arr(_))) {
                hooks.set(event, V::Arr(Vec::new()));
            }
            if let Some(V::Arr(groups)) = hooks.get_mut(event) {
                groups.push(V::Obj(vec![("hooks".into(), V::Arr(vec![handler(cli)]))]));
            }
        }
        if root.get("statusLine").is_none() {
            root.set(
                "statusLine",
                V::Obj(vec![("type".into(), V::string("command")), ("command".into(), V::string(&status_command(cli)))]),
            );
        }
    }
    let mut out = String::with_capacity(text.len() + 512);
    write(&root, 0, &mut out);
    if text.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

// ── 檔案 ────────────────────────────────────────────────

/// Claude Code 的設定資料夾：`CLAUDE_CONFIG_DIR`，沒設定就是 `%USERPROFILE%\.claude`。
fn claude_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    std::env::var_os("USERPROFILE").map(|h| Path::new(&h).join(".claude"))
}

/// 和 ovelo-settings.exe 同一個資料夾的 ovelo-cli.exe（用 `/`，和 Claude Code 文件的寫法一致）。
fn cli_path() -> Option<String> {
    let p = std::env::current_exe().ok()?.with_file_name("ovelo-cli.exe");
    p.is_file().then(|| p.to_string_lossy().replace('\\', "/"))
}

pub fn status() -> Status {
    let Some(dir) = claude_dir().filter(|d| d.is_dir()) else { return Status::NoClaude };
    let Some(cli) = cli_path() else { return Status::NoCli };
    match std::fs::read_to_string(dir.join("settings.json")) {
        Ok(text) => inspect_text(text.trim_start_matches('\u{feff}'), &cli),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Status::NotConnected,
        Err(_) => Status::Unreadable,
    }
}

/// 連接或中斷。成功回傳新的狀態；失敗回傳要顯示的訊息（檔案不會被改動）。
pub fn set(connect: bool) -> Result<Status, String> {
    let dir = claude_dir().filter(|d| d.is_dir()).ok_or("找不到 Claude Code 的設定資料夾（.claude）")?;
    let cli = cli_path().ok_or("找不到 ovelo-cli.exe（要和 ovelo-settings.exe 放在同一個資料夾）")?;
    let path = dir.join("settings.json");
    let (text, existed) = match std::fs::read_to_string(&path) {
        Ok(t) => (t, true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => ("{}\n".to_owned(), false),
        Err(e) => return Err(format!("讀不到 {}：{e}", path.display())),
    };
    let bom = text.starts_with('\u{feff}');
    let body = text.trim_start_matches('\u{feff}');
    let mut new = apply_text(body, &cli, connect).map_err(|e| format!("Claude Code 的 settings.json 不是合法的 JSON，沒有修改：{e}"))?;
    if bom {
        new.insert(0, '\u{feff}');
    }
    if existed {
        std::fs::copy(&path, dir.join("settings.json.ovelo-backup")).map_err(|e| format!("備份 settings.json 失敗，沒有修改：{e}"))?;
    }
    let tmp = dir.join("settings.json.ovelo-tmp");
    std::fs::write(&tmp, &new).map_err(|e| format!("寫入失敗：{e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("寫入 settings.json 失敗：{e}")
    })?;
    Ok(inspect_text(new.trim_start_matches('\u{feff}'), &cli))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLI: &str = "D:/Apps/Ovelo/ovelo-cli.exe";

    /// 仿照實際遇過的檔案：別人的 hook、Notification 裡格式寫錯的 Ovelo handler、舊位置的 status line。
    const SAMPLE: &str = r#"{
  "env": {},
  "model": "opus",
  "hooks": {
    "Stop": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "node \"C:/x/presence.mjs\"",
            "timeout": 5
          }
        ]
      },
      {
        "hooks": [
          {
            "type": "command",
            "command": "D:/Old/ovelo-cli.exe",
            "args": [
              "hook"
            ],
            "timeout": 5
          }
        ]
      }
    ],
    "Notification": [
      {
        "type": "command",
        "command": "D:/Old/ovelo-cli.exe",
        "args": [
          "hook"
        ],
        "timeout": 5
      }
    ]
  },
  "statusLine": {
    "type": "command",
    "command": "D:/Old/ovelo-cli.exe statusline"
  },
  "n": 1.50
}
"#;

    #[test]
    fn round_trip_keeps_claude_code_formatting() {
        let mut out = String::new();
        write(&parse(SAMPLE).unwrap(), 0, &mut out);
        out.push('\n');
        assert_eq!(out, SAMPLE);
    }

    #[test]
    fn connect_fixes_old_entries_and_keeps_others() {
        assert_eq!(inspect_text(SAMPLE, CLI), Status::NotConnected);
        let new = apply_text(SAMPLE, CLI, true).unwrap();
        assert_eq!(inspect_text(&new, CLI), Status::Connected);
        let root = parse(&new).unwrap();
        assert!(!new.contains("D:/Old"));
        assert!(new.contains("presence.mjs"));
        assert!(new.contains("\"n\": 1.50"));
        // Notification 只剩一組格式正確的
        let Some(V::Arr(n)) = root.get("hooks").and_then(|h| h.get("Notification")) else { panic!() };
        assert_eq!(n.len(), 1);
        assert!(n[0].get("hooks").is_some());
        // 再連一次不會重複
        assert_eq!(apply_text(&new, CLI, true).unwrap(), new);
    }

    #[test]
    fn disconnect_removes_only_ovelo() {
        let new = apply_text(SAMPLE, CLI, true).unwrap();
        let off = apply_text(&new, CLI, false).unwrap();
        assert_eq!(inspect_text(&off, CLI), Status::NotConnected);
        assert!(!off.contains("ovelo-cli"));
        assert!(off.contains("presence.mjs"));
        let root = parse(&off).unwrap();
        assert!(root.get("statusLine").is_none());
        assert!(root.get("hooks").and_then(|h| h.get("Notification")).is_none());
    }

    #[test]
    fn keeps_hooks_the_user_wrote_with_ovelo_cli() {
        let handler = |command: &str, args: Option<&str>| {
            let mut m = vec![("command".to_owned(), V::string(command))];
            if let Some(a) = args {
                m.push(("args".into(), V::Arr(vec![V::string(a), V::string("完成")])));
            }
            V::Obj(m)
        };
        for mine in [
            handler("D:/Apps/Ovelo/ovelo-cli.exe", Some("notify")),
            handler("D:/Apps/Ovelo/ovelo-cli.exe notify \"測試完成\"", None),
            handler("npm test && ovelo-cli hook", None),
            handler("ovelo-cli hook | tee log.txt", None),
            handler("ovelo-cli", None),
        ] {
            assert!(!is_ovelo_handler(&mine), "{mine:?}");
        }
        for ours in [
            handler("D:/Old/ovelo-cli.exe", Some("hook")),
            handler("D:\\Old\\ovelo-cli.exe hook", None),
            handler("\"C:/John Doe/Ovelo-CLI.exe\" hook", None),
            handler("ovelo-cli hook", None),
        ] {
            assert!(is_ovelo_handler(&ours), "{ours:?}");
        }
        assert!(is_ovelo_status_line(&handler("\"C:/John Doe/ovelo-cli.exe\" statusline", None)));
        assert!(!is_ovelo_status_line(&handler("tee a.json | ovelo-cli statusline", None)), "使用者自己組的 status line");

        // 連接再中斷，使用者的 hook 一個字都不變
        let mut text = String::new();
        let own = V::Obj(vec![("hooks".into(), V::Arr(vec![handler("ovelo-cli notify 好了", None)]))]);
        write(&V::Obj(vec![("hooks".into(), V::Obj(vec![("Stop".into(), V::Arr(vec![own]))]))]), 0, &mut text);
        let on = apply_text(&text, CLI, true).unwrap();
        assert_eq!(inspect_text(&on, CLI), Status::Connected);
        assert_eq!(apply_text(&on, CLI, false).unwrap(), text);
    }

    #[test]
    fn keeps_someone_elses_status_line() {
        let text = "{\n  \"statusLine\": {\n    \"type\": \"command\",\n    \"command\": \"ccstatus\"\n  }\n}";
        let new = apply_text(text, CLI, true).unwrap();
        assert!(new.contains("ccstatus"));
        assert_eq!(inspect_text(&new, CLI), Status::HooksOnly);
        let off = apply_text(&new, CLI, false).unwrap();
        assert_eq!(off, text);
    }

    #[test]
    fn empty_file_and_escapes() {
        let new = apply_text("{}", "C:\\A \"B\"\\ovelo-cli.exe", true).unwrap();
        assert_eq!(inspect_text(&new, "C:\\A \"B\"\\ovelo-cli.exe"), Status::Connected);
        assert_eq!(apply_text(&new, "x", false).unwrap(), "{}");
    }

    #[test]
    fn status_line_command_survives_spaces_in_the_path() {
        assert_eq!(status_command(CLI), "D:/Apps/Ovelo/ovelo-cli.exe statusline");
        assert_eq!(status_command("D:/程式/Ovelo/ovelo-cli.exe"), "D:/程式/Ovelo/ovelo-cli.exe statusline");
        // 不存在的資料夾沒有短路徑：加引號
        let spaced = "Z:/John Doe/Ovelo/ovelo-cli.exe";
        assert_eq!(status_command(spaced), "\"Z:/John Doe/Ovelo/ovelo-cli.exe\" statusline");
        let new = apply_text("{}", spaced, true).unwrap();
        assert_eq!(inspect_text(&new, spaced), Status::Connected);
        assert_eq!(apply_text(&new, spaced, false).unwrap(), "{}");
        // 舊版寫的沒有引號，不能執行：算沒連接，重新連接就會修好
        let old = new.replace("\\\"", "");
        assert!(old.contains("\"Z:/John Doe/Ovelo/ovelo-cli.exe statusline\""), "{old}");
        assert_eq!(inspect_text(&old, spaced), Status::NotConnected);
        assert_eq!(apply_text(&old, spaced, true).unwrap(), new);
    }

    #[test]
    fn short_folder_keeps_the_file_name() {
        let dir = std::env::temp_dir().join(format!("ovelo short path {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cli = format!("{}/ovelo-cli.exe", dir.to_string_lossy().replace('\\', "/"));
        let short = short_folder(&cli);
        std::fs::remove_dir(&dir).unwrap();
        // 有些磁碟關掉了短路徑，這時會拿到原本的資料夾
        assert!(short.is_some_and(|s| s.ends_with("/ovelo-cli.exe")));
        assert_eq!(short_folder("Z:/no such folder/ovelo-cli.exe"), None);
    }

    #[test]
    fn rejects_invalid_json() {
        assert!(apply_text("{ \"a\": 1, }", CLI, true).is_err());
        assert_eq!(inspect_text("not json", CLI), Status::Unreadable);
    }
}
