//! 純邏輯：解析 LRC、組 LRCLIB 的查詢路徑、找目前行、算下一次換行的時間。不碰視窗與系統，全部可以單元測試。

use std::fmt::Write as _;

/// 一行同步歌詞：從歌曲開頭算起的毫秒數與文字（間奏是空字串）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub ms: u64,
    pub text: String,
}

/// 解析 LRC 格式的同步歌詞。
///
/// - 支援 `[mm:ss]`、`[mm:ss.x]`、`[mm:ss.xx]`、`[mm:ss.xxx]`，一行可以有好幾個時間標記（重複的副歌）。
/// - `[offset:+500]` 依 LRC 慣例：正值表示歌詞提早出現。
/// - `[ar:…]` 這類資訊標記與沒有時間標記的行略過。結果依時間排序。
pub fn parse_lrc(src: &str) -> Vec<Line> {
    let mut offset: i64 = 0;
    let mut lines = Vec::new();
    for raw in src.lines() {
        let mut rest = raw.trim();
        let mut stamps: [u64; 8] = [0; 8];
        let mut n = 0;
        while let Some(body) = rest.strip_prefix('[') {
            let Some(end) = body.find(']') else { break };
            let tag = &body[..end];
            rest = &body[end + 1..];
            if let Some(ms) = parse_stamp(tag) {
                if n < stamps.len() {
                    stamps[n] = ms;
                    n += 1;
                }
            } else if let Some(v) = tag.strip_prefix("offset:") {
                offset = v.trim().parse().unwrap_or(0);
            }
        }
        let text = rest.trim();
        for &ms in &stamps[..n] {
            lines.push(Line { ms, text: text.to_owned() });
        }
    }
    if offset != 0 {
        for l in &mut lines {
            l.ms = (l.ms as i64).saturating_sub(offset).max(0) as u64;
        }
    }
    lines.sort_by_key(|l| l.ms);
    lines
}

/// `mm:ss.xx` → 毫秒。不是時間標記時回傳 None。
fn parse_stamp(tag: &str) -> Option<u64> {
    let (min, sec) = tag.split_once(':')?;
    let min: u64 = min.trim().parse().ok()?;
    let (s, frac) = match sec.split_once('.').or_else(|| sec.split_once(':')) {
        Some((s, f)) => (s, f),
        None => (sec, ""),
    };
    let s: u64 = s.trim().parse().ok()?;
    if s >= 60 {
        return None;
    }
    let frac_ms = match frac.len() {
        0 => 0,
        1 => frac.parse::<u64>().ok()? * 100,
        2 => frac.parse::<u64>().ok()? * 10,
        // 歌詞來自網路：不能假設第三個位元組剛好是字元邊界，切錯會讓整個程式結束
        _ => frac.get(..3)?.parse::<u64>().ok()?,
    };
    min.checked_mul(60_000)?.checked_add(s * 1000 + frac_ms)
}

/// 目前該顯示哪一行：時間標記 ≤ 目前位置的最後一行。還沒到第一行時回傳 None。
pub fn current_index(lines: &[Line], pos_ms: u64) -> Option<usize> {
    lines.partition_point(|l| l.ms <= pos_ms).checked_sub(1)
}

/// 到下一行還要多久（牆上時間，毫秒）。已經是最後一行、或播放速率不合理時回傳 None。
/// 多加一點點，確保醒來時已經過了時間標記。
pub fn ms_until_next(lines: &[Line], pos_ms: u64, rate: f64) -> Option<u32> {
    let next = lines.get(lines.partition_point(|l| l.ms <= pos_ms))?;
    let rate = if rate.is_finite() && rate > 0.0 { rate } else { 1.0 };
    let wait = ((next.ms - pos_ms) as f64 / rate).ceil();
    Some((wait.min(f64::from(u32::MAX - 100)) as u32).max(30) + 15)
}

/// 本機推算目前位置：最後一次取樣的位置加上經過時間。
pub fn estimate_ms(base_ms: u64, elapsed_ms: u64, playing: bool, rate: f64) -> u64 {
    if playing { base_ms.saturating_add((elapsed_ms as f64 * rate) as u64) } else { base_ms }
}

