//! 設定檔：TOML 的常用子集，零依賴。
//!
//! 支援：註解、`[區段]` 與 `[a.b]` 巢狀區段、`key = 值`、字串（"..." 含跳脫字元、'...' 原樣）、
//! 整數（可用 `_` 分隔）、浮點數、true/false、陣列（可跨行、可有結尾逗號）。
//! 不支援（會回報清楚的錯誤）：inline table `{ }`、多行字串、日期時間、點分 key（`a.b = 1`）。
//!
//! 為什麼不用 `toml` crate：設定檔只在啟動與修改時讀一次，需要的功能很少；
//! 自己寫約 300 行、零依賴，錯誤訊息也能用繁體中文直接告訴使用者哪一行出錯。

use std::fmt;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Array(Vec<Value>),
    Table(Table),
}

impl Value {
    fn type_name(&self) -> &'static str {
        match self {
            Value::Str(_) => "字串",
            Value::Int(_) => "整數",
            Value::Float(_) => "小數",
            Value::Bool(_) => "true/false",
            Value::Array(_) => "陣列",
            Value::Table(_) => "區段",
        }
    }
}

/// 一個區段。保留原本的順序；項目很少，用 Vec 線性搜尋比 HashMap 更省記憶體也更快。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Table {
    /// 區段完整名稱，例如 `module.clock`；根區段為空字串。用於錯誤訊息。
    path: String,
    entries: Vec<(String, Value)>,
}

impl Table {
    pub fn new(path: &str) -> Self {
        Table { path: path.to_owned(), entries: Vec::new() }
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|(k, _)| k.as_str())
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 設定（或新增）一個值。例如設定視窗的預覽關掉外掛的 `command`，不真的啟動外掛。
    pub fn set(&mut self, key: &str, value: Value) {
        match self.entries.iter_mut().find(|(k, _)| k == key) {
            Some((_, v)) => *v = value,
            None => self.entries.push((key.to_owned(), value)),
        }
    }

    /// 子區段；不存在時回傳 None。
    pub fn table(&self, key: &str) -> Option<&Table> {
        match self.get(key) {
            Some(Value::Table(t)) => Some(t),
            _ => None,
        }
    }

    fn type_error(&self, key: &str, expected: &str, got: &Value) -> String {
        let section = if self.path.is_empty() { String::new() } else { format!("[{}] ", self.path) };
        format!("{section}{key} 應該是{expected}，但填的是{}", got.type_name())
    }

    pub fn str(&self, key: &str) -> Result<Option<&str>, String> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::Str(s)) => Ok(Some(s)),
            Some(v) => Err(self.type_error(key, "字串", v)),
        }
    }

    pub fn int(&self, key: &str) -> Result<Option<i64>, String> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::Int(n)) => Ok(Some(*n)),
            Some(v) => Err(self.type_error(key, "整數", v)),
        }
    }

    /// 整數也接受（`1` 視為 `1.0`）。
    pub fn float(&self, key: &str) -> Result<Option<f64>, String> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::Float(n)) => Ok(Some(*n)),
            Some(Value::Int(n)) => Ok(Some(*n as f64)),
            Some(v) => Err(self.type_error(key, "數字", v)),
        }
    }

    pub fn bool(&self, key: &str) -> Result<Option<bool>, String> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(v) => Err(self.type_error(key, " true 或 false", v)),
        }
    }

    pub fn str_array(&self, key: &str) -> Result<Option<Vec<&str>>, String> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::Array(items)) => items
                .iter()
                .map(|v| match v {
                    Value::Str(s) => Ok(s.as_str()),
                    other => Err(self.type_error(key, "字串陣列", other)),
                })
                .collect::<Result<Vec<_>, _>>()
                .map(Some),
            Some(v) => Err(self.type_error(key, "字串陣列", v)),
        }
    }

    fn insert(&mut self, key: String, value: Value, line: usize) -> Result<(), ParseError> {
        if self.get(&key).is_some() {
            return Err(ParseError { line, msg: format!("「{key}」重複定義了") });
        }
        self.entries.push((key, value));
        Ok(())
    }

    /// 取得（必要時建立）子區段。
    fn child_mut(&mut self, key: &str, line: usize) -> Result<&mut Table, ParseError> {
        let idx = match self.entries.iter().position(|(k, _)| k == key) {
            Some(i) => i,
            None => {
                let path = if self.path.is_empty() { key.to_owned() } else { format!("{}.{key}", self.path) };
                self.entries.push((key.to_owned(), Value::Table(Table::new(&path))));
                self.entries.len() - 1
            }
        };
        match &mut self.entries[idx].1 {
            Value::Table(t) => Ok(t),
            _ => Err(ParseError { line, msg: format!("「{key}」已經是一般設定值，不能再當成區段") }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    /// 從 1 開始的行號。
    pub line: usize,
    pub msg: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "第 {} 行：{}", self.line, self.msg)
    }
}

