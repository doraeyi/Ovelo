//! 不碰 Windows 的部分：記錄看過哪些視窗、判斷要不要提醒、文字與版面（可以直接測試）。
//!
//! 時間一律是毫秒的單調時鐘，由呼叫端傳入。

use ovelo_api::Rect;

/// 累計看了這麼久才算「在做的事」，才會提醒。
pub const WORK_MS: u64 = 5 * 60_000;
/// 離開這麼久才提醒；鎖定也要這麼久才算離開座位。
pub const AWAY_MS: u64 = 3 * 60_000;
/// 空檔出現時，離開超過這麼久的就不提了：多半已經換了一件事。
const STALE_MS: u64 = 60 * 60_000;
/// 剛結束的是通話時放寬到這麼久：會議常常超過一小時，而且本來就是別人打斷的。
const CALL_STALE_MS: u64 = 4 * 60 * 60_000;
/// 隔這麼久才回來的視窗重新累計，早上看很久的不會整天都算「主要的事」。
const RESET_MS: u64 = 2 * 60 * 60_000;
/// 連續開在最前面最多算這麼久：人離開但沒有鎖定時，整晚開著的視窗不會變成「主要的事」。
const STRETCH_MS: u64 = 2 * 60 * 60_000;
/// 看不到這麼久的只是路過，不列在面板上。
const GLANCE_MS: u64 = 20_000;
/// 最多記幾個視窗。
const MAX_ITEMS: usize = 12;

/// 一個視窗。行程編號一起比對：視窗關掉後，代號可能被別的程式拿去用。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Win {
    pub hwnd: isize,
    pub pid: u32,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub win: Win,
    pub title: String,
    /// 累計在最前面的時間。
    pub focused: u64,
    /// 最近一次離開的時間。
    pub left: u64,
    /// 這次離開後已經提醒過了。
    cued: bool,
}

/// 要提醒的事：回到哪個視窗、離開多久。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cue {
    pub win: Win,
    pub title: String,
    pub away: u64,
}

#[derive(Default)]
pub struct Tracker {
    items: Vec<Item>,
    /// 目前最前面的視窗，和它從什麼時候開始在最前面。
    front: Option<(Win, u64)>,
    locked: Option<u64>,
}

impl Tracker {
    pub fn front(&self) -> Option<Win> {
        self.front.map(|(w, _)| w)
    }

    /// 最前面的視窗換了（`None`：桌面之類不算工作的地方）。`old_title` 是離開的那個視窗現在的標題，
    /// `alive` 判斷視窗還在不在。離開的視窗是被關掉的，就是一個空檔，可能回傳提醒。
    /// `call`：關掉的是通話或會議。
    pub fn switch(
        &mut self,
        now: u64,
        new: Option<(Win, String)>,
        old_title: Option<String>,
        call: bool,
        alive: impl Fn(Win) -> bool,
    ) -> Option<Cue> {
        if self.locked.is_some() {
            return None;
        }
        let old = self.front();
        if old == new.as_ref().map(|(w, _)| *w) {
            return None;
        }
        self.leave(now, old_title);
        let detour = old.filter(|w| !alive(*w)).map(|w| self.focused(w));
        self.items.retain(|i| alive(i.win));
        if let Some((win, title)) = new {
            self.enter(now, win, title);
        }
        let detour = detour?;
        if call {
            // 通話不管開多久都是插進來的事
            return self.suggest(now, now, 0, CALL_STALE_MS);
        }
        // 關掉的視窗看得比較久，代表那才是正事，而且做完了
        self.suggest(now, now, detour, STALE_MS)
    }

    pub fn lock(&mut self, now: u64, title: Option<String>) {
        if self.locked.is_none() {
            self.leave(now, title);
            self.locked = Some(now);
        }
    }

    /// 解鎖。`front` 是現在最前面的視窗。
    pub fn unlock(&mut self, now: u64, front: Option<(Win, String)>, alive: impl Fn(Win) -> bool) -> Option<Cue> {
        let locked = self.locked.take()?;
        self.items.retain(|i| alive(i.win));
        if let Some((win, title)) = front {
            self.enter(now, win, title);
        }
        if now.saturating_sub(locked) < AWAY_MS {
            return None;
        }
        self.suggest(now, locked, 0, STALE_MS)
    }

    fn focused(&self, win: Win) -> u64 {
        self.items.iter().find(|i| i.win == win).map_or(0, |i| i.focused)
    }