/// SMTC 的時間軸（100 奈秒為單位）換算成目前位置與長度（毫秒）。
/// `updated` 與 `now` 是 FILETIME；播放中時要加上取樣後經過的時間。
pub fn timeline_ms(start: i64, end: i64, position: i64, updated: i64, now: i64, playing: bool, rate: f64) -> (u64, u64) {
    const TICKS_PER_MS: i64 = 10_000;
    let dur = end.saturating_sub(start).max(0);
    let mut pos = position.saturating_sub(start).max(0) as f64;
    if playing && updated > 0 && now > updated {
        pos += (now - updated) as f64 * rate;
    }
    if dur > 0 {
        pos = pos.min(dur as f64);
    }
    ((pos / TICKS_PER_MS as f64) as u64, (dur / TICKS_PER_MS) as u64)
}

/// 一個字大約多寬（以字級為 1）。只用來決定要不要折行，不必精確；寧可高估，折行總比截掉好。
fn em(c: char) -> f32 {
    match c {
        ' ' | 'i' | 'j' | 'l' | 'I' | 'f' | 't' | 'r' | '.' | ',' | '\'' | '’' | '!' | '(' | ')' => 0.36,
        'm' | 'w' | 'M' | 'W' => 0.92,
        'A'..='Z' => 0.7,
        _ if (c as u32) < 0x2E80 => 0.58,
        _ => 1.0,
    }
}

/// 一行放不下（超過 `max_em` 個字級寬）時，回傳在哪個位元組折成兩行；放得下時回傳 None。
/// 折在最接近中間的空白，或中日韓文字的前面；都沒有就不折。
pub fn wrap_at(text: &str, max_em: f32) -> Option<usize> {
    let total: f32 = text.chars().map(em).sum();
    if total <= max_em {
        return None;
    }
    let (mut x, mut prev) = (0.0, ' ');
    let mut best: Option<(f32, usize)> = None;
    for (i, c) in text.char_indices() {
        // 標點不放在行首
        let cjk = is_cjk(c) && !matches!(c, '\u{3000}'..='\u{303F}');
        if i > 0 && !matches!(prev, '「' | '『' | '（' | '(') && (c == ' ' || prev == '\u{3000}' || cjk) {
            let off = (x - total / 2.0).abs();
            // 有空白時優先折在空白：中文歌詞的空白就是換氣的地方
            let off = if c == ' ' || prev == ' ' || prev == '\u{3000}' { off - max_em * 0.2 } else { off };
            if best.is_none_or(|(b, _)| off < b) {
                best = Some((off, i));
            }
        }
        x += em(c);
        prev = c;
    }
    best.map(|(_, i)| i)
}

/// 在 `w × h` 的圖片中央裁出 `tw : th` 比例的最大矩形，回傳 (x, y, 寬, 高)。圖片是空的時回傳 None。
pub fn center_crop(w: u32, h: u32, tw: u32, th: u32) -> Option<(u32, u32, u32, u32)> {
    if w == 0 || h == 0 || tw == 0 || th == 0 {
        return None;
    }
    // 比較 w/h 與 tw/th（用乘法避免浮點）
    if u64::from(w) * u64::from(th) > u64::from(h) * u64::from(tw) {
        let cw = ((u64::from(h) * u64::from(tw) / u64::from(th)) as u32).max(1);
        Some(((w - cw) / 2, 0, cw, h))
    } else {
        let ch = ((u64::from(w) * u64::from(th) / u64::from(tw)) as u32).max(1);
        Some((0, (h - ch) / 2, w, ch))
    }
}

/// LRCLIB `/api/get` 的路徑與查詢字串。長度未知（0）時不帶 duration。
pub fn query_path(artist: &str, title: &str, album: &str, dur_ms: u64) -> String {
    let mut p = String::with_capacity(64 + artist.len() * 3 + title.len() * 3 + album.len() * 3);
    p.push_str("/api/get?artist_name=");
    encode(artist, &mut p);
    p.push_str("&track_name=");
    encode(title, &mut p);
    if !album.is_empty() {
        p.push_str("&album_name=");
        encode(album, &mut p);
    }
    if dur_ms > 0 {
        let _ = write!(p, "&duration={}", (dur_ms + 500) / 1000);
    }
    p
}

/// 查詢時用的長度 `asked_ms` 和現在的長度差到會影響結果（[`pick_search`] 容許 3 秒）。現在長度未知時不算。
pub fn length_changed(asked_ms: u64, now_ms: u64) -> bool {
    now_ms > 0 && asked_ms.abs_diff(now_ms) > 3000
}

/// URL 百分比編碼（UTF-8），只保留 RFC 3986 的非保留字元。
fn encode(s: &str, out: &mut String) {
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
}