pub fn parse(src: &str) -> Result<Table, ParseError> {
    let src = src.strip_prefix('\u{FEFF}').unwrap_or(src);
    Parser { s: src.as_bytes(), i: 0, line: 1, depth: 0 }.document()
}

/// 陣列最多幾層。內容可能來自外部程式（本機 API），不限制的話會把堆疊用完、整個程式結束。
const MAX_DEPTH: usize = 16;

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    line: usize,
    /// 目前在第幾層陣列裡。
    depth: usize,
}

impl Parser<'_> {
    fn err<T>(&self, msg: impl Into<String>) -> Result<T, ParseError> {
        Err(ParseError { line: self.line, msg: msg.into() })
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let c = self.peek()?;
        self.i += 1;
        if c == b'\n' {
            self.line += 1;
        }
        Some(c)
    }

    /// 跳過同一行內的空白。
    fn skip_spaces(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.i += 1;
        }
    }

    fn skip_comment(&mut self) {
        if self.peek() == Some(b'#') {
            while !matches!(self.peek(), None | Some(b'\n')) {
                self.i += 1;
            }
        }
    }

    /// 跳過空白、換行、註解（陣列內部用）。
    fn skip_all(&mut self) {
        loop {
            match self.peek() {
                Some(b' ' | b'\t' | b'\r' | b'\n') => {
                    self.bump();
                }
                Some(b'#') => self.skip_comment(),
                _ => return,
            }
        }
    }

    /// 一行的結尾：只能剩空白與註解。
    fn end_of_line(&mut self) -> Result<(), ParseError> {
        self.skip_spaces();
        self.skip_comment();
        match self.peek() {
            None => Ok(()),
            Some(b'\r') if self.s.get(self.i + 1) == Some(&b'\n') => {
                self.i += 1;
                self.bump();
                Ok(())
            }
            Some(b'\n') => {
                self.bump();
                Ok(())
            }
            Some(_) => self.err("這一行的值後面還有多餘的內容"),
        }
    }

    fn document(mut self) -> Result<Table, ParseError> {
        let mut root = Table::new("");
        let mut path: Vec<String> = Vec::new();
        loop {
            self.skip_all();
            match self.peek() {
                None => return Ok(root),
                Some(b'[') => {
                    self.i += 1;
                    if self.peek() == Some(b'[') {
                        return self.err("不支援 [[陣列區段]]");
                    }
                    path.clear();
                    loop {
                        self.skip_spaces();
                        path.push(self.key()?);
                        self.skip_spaces();
                        match self.bump() {
                            Some(b'.') => continue,
                            Some(b']') => break,
                            _ => return self.err("區段名稱少了結尾的 ]"),
                        }
                    }
                    // 先建立區段，讓空區段也存在
                    let line = self.line;
                    let mut t = &mut root;
                    for k in &path {
                        t = t.child_mut(k, line)?;
                    }
                    self.end_of_line()?;
                }
                Some(_) => {
                    let line = self.line;
                    let key = self.key()?;
                    self.skip_spaces();
                    if self.peek() == Some(b'.') {
                        return self.err(format!("不支援點分 key「{key}.…」，請改用 [區段]"));
                    }
                    if self.bump() != Some(b'=') {
                        return self.err(format!("「{key}」後面應該接 ="));
                    }
                    self.skip_spaces();
                    let value = self.value()?;
                    let mut t = &mut root;
                    for k in &path {
                        t = t.child_mut(k, line)?;
                    }
                    t.insert(key, value, line)?;
                    self.end_of_line()?;
                }
            }
        }
    }

    fn key(&mut self) -> Result<String, ParseError> {
        match self.peek() {
            Some(b'"') => self.basic_string(),
            Some(c) if c.is_ascii_alphanumeric() || c == b'_' || c == b'-' => {
                let start = self.i;
                while matches!(self.peek(), Some(c) if c.is_ascii_alphanumeric() || c == b'_' || c == b'-') {
                    self.i += 1;
                }
                Ok(String::from_utf8_lossy(&self.s[start..self.i]).into_owned())
            }
            _ => self.err("這裡應該是設定名稱（英文、數字、_ 或 -）"),
        }
    }

    fn value(&mut self) -> Result<Value, ParseError> {
        match self.peek() {
            Some(b'"') => {
                if self.s[self.i..].starts_with(b"\"\"\"") {
                    return self.err("不支援多行字串 \"\"\"");
                }
                self.basic_string().map(Value::Str)
            }
            Some(b'\'') => self.literal_string().map(Value::Str),
            Some(b'[') if self.depth >= MAX_DEPTH => self.err("陣列包了太多層"),
            Some(b'[') => {
                self.depth += 1;
                let v = self.array();
                self.depth -= 1;
                v
            }
            Some(b'{') => self.err("不支援 inline table { }，請改用 [區段]"),
            Some(b't') if self.s[self.i..].starts_with(b"true") => {
                self.i += 4;
                Ok(Value::Bool(true))
            }
            Some(b'f') if self.s[self.i..].starts_with(b"false") => {
                self.i += 5;
                Ok(Value::Bool(false))
            }
            Some(c) if c.is_ascii_digit() || c == b'+' || c == b'-' => self.number(),
            // 常見錯誤：顏色沒加引號，# 之後被當成註解
            Some(b'#') if self.s.get(self.i + 1).is_some_and(u8::is_ascii_hexdigit) => {
                self.err("顏色要加雙引號，例如 \"#34D399\"")
            }
            None | Some(b'\n' | b'\r' | b'#') => self.err("= 後面少了值"),
            _ => self.err("看不懂這個值；字串要用雙引號包起來，例如 \"#34D399\""),
        }
    }

    fn basic_string(&mut self) -> Result<String, ParseError> {
        self.i += 1; // 開頭的 "
        let mut out = String::new();
        let mut start = self.i;
        loop {
            match self.peek() {
                None | Some(b'\n') => return self.err("字串少了結尾的雙引號"),
                Some(b'"') => {
                    out.push_str(self.slice(start, self.i));
                    self.i += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    out.push_str(self.slice(start, self.i));
                    self.i += 1;
                    let c = self.bump();
                    match c {
                        Some(b'"') => out.push('"'),
                        Some(b'\\') => out.push('\\'),
                        Some(b'n') => out.push('\n'),
                        Some(b't') => out.push('\t'),
                        Some(b'r') => out.push('\r'),
                        Some(b'u') => {
                            let hex = self.s.get(self.i..self.i + 4).and_then(|h| std::str::from_utf8(h).ok());
                            let ch = hex.and_then(|h| u32::from_str_radix(h, 16).ok()).and_then(char::from_u32);
                            match ch {
                                Some(ch) => {
                                    out.push(ch);
                                    self.i += 4;
                                }
                                None => return self.err("\\u 後面要接 4 位十六進位數字"),
                            }
                        }
                        _ => return self.err("不認得的跳脫字元；路徑請用單引號，例如 'C:\\Users'"),
                    }
                    start = self.i;
                }
                Some(_) => self.i += 1,
            }
        }
    }

    fn literal_string(&mut self) -> Result<String, ParseError> {
        self.i += 1;
        let start = self.i;
        while !matches!(self.peek(), None | Some(b'\'' | b'\n')) {
            self.i += 1;
        }
        if self.peek() != Some(b'\'') {
            return self.err("字串少了結尾的單引號");
        }
        let s = self.slice(start, self.i).to_owned();
        self.i += 1;
        Ok(s)
    }

    fn slice(&self, a: usize, b: usize) -> &str {
        // 來源是合法 UTF-8，且切點都在 ASCII 字元上
        std::str::from_utf8(&self.s[a..b]).unwrap_or_default()
    }

    fn number(&mut self) -> Result<Value, ParseError> {
        let start = self.i;
        while matches!(self.peek(), Some(c) if c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.' | b'_')) {
            self.i += 1;
        }
        let raw: String = self.slice(start, self.i).chars().filter(|&c| c != '_').collect();
        let is_float = raw.contains(['.', 'e', 'E']);
        let parsed = if is_float { raw.parse::<f64>().ok().map(Value::Float) } else { raw.parse::<i64>().ok().map(Value::Int) };
        match parsed {
            Some(v) => Ok(v),
            None => self.err(format!("「{raw}」不是合法的數字")),
        }
    }

    fn array(&mut self) -> Result<Value, ParseError> {
        let open_line = self.line;
        self.i += 1;
        let mut items = Vec::new();
        loop {
            self.skip_all();
            match self.peek() {
                Some(b']') => {
                    self.i += 1;
                    return Ok(Value::Array(items));
                }
                None => return Err(ParseError { line: open_line, msg: "陣列少了結尾的 ]".into() }),
                _ => {}
            }
            items.push(self.value()?);
            self.skip_all();
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b']') => {}
                None => return Err(ParseError { line: open_line, msg: "陣列少了結尾的 ]".into() }),
                _ => return self.err("陣列的值之間要用逗號分隔"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 本機 API 在 64 KB 堆疊的執行緒上解析外部程式送來的內容，最長 4096 位元組。
    #[test]
    fn deeply_nested_arrays_are_rejected() {
        let src = format!("a = {}", "[".repeat(4092));
        let parsed = std::thread::Builder::new().stack_size(64 * 1024).spawn(move || parse(&src)).unwrap().join().unwrap();
        assert!(parsed.unwrap_err().msg.contains("太多層"));
        assert!(parse("a = [[1, 2], [3, [4]]]").is_ok());
    }

    #[test]
    fn parses_typical_config() {
        let src = "\u{FEFF}# Ovelo 設定\n\
            [general]\n\
            hover_delay_ms = 1_20   # 註解\n\
            scale = 1.5\n\
            \n\
            [appearance]\n\
            accent = \"#34D399\"\n\
            path = 'C:\\Users\\me'\n\
            \n\
            [modules]\n\
            enabled = [\n  \"clock\", # 時鐘\n  \"media\",\n]\n\
            [module.clock]\r\n\
            hour12 = false\r\n";
        let t = parse(src).unwrap();
        let g = t.table("general").unwrap();
        assert_eq!(g.int("hover_delay_ms"), Ok(Some(120)));
        assert_eq!(g.float("scale"), Ok(Some(1.5)));
        let a = t.table("appearance").unwrap();
        assert_eq!(a.str("accent"), Ok(Some("#34D399")));
        assert_eq!(a.str("path"), Ok(Some("C:\\Users\\me")));
        assert_eq!(t.table("modules").unwrap().str_array("enabled"), Ok(Some(vec!["clock", "media"])));
        let clock = t.table("module").unwrap().table("clock").unwrap();
        assert_eq!(clock.path(), "module.clock");
        assert_eq!(clock.bool("hour12"), Ok(Some(false)));
    }

    #[test]
    fn strings_with_escapes_and_unicode() {
        let t = parse("a = \"說 \\\"嗨\\\" \\u0041\\n\"").unwrap();
        assert_eq!(t.str("a"), Ok(Some("說 \"嗨\" A\n")));
    }

    #[test]
    fn reports_line_numbers() {
        let e = parse("[general]\nx = 1\ny = \n").unwrap_err();
        assert_eq!(e.line, 3);
        let e = parse("a = 1\na = 2\n").unwrap_err();
        assert_eq!(e.line, 2);
        assert!(e.msg.contains("重複"));
        let e = parse("a = { b = 1 }").unwrap_err();
        assert!(e.msg.contains("inline"));
        let e = parse("color = #fff").unwrap_err();
        assert!(e.msg.contains("雙引號"));
        let e = parse("a.b = 1").unwrap_err();
        assert!(e.msg.contains("點分"));
        let e = parse("a = 1 2").unwrap_err();
        assert!(e.msg.contains("多餘"));
        let e = parse("a = [1,\n2").unwrap_err();
        assert_eq!(e.line, 1);
    }

    #[test]
    fn type_errors_name_the_section() {
        let t = parse("[module.clock]\nhour12 = \"yes\"").unwrap();
        let clock = t.table("module").unwrap().table("clock").unwrap();
        let e = clock.bool("hour12").unwrap_err();
        assert!(e.contains("[module.clock] hour12"), "{e}");
    }

    #[test]
    fn empty_and_comment_only() {
        assert!(parse("").unwrap().is_empty());
        assert!(parse("# 只有註解\n\n   \n").unwrap().is_empty());
        assert!(parse("[empty]\n").unwrap().table("empty").unwrap().is_empty());
    }
}
