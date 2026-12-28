//! 寫回設定檔：只換掉改動的值，其他內容（註解、空行、排版、換行字元）原樣保留，所以不需要 toml_edit 之類的 crate。
//! 只有設定視窗會寫設定檔，Ovelo 本體只讀。

/// 把 `[section]` 裡的 `key = [...]` 換成 `values`。
/// key 不存在時加在區段標題的下一行；區段不存在時加在檔案最後。陣列可以跨行、可以有註解。
#[cfg(test)]
pub fn set_array(src: &str, section: &str, key: &str, values: &[String]) -> String {
    set_raw(src, section, key, &array_text(values))
}

/// 模組清單寫成 TOML 陣列文字：["a", "b"]。
pub fn array_text(values: &[String]) -> String {
    let mut text = String::from("[");
    for (i, v) in values.iter().enumerate() {
        if i > 0 {
            text.push_str(", ");
        }
        text.push('"');
        text.push_str(v);
        text.push('"');
    }
    text.push(']');
    text
}

/// 把 `[section]` 裡 `key` 的值換成 `text`（已經寫好的 TOML 值，例如 `true`、`["a"]`）。
/// 原本的值是陣列時換掉整個陣列（可跨行）；是單一值時換到行尾註解之前，註解保留。
#[cfg_attr(not(test), allow(dead_code))] // 瀏海頁（下一步）調整單一值時用
pub fn set_raw(src: &str, section: &str, key: &str, text: &str) -> String {
    let nl = if src.contains("\r\n") { "\r\n" } else { "\n" };

    // 逐行找區段，記住每一行在原文中的起點
    let mut current = String::new();
    let mut header_end = None;
    let mut offset = 0;
    for line in src.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let t = &plain(line);
        if t.starts_with('[') && !t.starts_with("[[") {
            current = t.trim_start_matches('[').split(']').next().unwrap_or("").trim().to_owned();
            if current == section {
                header_end = Some(offset);
            }
            continue;
        }
        if current != section {
            continue;
        }
        let Some(rest) = t.strip_prefix(key) else { continue };
        if !rest.trim_start().starts_with('=') {
            continue;
        }
        // 找到 key：值從 '=' 之後第一個非空白字元開始
        let eq = start + line.find('=').expect("剛確認過");
        let begin = eq + 1 + src[eq + 1..].len() - src[eq + 1..].trim_start_matches([' ', '\t']).len();
        let end = if src[begin..].starts_with('[') {
            // 陣列：找對應的 ']'（略過字串與註解裡的括號）
            match matching_bracket(src, begin) {
                Some(close) => close + 1,
                None => continue,
            }
        } else {
            scalar_end(src, begin)
        };
        let mut out = String::with_capacity(src.len() + text.len());
        out.push_str(&src[..begin]);
        out.push_str(text);
        out.push_str(&src[end..]);
        return out;
    }
    let line = format!("{key} = {text}{nl}");
    match header_end {
        Some(at) => {
            let mut out = src.to_owned();
            // 標題是最後一行且沒有換行時先補一個
            if !out[..at].ends_with('\n') {
                out.insert_str(at, nl);
                out.insert_str(at + nl.len(), &line);
            } else {
                out.insert_str(at, &line);
            }
            out
        }
        None => {
            let mut out = src.to_owned();
            if !out.is_empty() && !out.ends_with('\n') {
                out.push_str(nl);
            }
            out.push_str(nl);
            out.push('[');
            out.push_str(section);
            out.push(']');
            out.push_str(nl);
            out.push_str(&line);
            out
        }
    }
}

/// 在檔案最後加一個區段：`[section]` 加上幾行 `key = 值`（值已寫好，例如 `"#fff"`、`["a"]`）。
pub fn add_section(src: &str, section: &str, entries: &[(&str, String)]) -> String {
    let nl = if src.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = src.to_owned();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push_str(nl);
    }
    out.push_str(nl);
    out.push('[');
    out.push_str(section);
    out.push(']');
    out.push_str(nl);
    for (key, value) in entries {
        out.push_str(key);
        out.push_str(" = ");
        out.push_str(value);
        out.push_str(nl);
    }
    out
}

/// 刪掉整個 `[section]`：標題那一行到最後一個設定（包含中間的註解）。
/// 後面隔了空行的註解是下一段的說明或還沒啟用的範例，留著。
/// 區段前面緊貼著的空行一併拿掉，免得留下一堆空行。找不到就原樣回傳。
pub fn remove_section(src: &str, section: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut skipping = false;
    // 最後一個設定之後、隔了空行的內容（多半是下一段的說明）
    let mut after = String::new();
    for line in src.split_inclusive('\n') {
        let t = &plain(line);
        if t.starts_with('[') && !t.starts_with("[[") {
            out.push_str(&std::mem::take(&mut after));
            let name = t.trim_start_matches('[').split(']').next().unwrap_or("").trim();
            skipping = name == section;
            if skipping {
                while out.ends_with("\r\n\r\n") || out.ends_with("\n\n") {
                    let cut = if out.ends_with("\r\n") { 2 } else { 1 };
                    out.truncate(out.len() - cut);
                }
                continue;
            }
        }
        if !skipping {
            out.push_str(line);
        } else if !t.is_empty() && !t.starts_with('#') {
            after.clear();
        } else if t.is_empty() || !after.is_empty() {
            after.push_str(line);
        }
    }
    out.push_str(&after);
    out
}