/// LRCLIB 回應的結果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Synced(Vec<Line>),
    /// 純音樂，沒有歌詞。
    Instrumental,
    /// 找不到，或只有不同步的純文字歌詞。
    None,
}

/// 解析 LRCLIB `/api/get` 的 JSON 回應。
pub fn parse_response(body: &str) -> Found {
    let Ok(json) = ovelo_api::json::parse(body) else { return Found::None };
    if json.bool(&["instrumental"]) == Some(true) {
        return Found::Instrumental;
    }
    match json.str(&["syncedLyrics"]).map(parse_lrc) {
        Some(lines) if !lines.is_empty() => Found::Synced(lines),
        _ => Found::None,
    }
}

/// 影片標題常見的雜訊（不分大小寫），出現在括號裡或標題結尾時去掉。
const NOISE: &[&str] = &[
    "official music video",
    "official video",
    "official mv",
    "official audio",
    "official lyric video",
    "lyric video",
    "lyrics video",
    "music video",
    "lyrics",
    "lyric",
    "audio",
    "mv",
    "m/v",
    "hd",
    "4k",
    "完整版",
    "官方版",
    "官方",
    "高音質",
    "動態歌詞",
    "歌詞版",
    "中文字幕",
];

/// 歌名後面用「 - 」接的版本說明（Spotify 的寫法，例如「Bohemian Rhapsody - Remastered 2011」）。
const VERSION: &[&str] =
    &["remaster", "remastered", "version", "edit", "mix", "remix", "mono", "stereo", "acoustic", "instrumental", "demo"];

/// 「 - 」後面的字是版本說明，不是歌名。整個字相符才算；live 和 from 常出現在歌名裡
/// （「Oasis - Live Forever」），要是固定的說法才算。
fn is_version(s: &str) -> bool {
    let s = s.trim().to_lowercase();
    s == "live"
        || ["live at ", "live in ", "live from ", "live on ", "from \"", "from the "].iter().any(|p| s.starts_with(p))
        || s.split(|c: char| !c.is_alphanumeric()).any(|w| VERSION.contains(&w))
}

/// 頻道名常見的後綴，去掉後才是歌手名。
const CHANNEL_SUFFIX: &[&str] = &[" - Topic", "VEVO", "官方頻道", "Official Channel", "Official"];

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x2E80..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF)
}

/// 歌手名的候選：完整名稱，中英混寫時再分別加上中文與英文部分（例如「蕭煌奇 Ricky Hsiao」）。
pub fn artist_candidates(artist: &str) -> Vec<String> {
    let mut a = artist.trim();
    for suf in CHANNEL_SUFFIX {
        if let Some(x) = a.strip_suffix(suf) {
            a = x.trim();
        }
    }
    let mut out: Vec<String> = Vec::new();
    let mut push = |s: &str| {
        let s = s.trim();
        if !s.is_empty() && !out.iter().any(|o| o == s) {
            out.push(s.to_owned());
        }
    };
    push(a);
    let cjk = a.split_whitespace().filter(|w| w.chars().any(is_cjk)).collect::<Vec<_>>().join(" ");
    let latin = a.split_whitespace().filter(|w| !w.chars().any(is_cjk)).collect::<Vec<_>>().join(" ");
    if !cjk.is_empty() && !latin.is_empty() {
        push(&cjk);
        push(&latin);
    }
    out
}