    fn leave(&mut self, now: u64, title: Option<String>) {
        let Some((win, since)) = self.front.take() else { return };
        let Some(i) = self.items.iter_mut().find(|i| i.win == win) else { return };
        i.focused += now.saturating_sub(since).min(STRETCH_MS);
        i.left = now;
        i.cued = false;
        if let Some(t) = title.filter(|t| !t.is_empty()) {
            i.title = t;
        }
    }

    fn enter(&mut self, now: u64, win: Win, title: String) {
        self.front = Some((win, now));
        if let Some(i) = self.items.iter_mut().find(|i| i.win == win) {
            if now.saturating_sub(i.left) > RESET_MS {
                i.focused = 0;
            }
            i.title = title;
            return;
        }
        if self.items.len() >= MAX_ITEMS
            && let Some(old) = (0..self.items.len()).min_by_key(|&n| self.items[n].left)
        {
            self.items.remove(old);
        }
        self.items.push(Item { win, title, focused: 0, left: now, cued: false });
    }

    /// 空檔到了：主要在做的事不在眼前就提醒。`break_at` 是空檔開始的時間（鎖定時是鎖定那一刻），
    /// 那時已經離開超過 `stale` 的不提。
    fn suggest(&mut self, now: u64, break_at: u64, detour: u64, stale: u64) -> Option<Cue> {
        let front = self.front();
        let main = self
            .items
            .iter_mut()
            .filter(|i| Some(i.win) == front || break_at.saturating_sub(i.left) <= stale)
            .max_by_key(|i| i.focused)?;
        let away = now.saturating_sub(main.left);
        if Some(main.win) == front || main.cued || main.focused < WORK_MS || main.focused <= detour || away < AWAY_MS {
            return None;
        }
        main.cued = true;
        Some(Cue { win: main.win, title: main.title.clone(), away })
    }

    /// 面板上的清單：最近離開的在最前面，不含現在最前面的和只是路過的。
    pub fn recent(&self) -> Vec<&Item> {
        let front = self.front();
        let mut v: Vec<&Item> = self.items.iter().filter(|i| Some(i.win) != front && i.focused >= GLANCE_MS).collect();
        v.sort_by_key(|i| std::cmp::Reverse(i.left));
        v
    }
}

// ── 文字 ────────────────────────────────────────────────

/// 標題去掉最後的程式名稱：「報告.docx - Word」→「報告.docx」。
pub fn short_title(title: &str) -> &str {
    let cut = [" - ", " — ", " – "].iter().filter_map(|s| title.rfind(s)).max();
    match cut.map(|i| title[..i].trim()) {
        Some(t) if !t.is_empty() => t,
        _ => title.trim(),
    }
}