/// 換成最簡單的寫法再比對：`[ page."工作" ]` 是 `[page.工作]`，`"width" = 1` 是 `width = 1`，檔案開頭的 BOM 拿掉。
/// 這些寫法讀得懂，比對時也要認得，否則會多加一份：模式重複，或是「重複定義」讓整個設定檔讀不了。
fn plain(line: &str) -> String {
    let t = line.trim_start_matches('\u{FEFF}').trim();
    if t.starts_with('[')
        && let Ok(root) = ovelo_api::config::parse(t)
    {
        let mut section = &root;
        while let Some(child) = section.keys().next().and_then(|k| section.table(k)) {
            section = child;
        }
        return format!("[{}]", section.path());
    }
    match t.strip_prefix('"').and_then(|rest| rest.split_once('"')) {
        Some((key, rest)) if rest.trim_start().starts_with('=') => format!("{key}{rest}"),
        _ => t.to_owned(),
    }
}

/// TOML 字串值：加上雙引號，跳脫 `\` 與 `"`。
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// 單一值（字串、數字、true/false）的結尾：遇到字串外的 '#' 或換行為止，不含結尾空白。
#[cfg_attr(not(test), allow(dead_code))]
fn scalar_end(src: &str, begin: usize) -> usize {
    let bytes = src.as_bytes();
    let mut i = begin;
    let mut quote = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => quote = None,
            Some(b'"') if b == b'\\' => i += 1,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'#' || b == b'\r' || b == b'\n' => break,
            None => {}
        }
        i += 1;
    }
    let mut end = i.min(bytes.len());
    while end > begin && matches!(bytes[end - 1], b' ' | b'\t') {
        end -= 1;
    }
    end
}