/// 清理影片標題，回傳（歌名, 從標題拆出來的歌手；沒有時為空字串）。
///
/// - 有《》或「」時，直接取裡面的字當歌名，前面的字當歌手。
/// - 去掉含雜訊字的括號（(Official MV)、[MV]、【完整版】…）與結尾的雜訊字。
/// - 「歌名 - 版本」「歌名 - 歌手」只留歌名；「歌手 - 歌名」格式拆開；標題開頭是已知的歌手名時去掉。
pub fn clean_title(title: &str, artists: &[String]) -> (String, String) {
    for (open, close) in [('《', '》'), ('「', '」')] {
        if let Some(start) = title.find(open) {
            let inner = &title[start + open.len_utf8()..];
            if let Some(end) = inner.find(close) {
                let name = inner[..end].trim();
                if !name.is_empty() {
                    let before = title[..start].trim().trim_end_matches(['-', '–', '|']).trim();
                    return (name.to_owned(), before.to_owned());
                }
            }
        }
    }

    // 去掉含雜訊的括號
    let mut t = String::with_capacity(title.len());
    let mut rest = title;
    'outer: while let Some(c) = rest.chars().next() {
        for (open, close) in [('(', ')'), ('[', ']'), ('【', '】'), ('（', '）')] {
            if c == open
                && let Some(end) = rest.find(close)
            {
                let inner = rest[open.len_utf8()..end].to_lowercase();
                if NOISE.iter().any(|n| inner.contains(n)) {
                    rest = &rest[end + close.len_utf8()..];
                    continue 'outer;
                }
            }
        }
        t.push(c);
        rest = &rest[c.len_utf8()..];
    }

    // 去掉結尾的雜訊字（可能有好幾個，例如「… Official Music Video HD」）
    let mut t = t.trim().to_owned();
    loop {
        let lower = t.to_lowercase();
        let Some(n) = NOISE.iter().find(|n| lower.len() > n.len() && lower.ends_with(*n)) else { break };
        // 小寫後長度可能變，只在長度一致時才切
        if lower.len() != t.len() || !t.is_char_boundary(t.len() - n.len()) {
            break;
        }
        let cut = t.len() - n.len();
        // 英文雜訊字要是獨立的字（避免把「...hd」這類字尾切掉一半）
        if n.is_ascii() && t[..cut].chars().next_back().is_some_and(|c| c.is_ascii_alphanumeric()) {
            break;
        }
        t.truncate(cut);
        t = t.trim().trim_end_matches(['-', '–', '|', '/']).trim().to_owned();
    }

    let mut artist = String::new();
    if let Some((left, right)) = t.split_once(" - ").or_else(|| t.split_once(" – ")) {
        let known = |s: &str| artists.iter().any(|a| a.eq_ignore_ascii_case(s.trim()));
        if !known(left) && (known(right) || is_version(right)) {
            t = left.trim().to_owned();
        } else {
            artist = left.trim().to_owned();
            t = right.trim().to_owned();
        }
    } else if let Some(a) = artists.iter().find(|a| t.len() > a.len() && t.starts_with(a.as_str())) {
        t = t[a.len()..].trim().to_owned();
    }
    (t, artist)
}

/// 一次查詢：`/api/get` 精確比對，或 `/api/search` 再自己挑。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Query {
    Get(String),
    Search(String),
}

/// 每首歌最多發幾個請求。
pub const MAX_QUERIES: usize = 3;

/// 依 SMTC 給的資訊排出查詢順序（最多 [`MAX_QUERIES`] 個），回傳（查詢, 歌手候選）。
pub fn plan(artist: &str, title: &str, album: &str, dur_ms: u64) -> (Vec<Query>, Vec<String>) {
    let mut artists = artist_candidates(artist);
    let (clean, from_title) = clean_title(title, &artists);
    for a in artist_candidates(&from_title).into_iter().rev() {
        if !artists.contains(&a) {
            artists.insert(0, a);
        }
    }
    let first = artists.first().cloned().unwrap_or_default();
    let mut q = Vec::with_capacity(MAX_QUERIES);
    // 標題沒被改過才帶專輯（YouTube 的「專輯」常常是空的或不相關）
    let album = if clean == title { album } else { "" };
    // 版本說明先照原本的歌名查：不同版本的時間軸不一樣
    let version = title.split_once(" - ").is_some_and(|(left, right)| left.trim() == clean && is_version(right));
    q.push(Query::Get(query_path(&first, if version { title } else { &clean }, album, dur_ms)));
    let mut p = String::from("/api/search?track_name=");
    encode(&clean, &mut p);
    q.push(Query::Search(p));
    // 第三次：用最短的歌手名（中英混寫時通常是中文名）加歌名做全文搜尋
    if let Some(a) = artists.iter().min_by_key(|a| a.chars().count()) {
        let mut p = String::from("/api/search?q=");
        encode(a, &mut p);
        p.push_str("%20");
        encode(&clean, &mut p);
        q.push(Query::Search(p));
    }
    // `/api/get` 一定要有歌手，沒有就會被拒絕（400）
    if first.is_empty() {
        q.remove(0);
    }
    (q, artists)
}