/// 膠囊只有一行：標題太長就截短，後面的時間才看得到。中文字算 2 格。
fn clip(text: &str, max: usize) -> String {
    let width = |c: char| if c.is_ascii() { 1 } else { 2 };
    if text.chars().map(width).sum::<usize>() <= max {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 2; // 留給「…」
    for c in text.chars() {
        used += width(c);
        if used > max {
            break;
        }
        out.push(c);
    }
    out.truncate(out.trim_end().len());
    out.push('…');
    out
}

pub fn write_ago(out: &mut String, ms: u64) {
    use std::fmt::Write as _;
    out.clear();
    let min = ms / 60_000;
    let _ = match min {
        0 => write!(out, "剛剛"),
        1..60 => write!(out, "{min} 分鐘前"),
        _ => write!(out, "{} 小時前", min / 60),
    };
}

pub fn cue_text(cue: &Cue) -> String {
    let mut ago = String::new();
    write_ago(&mut ago, cue.away);
    format!("回到 {}・{ago}", clip(short_title(&cue.title), 22))
}

// ── 版面（DIP） ─────────────────────────────────────────

pub const W: f32 = 300.0;
pub const PAD: f32 = 14.0;
pub const HEADER_H: f32 = 36.0;
pub const ROW_H: f32 = 32.0;

pub fn height(rows: usize) -> f32 {
    HEADER_H + ROW_H * rows as f32 + 10.0
}

pub fn row(r: usize) -> Rect {
    Rect::new(PAD - 6.0, HEADER_H + r as f32 * ROW_H, W - 2.0 * (PAD - 6.0), ROW_H)
}

pub fn hit(x: f32, y: f32, shown: usize) -> Option<usize> {
    (0..shown).find(|&r| row(r).contains(x, y))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: u64 = 60_000;
    const DOC: Win = Win { hwnd: 1, pid: 10 };
    const CALL: Win = Win { hwnd: 2, pid: 20 };
    const CHAT: Win = Win { hwnd: 3, pid: 30 };

    fn go(t: &mut Tracker, min: u64, w: Win, closed: &[Win]) -> Option<Cue> {
        t.switch(min * MIN, Some((w, format!("視窗{}", w.hwnd))), None, false, |x| !closed.contains(&x))
    }

    #[test]
    fn a_meeting_longer_than_the_work_still_offers() {
        // 做了 30 分鐘文件，開 90 分鐘的會
        let start = || {
            let mut t = Tracker::default();
            go(&mut t, 0, DOC, &[]);
            go(&mut t, 30, CALL, &[]);
            t
        };
        let front = || Some((CHAT, "聊天".to_owned()));
        let cue = start().switch(120 * MIN, front(), None, true, |w| w != CALL).expect("會議關掉，要提醒");
        assert_eq!((cue.win, cue.away), (DOC, 90 * MIN));
        assert_eq!(start().switch(120 * MIN, front(), None, false, |w| w != CALL), None, "不是通話：看得比較久的是正事");
        assert_eq!(start().switch(30 * MIN + CALL_STALE_MS + 1, front(), None, true, |w| w != CALL), None, "隔太久了");
        // 只是把會議切到後面，沒有關掉
        assert_eq!(start().switch(120 * MIN, front(), None, true, |_| true), None);
    }

    #[test]
    fn closing_the_interruption_offers_the_main_work() {
        let mut t = Tracker::default();
        go(&mut t, 0, DOC, &[]);
        assert_eq!(go(&mut t, 20, CALL, &[]), None, "切走的當下不提醒");
        let cue = go(&mut t, 32, CHAT, &[CALL]).expect("通話關掉、又沒回到文件，要提醒");
        assert_eq!((cue.win, cue.away), (DOC, 12 * MIN));
        go(&mut t, 33, CALL, &[]);
        assert_eq!(go(&mut t, 34, CHAT, &[CALL]), None, "同一次離開只提醒一次");
    }

    #[test]
    fn a_window_left_open_overnight_is_not_the_main_work() {
        let mut t = Tracker::default();
        go(&mut t, 0, CHAT, &[]); // 開著沒動十小時
        go(&mut t, 600, DOC, &[]);
        go(&mut t, 610, CHAT, &[]);
        go(&mut t, 611, DOC, &[]);
        go(&mut t, 720, CHAT, &[]); // 剛剛又看了一下，不會因為太久以前而被排除
        go(&mut t, 721, DOC, &[]);
        go(&mut t, 730, CALL, &[]); // 文件前後做了兩個多小時
        let cue = go(&mut t, 740, Win { hwnd: 4, pid: 40 }, &[CALL]).expect("要提醒");
        assert_eq!(cue.win, DOC);
    }

    #[test]
    fn a_long_meeting_still_offers_longer_work() {
        let mut t = Tracker::default();
        go(&mut t, 0, DOC, &[]);
        go(&mut t, 110, CHAT, &[]);
        go(&mut t, 111, DOC, &[]);
        go(&mut t, 150, CALL, &[]);
        assert!(go(&mut t, 205, CHAT, &[CALL]).is_some());
    }

    #[test]
    fn landing_on_the_desktop_also_offers() {
        let mut t = Tracker::default();
        go(&mut t, 0, DOC, &[]);
        go(&mut t, 20, CALL, &[]);
        assert!(t.switch(25 * MIN, None, None, false, |w| w != CALL).is_some());
    }

    #[test]
    fn stays_quiet_when_it_should() {
        // 關掉後直接回到文件
        let mut t = Tracker::default();
        go(&mut t, 0, DOC, &[]);
        go(&mut t, 20, CALL, &[]);
        assert_eq!(go(&mut t, 32, DOC, &[CALL]), None);
        // 只是切換，沒有關掉任何東西
        go(&mut t, 40, CALL, &[]);
        assert_eq!(go(&mut t, 50, CHAT, &[]), None);
        // 只離開一下下
        let mut t = Tracker::default();
        go(&mut t, 0, DOC, &[]);
        go(&mut t, 20, CALL, &[]);
        assert_eq!(go(&mut t, 22, CHAT, &[CALL]), None);
        // 看不到五分鐘，不算在做的事
        let mut t = Tracker::default();
        go(&mut t, 0, DOC, &[]);
        go(&mut t, 4, CALL, &[]);
        assert_eq!(go(&mut t, 8, CHAT, &[CALL]), None);
        // 關掉的那個看得更久：正事做完了
        let mut t = Tracker::default();
        go(&mut t, 0, DOC, &[]);
        go(&mut t, 6, CALL, &[]);
        assert_eq!(go(&mut t, 30, CHAT, &[CALL]), None);
        // 文件自己也關了
        let mut t = Tracker::default();
        go(&mut t, 0, DOC, &[]);
        go(&mut t, 20, CALL, &[]);
        assert_eq!(go(&mut t, 30, CHAT, &[CALL, DOC]), None);
        // 一小時以前的事
        let mut t = Tracker::default();
        go(&mut t, 0, DOC, &[]);
        go(&mut t, 70, CALL, &[]);
        assert_eq!(go(&mut t, 131, CHAT, &[CALL]), None);
    }

    #[test]
    fn unlocking_offers_only_when_work_is_not_in_front() {
        let front = |w: Win| Some((w, "x".to_owned()));
        let start = || {
            let mut t = Tracker::default();
            go(&mut t, 0, DOC, &[]);
            go(&mut t, 20, CHAT, &[]);
            t.lock(22 * MIN, None);
            t
        };
        let cue = start().unlock(600 * MIN, front(CHAT), |_| true).expect("離開很久也要提醒");
        assert_eq!((cue.win, cue.away), (DOC, 580 * MIN));
        assert_eq!(start().unlock(600 * MIN, front(DOC), |_| true), None, "就在眼前");
        assert_eq!(start().unlock(24 * MIN, front(CHAT), |_| true), None, "只鎖了兩分鐘");
        let mut t = start();
        assert_eq!(t.switch(30 * MIN, front(CALL), None, false, |_| true), None);
        assert_eq!(t.front(), None, "鎖定期間不記錄");
        assert_eq!(Tracker::default().unlock(9 * MIN, None, |_| true), None, "沒鎖過");
    }

    #[test]
    fn locked_time_is_not_counted_as_work() {
        let mut t = Tracker::default();
        go(&mut t, 0, DOC, &[]);
        t.lock(MIN, None);
        t.unlock(60 * MIN, Some((DOC, "x".to_owned())), |_| true);
        go(&mut t, 61, CHAT, &[]);
        assert_eq!(t.recent()[0].focused, 2 * MIN);
    }

    #[test]
    fn long_absence_starts_over() {
        let mut t = Tracker::default();
        go(&mut t, 0, DOC, &[]);
        go(&mut t, 60, CHAT, &[]);
        go(&mut t, 240, DOC, &[]);
        go(&mut t, 241, CHAT, &[]);
        assert_eq!(t.recent()[0].focused, MIN);
    }

    #[test]
    fn recent_is_newest_first_without_front_and_glances() {
        let mut t = Tracker::default();
        go(&mut t, 0, DOC, &[]);
        go(&mut t, 5, CALL, &[]);
        t.switch(5 * MIN + 1000, Some((CHAT, "聊天".into())), Some("通話中".into()), false, |_| true);
        assert_eq!(t.recent().iter().map(|i| i.win).collect::<Vec<_>>(), [DOC], "只看一秒的不列");
        go(&mut t, 9, CALL, &[]);
        assert_eq!(t.recent().iter().map(|i| i.win).collect::<Vec<_>>(), [CHAT, DOC]);
    }

    #[test]
    fn remembers_a_bounded_number_of_windows() {
        let mut t = Tracker::default();
        for n in 0..50 {
            go(&mut t, n, Win { hwnd: n as isize, pid: 1 }, &[]);
        }
        assert_eq!(t.items.len(), MAX_ITEMS);
        assert_eq!(t.recent()[0].win.hwnd, 48);
    }

    #[test]
    fn titles_and_times() {
        assert_eq!(short_title("報告.docx - Word"), "報告.docx");
        assert_eq!(short_title("main.rs - Ovelo - Visual Studio Code"), "main.rs - Ovelo");
        assert_eq!(short_title("記事本"), "記事本");
        assert_eq!(short_title(" - Word"), "- Word");
        let cue = |title: &str, min| cue_text(&Cue { win: DOC, title: title.into(), away: min * MIN });
        assert_eq!(cue("報告.docx - Word", 12), "回到 報告.docx・12 分鐘前");
        assert_eq!(cue("報告.docx - Word", 125), "回到 報告.docx・2 小時前");
        assert_eq!(cue("二零二六年第四季營運檢討會議紀錄.docx - Word", 5), "回到 二零二六年第四季營運…・5 分鐘前");
    }

    #[test]
    fn hits() {
        assert_eq!(hit(50.0, HEADER_H + 2.0, 2), Some(0));
        assert_eq!(hit(50.0, HEADER_H + ROW_H + 2.0, 2), Some(1));
        assert_eq!(hit(50.0, HEADER_H + ROW_H + 2.0, 1), None, "沒有內容的列不能點");
        assert_eq!(hit(50.0, 5.0, 2), None);
    }
}