/// `src[open]` 是 '['：回傳對應的 ']' 的位置。
#[cfg_attr(not(test), allow(dead_code))]
fn matching_bracket(src: &str, open: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let (mut depth, mut i) = (0usize, open);
    while i < bytes.len() {
        match bytes[i] {
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            q @ (b'"' | b'\'') => {
                i += 1;
                while i < bytes.len() && bytes[i] != q {
                    if q == b'"' && bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::from_table;
    use ovelo_api::config::parse;

    /// 重寫模式時，模式後面的說明不可以跟著刪掉（曾經連外掛的說明一起不見）。
    #[test]
    fn removing_a_section_keeps_the_notes_of_the_next_one() {
        let notes = "# 外掛的說明\n# [module.widget-x]\n\n# 鬧鐘的說明\n[module.alarm]\nsound = false\n";
        let page = "[page.a]\n# 自己的註解\nmodules = [\n    \"clock\",\n\n    # 陣列裡的註解\n    \"media\",\n]\n# 緊接著的註解\n";
        for nl in ["\n", "\r\n"] {
            let [src, want] = [format!("x = 1\n\n{page}\n{notes}"), format!("x = 1\n\n{notes}")].map(|s| s.replace('\n', nl));
            assert_eq!(remove_section(&src, "page.a"), want);
            // 後面沒有別的區段也一樣
            let (src, want) = (format!("x = 1{nl}{nl}[page.a]{nl}y = 2{nl}{nl}# 說明{nl}"), format!("x = 1{nl}{nl}# 說明{nl}"));
            assert_eq!(remove_section(&src, "page.a"), want);
            // 反覆存檔，空行不會越來越多
            let mut s = src.clone();
            let entries = [("y", "2".to_owned())];
            for k in 0..5 {
                let next = add_section(&remove_section(&s, "page.a"), "page.a", &entries);
                assert!(k == 0 || next == s, "{next}");
                s = next;
            }
        }
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn set_array_keeps_comments_and_layout() {
        let src = "# 頂端註解\r\n[page.work]\r\ncolor = \"#f00\"  # 紅\r\nmodules = [\"clock\", # 時鐘\r\n  \"media\"]  # 尾巴\r\n\r\n[page.fun]\r\nmodules = [\"bluetooth\"]\r\n";
        let out = set_array(src, "page.work", "modules", &ids(&["media", "clock"]));
        assert_eq!(
            out,
            "# 頂端註解\r\n[page.work]\r\ncolor = \"#f00\"  # 紅\r\nmodules = [\"media\", \"clock\"]  # 尾巴\r\n\r\n[page.fun]\r\nmodules = [\"bluetooth\"]\r\n"
        );
        // 解析回來要一樣
        let (cfg, errors) = from_table(&parse(&out).unwrap());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(cfg.pages[0].modules, ids(&["media", "clock"]));
        assert_eq!(cfg.pages[1].modules, ids(&["bluetooth"]));
    }

    #[test]
    fn set_array_only_touches_named_section() {
        let src = "[page.a]\nmodules = [\"x\"]\n[page.b]\nmodules = [\"y\"]\n";
        let out = set_array(src, "page.b", "modules", &ids(&["y", "x"]));
        assert_eq!(out, "[page.a]\nmodules = [\"x\"]\n[page.b]\nmodules = [\"y\", \"x\"]\n");
        // 括號出現在字串和註解裡也不會搞錯
        let tricky = "[modules]\nenabled = [\"a]\", # ] 註解\n \"b\"]\nx = 1\n";
        assert_eq!(set_array(tricky, "modules", "enabled", &ids(&["b"])), "[modules]\nenabled = [\"b\"]\nx = 1\n");
    }

    #[test]
    fn set_raw_replaces_scalar_and_keeps_comment() {
        let src = "[module.clock]\r\nhour12 = false      # 12 小時制\r\nshow_date = true\r\n";
        assert_eq!(
            set_raw(src, "module.clock", "hour12", "true"),
            "[module.clock]\r\nhour12 = true      # 12 小時制\r\nshow_date = true\r\n"
        );
        assert_eq!(
            set_raw(src, "module.clock", "show_date", "false"),
            "[module.clock]\r\nhour12 = false      # 12 小時制\r\nshow_date = false\r\n"
        );
        // 字串裡的 # 不是註解
        assert_eq!(set_raw("[a]\nc = \"#fff\" # x\n", "a", "c", "\"#000\""), "[a]\nc = \"#000\" # x\n");
    }

    /// 讀得懂的寫法，寫回時也要認得，不可以多加一份。
    #[test]
    fn other_ways_to_write_the_same_thing() {
        let src = "[capsule]\nwidth = 188 # 寬\n";
        for (from, to) in [("[capsule]", "\u{FEFF}[capsule]"), ("[capsule]", "[ \"capsule\" ] # 膠囊"), ("width", "\"width\"")] {
            let src = src.replace(from, to);
            assert_eq!(set_raw(&src, "capsule", "width", "192"), src.replace("188", "192"));
        }
        let rest = "[page.b]\nmodules = []\n";
        for header in ["[page.\"工作\"]", "[ page . \"工作\" ]", "[page.\"工作\"] # [註解]"] {
            assert_eq!(remove_section(&format!("{header}\nmodules = []\n{rest}"), "page.工作"), rest);
        }
        // 陣列裡的字串不是設定名稱
        let src = "[a]\nlist = [\n    \"width = 3\",\n]\nwidth = 1\n";
        assert_eq!(set_raw(src, "a", "width", "2"), src.replace("width = 1", "width = 2"));
    }

    #[test]
    fn add_and_remove_page_sections() {
        let src = "[modules]\r\nenabled = [\"clock\"]\r\n\r\n[page.p1]\r\nname = \"工作\"\r\nmodules = [\"clock\"]\r\n";
        let added = add_section(src, "page.p2", &[("name", quote("音樂 \"好聽\"")), ("color", quote("#60A5FA")), ("modules", array_text(&[]))]);
        let (cfg, errors) = from_table(&parse(&added).unwrap());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(cfg.pages.len(), 2);
        assert_eq!(cfg.pages[0].label.as_deref(), Some("工作"));
        assert_eq!(cfg.pages[1].label.as_deref(), Some("音樂 \"好聽\""));
        assert_eq!(cfg.pages[1].color, Some(0x60A5FA));
        // 刪掉 p2 要回到原本的內容
        assert_eq!(remove_section(&added, "page.p2"), src);
        // 刪中間的區段，後面的區段保留
        let three = add_section(&added, "page.p3", &[("modules", array_text(&["media".into()]))]);
        let removed = remove_section(&three, "page.p2");
        let (cfg, _) = from_table(&parse(&removed).unwrap());
        assert_eq!(cfg.pages.iter().map(|p| p.name.clone().unwrap()).collect::<Vec<_>>(), ["p1", "p3"]);
    }

    #[test]
    fn set_array_adds_missing_key_or_section() {
        assert_eq!(set_array("[page.a]\ncolor = \"#fff\"\n", "page.a", "modules", &ids(&["c"])), "[page.a]\nmodules = [\"c\"]\ncolor = \"#fff\"\n");
        assert_eq!(set_array("[general]\nx = 1", "modules", "enabled", &ids(&[])), "[general]\nx = 1\n\n[modules]\nenabled = []\n");
    }
}