/// 從 `/api/search` 的結果挑一首：要有同步歌詞、時長差距 3 秒內（長度未知時要歌手相符），歌手相符的優先。
pub fn pick_search(body: &str, dur_ms: u64, artists: &[String]) -> Found {
    let Ok(ovelo_api::json::Json::Arr(items)) = ovelo_api::json::parse(body) else { return Found::None };
    let lower: Vec<String> = artists.iter().map(|a| a.to_lowercase()).collect();
    let mut fallback = None;
    for item in &items {
        let Some(synced) = item.str(&["syncedLyrics"]) else { continue };
        let dur_ok = dur_ms == 0
            || item.num(&["duration"]).is_some_and(|d| ((d * 1000.0) as i64 - dur_ms as i64).abs() <= 3000);
        if !dur_ok {
            continue;
        }
        let name = item.str(&["artistName"]).unwrap_or("").to_lowercase();
        let artist_ok = !name.is_empty() && lower.iter().any(|a| name.contains(a.as_str()) || a.contains(&name));
        if artist_ok {
            return synced_or_none(synced);
        }
        if dur_ms > 0 && fallback.is_none() {
            fallback = Some(synced);
        }
    }
    fallback.map_or(Found::None, synced_or_none)
}

fn synced_or_none(src: &str) -> Found {
    let lines = parse_lrc(src);
    if lines.is_empty() { Found::None } else { Found::Synced(lines) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn detects_late_track_length() {
        assert!(length_changed(15_000, 355_000), "用到上一首的長度");
        assert!(length_changed(0, 355_000), "查詢時還不知道長度");
        assert!(!length_changed(354_200, 355_000), "同一首的小誤差");
        assert!(!length_changed(355_000, 0), "長度暫時消失，不用重查");
    }

    #[test]
    fn crops_to_card_ratio() {
        assert_eq!(center_crop(1280, 720, 640, 168), Some((0, 192, 1280, 336)));
        assert_eq!(center_crop(1000, 100, 640, 168), Some((310, 0, 380, 100)));
        assert_eq!(center_crop(0, 10, 640, 168), None);
    }

    #[test]
    fn wraps_long_lines_near_the_middle() {
        let cut = |s: &'static str| wrap_at(s, 18.0).map(|i| (s[..i].trim(), s[i..].trim()));
        assert_eq!(cut("短短一句"), None);
        assert_eq!(cut("Is this the real life?"), None);
        assert_eq!(cut("The window I left open is still waiting, take me back"), Some(("The window I left open is", "still waiting, take me back")));
        assert_eq!(cut("自己編的第一段測試文字放在這裡 自己編的第二段測試文字也在這裡"), Some(("自己編的第一段測試文字放在這裡", "自己編的第二段測試文字也在這裡")));
        let (a, b) = cut("沒有空白也沒有標點的一長串中文歌詞要從中間折開來").unwrap();
        assert!(a.chars().count().abs_diff(b.chars().count()) <= 1);
        let (_, b) = cut("這一句前半部分剛好十一字，標點不可以跑到第二行的開頭喔").unwrap();
        assert!(!b.starts_with('，'));
        assert_eq!(cut("Aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"), None, "沒有地方可以折");
    }

    #[test]
    fn splits_mixed_artist_names() {
        assert_eq!(artist_candidates("蕭煌奇 Ricky Hsiao"), v(&["蕭煌奇 Ricky Hsiao", "蕭煌奇", "Ricky Hsiao"]));
        assert_eq!(artist_candidates("Coldplay - Topic"), v(&["Coldplay"]));
        assert_eq!(artist_candidates("ColdplayVEVO"), v(&["Coldplay"]));
        assert_eq!(artist_candidates("周杰倫 Jay Chou 官方頻道"), v(&["周杰倫 Jay Chou", "周杰倫", "Jay Chou"]));
    }

    #[test]
    fn cleans_video_titles() {
        let a = artist_candidates("蕭煌奇 Ricky Hsiao");
        let t = |s: &str, b: &str| (s.to_owned(), b.to_owned());
        assert_eq!(clean_title("蕭煌奇 Ricky Hsiao《你是我的眼》Official Music Video", &a), t("你是我的眼", "蕭煌奇 Ricky Hsiao"));
        assert_eq!(clean_title("蕭煌奇 Ricky Hsiao「末班車」Official MV", &a), t("末班車", "蕭煌奇 Ricky Hsiao"));
        assert_eq!(clean_title("Coldplay - Yellow (Official Video)", &[]), t("Yellow", "Coldplay"));
        assert_eq!(clean_title("晴天 [MV] 【完整版】", &[]), t("晴天", ""));
        assert_eq!(clean_title("蕭煌奇 阿嬤的話 Lyric Video", &v(&["蕭煌奇"])), t("阿嬤的話", ""));
        assert_eq!(clean_title("Yellow", &[]), t("Yellow", ""));
        assert_eq!(clean_title("Song (Live)", &[]), t("Song (Live)", ""), "不是雜訊的括號保留");
        assert_eq!(clean_title("Song Official Music Video HD", &[]), t("Song", ""));
        let queen = v(&["Queen"]);
        assert_eq!(clean_title("Bohemian Rhapsody - Remastered 2011", &queen), t("Bohemian Rhapsody", ""), "版本說明不是歌名");
        assert_eq!(clean_title("Under Pressure - Live at Wembley '86", &queen), t("Under Pressure", ""));
        assert_eq!(clean_title("Queen - Live Forever", &queen), t("Live Forever", "Queen"), "前面是歌手時照樣拆");
        assert_eq!(clean_title("告白氣球 - 周杰倫", &v(&["周杰倫"])), t("告白氣球", ""), "歌名在前、歌手在後");
        assert_eq!(clean_title("Oasis - Live Forever", &[]), t("Live Forever", "Oasis"), "不明頻道上傳的也要拆對");
        assert_eq!(clean_title("Shallow - From \"A Star Is Born\"", &[]), t("Shallow", ""));
        assert_eq!(clean_title("Coldplay - Alive", &[]), t("Alive", "Coldplay"), "版本用字要是獨立的字");
        assert_eq!(clean_title("Remv", &[]), t("Remv", ""), "英文雜訊字要是獨立的字");
    }

    #[test]
    fn plans_at_most_three_queries() {
        let (q, artists) = plan("蕭煌奇 Ricky Hsiao", "蕭煌奇 Ricky Hsiao《你是我的眼》Official Music Video", "", 300_000);
        assert_eq!(q.len(), MAX_QUERIES);
        assert_eq!(artists, v(&["蕭煌奇 Ricky Hsiao", "蕭煌奇", "Ricky Hsiao"]));
        assert!(matches!(&q[0], Query::Get(p) if p.contains("duration=300") && !p.contains("album")));
        assert!(matches!(&q[1], Query::Search(p) if p.starts_with("/api/search?track_name=%E4%BD%A0")));
        assert!(matches!(&q[2], Query::Search(p) if p.starts_with("/api/search?q=%E8%95%AD%E7%85%8C%E5%A5%87%20")));
    }

    #[test]
    fn versioned_titles_are_looked_up_as_is_first() {
        let (q, artists) = plan("Queen", "Bohemian Rhapsody - Remastered 2011", "", 354_000);
        assert_eq!(artists, v(&["Queen"]));
        assert_eq!(q[0], Query::Get(query_path("Queen", "Bohemian Rhapsody - Remastered 2011", "", 354_000)));
        assert_eq!(q[1], Query::Search("/api/search?track_name=Bohemian%20Rhapsody".into()));
    }

    #[test]
    fn broken_stamps_are_skipped() {
        assert_eq!(parse_lrc("[00:01.a愛]x\n[00:02.00愛]y\n[99999999999999999:00]z\n[00:03.00]ok"), vec![l(3000, "ok")]);
        assert_eq!(parse_lrc("[offset:-9223372036854775808]\n[00:01.00]a").len(), 1);
    }

    #[test]
    fn picks_search_result_by_duration_and_artist() {
        let body = r#"[
            {"artistName":"Other","duration":200,"syncedLyrics":"[00:01.00]wrong"},
            {"artistName":"Someone","duration":250,"syncedLyrics":null},
            {"artistName":"X","duration":249,"syncedLyrics":"[00:01.00]fallback"},
            {"artistName":"蕭煌奇","duration":251.5,"syncedLyrics":"[00:01.00]right"}
        ]"#;
        let a = v(&["蕭煌奇 Ricky Hsiao", "蕭煌奇"]);
        assert_eq!(pick_search(body, 250_000, &a), Found::Synced(vec![l(1000, "right")]));
        assert_eq!(pick_search(body, 250_000, &v(&["nobody"])), Found::Synced(vec![l(1000, "fallback")]));
        assert_eq!(pick_search(body, 100_000, &a), Found::None, "時長差太多");
        assert_eq!(pick_search(body, 0, &v(&["nobody"])), Found::None, "長度未知時要歌手相符");
        assert_eq!(pick_search("{}", 0, &a), Found::None);
    }

    fn l(ms: u64, text: &str) -> Line {
        Line { ms, text: text.to_owned() }
    }

    #[test]
    fn parses_basic_lrc() {
        let src = "[ar:歌手]\n[ti:歌名]\n[00:01.50] 第一行\n[00:05.20]第二行\n\n[01:02.345]第三行\n[01:10.00]\n";
        assert_eq!(parse_lrc(src), vec![l(1500, "第一行"), l(5200, "第二行"), l(62_345, "第三行"), l(70_000, "")]);
    }

    #[test]
    fn parses_repeated_stamps_and_sorts() {
        let src = "[00:30.00][00:10.00]副歌\n[00:20.00]主歌";
        assert_eq!(parse_lrc(src), vec![l(10_000, "副歌"), l(20_000, "主歌"), l(30_000, "副歌")]);
    }

    #[test]
    fn without_an_artist_only_searches_by_title() {
        let (q, artists) = plan("", "Netflix", "", 2_718_000);
        assert!(artists.is_empty());
        assert!(matches!(&q[..], [Query::Search(p)] if p == "/api/search?track_name=Netflix"));
    }

    #[test]
    fn applies_offset_and_handles_odd_formats() {
        let src = "[offset:+500]\n[00:01]a\n[00:02.5]b\n[00:00.2]c\nno stamp\n[xx:yy]d\n[00:61.00]e";
        assert_eq!(parse_lrc(src), vec![l(0, "c"), l(500, "a"), l(2000, "b")]);
        assert_eq!(parse_lrc("[offset:-250]\n[00:01.00]a"), vec![l(1250, "a")]);
    }

    #[test]
    fn handles_crlf() {
        assert_eq!(parse_lrc("[00:01.00]a\r\n[00:02.00]b\r\n"), vec![l(1000, "a"), l(2000, "b")]);
    }

    #[test]
    fn finds_current_line_and_next_wakeup() {
        let lines = vec![l(1000, "a"), l(5000, "b"), l(9000, "c")];
        assert_eq!(current_index(&lines, 0), None);
        assert_eq!(current_index(&lines, 1000), Some(0));
        assert_eq!(current_index(&lines, 4999), Some(0));
        assert_eq!(current_index(&lines, 5000), Some(1));
        assert_eq!(current_index(&lines, 100_000), Some(2));
        assert_eq!(ms_until_next(&lines, 0, 1.0), Some(1015));
        assert_eq!(ms_until_next(&lines, 4000, 2.0), Some(515));
        assert_eq!(ms_until_next(&lines, 4999, 1.0), Some(45), "太短時至少等 30 ms");
        assert_eq!(ms_until_next(&lines, 9000, 1.0), None, "最後一行之後不排計時器");
        assert_eq!(ms_until_next(&[], 0, 1.0), None);
    }

    #[test]
    fn estimates_position() {
        assert_eq!(estimate_ms(1000, 500, true, 1.0), 1500);
        assert_eq!(estimate_ms(1000, 500, false, 1.0), 1000);
        assert_eq!(estimate_ms(1000, 500, true, 2.0), 2000);
        assert_eq!(timeline_ms(0, 2_000_000, 1_000_000, 100, 10_100, true, 1.0), (101, 200));
    }

    #[test]
    fn builds_query_path() {
        assert_eq!(
            query_path("周杰倫", "晴天 (Live)", "", 269_400),
            "/api/get?artist_name=%E5%91%A8%E6%9D%B0%E5%80%AB&track_name=%E6%99%B4%E5%A4%A9%20%28Live%29&duration=269"
        );
        assert_eq!(query_path("A&B", "x", "Al", 0), "/api/get?artist_name=A%26B&track_name=x&album_name=Al");
    }

    #[test]
    fn parses_lrclib_response() {
        let body = r#"{"id":1,"instrumental":false,"plainLyrics":"a","syncedLyrics":"[00:01.00] a\n[00:02.00] b"}"#;
        assert_eq!(parse_response(body), Found::Synced(vec![l(1000, "a"), l(2000, "b")]));
        assert_eq!(parse_response(r#"{"instrumental":true,"syncedLyrics":null}"#), Found::Instrumental);
        assert_eq!(parse_response(r#"{"instrumental":false,"plainLyrics":"a","syncedLyrics":null}"#), Found::None);
        assert_eq!(parse_response("not json"), Found::None);
    }
}
