//! 不碰 Windows 的部分：時間換算與顯示文字（可以直接測試）。

use std::fmt::Write as _;

/// 一個會議。時間是 OLE 日期（天數，小數是一天中的時間，本地時間）。
#[derive(Clone, Debug, PartialEq)]
pub struct Meeting {
    pub subject: String,
    pub location: String,
    pub start: f64,
    pub end: f64,
    pub all_day: bool,
}

/// OLE 日期 → 從當天 0 點起算的分鐘數（四捨五入到分鐘，避免 09:59:59.999 顯示成 09:59）。
pub fn minute_of_day(v: f64) -> u32 {
    ((v - v.floor()) * 1440.0).round() as u32 % 1440
}

/// 兩個 OLE 日期相差幾分鐘（b − a，無條件進位：還剩 30 秒也算 1 分鐘）。
pub fn minutes_between(a: f64, b: f64) -> i64 {
    // 減一點點：OLE 日期是浮點數，剛好 10 分鐘可能算成 10.0000001 而進位成 11
    ((b - a) * 1440.0 - 1e-4).ceil() as i64
}

/// 「09:30–10:00」或「全天」。
pub fn write_range(m: &Meeting, out: &mut String) {
    out.clear();
    if m.all_day {
        out.push_str("全天");
        return;
    }
    let (s, e) = (minute_of_day(m.start), minute_of_day(m.end));
    let _ = write!(out, "{:02}:{:02}–{:02}:{:02}", s / 60, s % 60, e / 60, e % 60);
}

/// 標題列：下一個（或進行中）會議的倒數。`meetings` 已依開始時間排序、都還沒結束。
pub fn write_header(meetings: &[Meeting], now: f64, out: &mut String) {
    out.clear();
    let timed = meetings.iter().find(|m| !m.all_day);
    match timed {
        None if meetings.is_empty() => out.push_str("今天沒有其他會議"),
        None => out.push_str("今天的行程"),
        Some(m) if m.start <= now => {
            let left = minutes_between(now, m.end).max(1);
            let _ = write!(out, "進行中・還有 {}", duration(left));
        }
        Some(m) => {
            let until = minutes_between(now, m.start).max(1);
            let _ = write!(out, "下一個會議・{}後", duration(until));
        }
    }
}

/// 正在開的會。全天行程不算：它整天都在，標起來反而看不出現在該在哪裡。
pub fn is_current(m: &Meeting, now: f64) -> bool {
    !m.all_day && m.start <= now && now < m.end
}

fn duration(min: i64) -> String {
    if min < 60 {
        format!("{min} 分鐘")
    } else if min % 60 == 0 {
        format!("{} 小時", min / 60)
    } else {
        format!("{} 小時 {} 分", min / 60, min % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_the_meeting_not_the_all_day_event() {
        let m = |start: f64, end: f64, all_day| Meeting { subject: String::new(), location: String::new(), start, end, all_day };
        let now = 100.5;
        assert!(!is_current(&m(100.0, 101.0, true), now), "全天行程");
        assert!(is_current(&m(100.4, 100.6, false), now));
        assert!(!is_current(&m(100.6, 100.7, false), now), "還沒開始");
        assert!(!is_current(&m(100.4, 100.5, false), now), "剛結束");
    }

    /// 2026/11/30 的 OLE 日期整數部分（隨便挑一天，計算只用小數）。
    const DAY: f64 = 46356.0;

    fn at(h: u32, m: u32) -> f64 {
        DAY + (h * 60 + m) as f64 / 1440.0
    }

    fn meeting(s: f64, e: f64) -> Meeting {
        Meeting { subject: "週會".into(), location: String::new(), start: s, end: e, all_day: false }
    }

    #[test]
    fn formats_time_range_and_all_day() {
        let mut s = String::new();
        write_range(&meeting(at(9, 30), at(10, 0)), &mut s);
        assert_eq!(s, "09:30–10:00");
        let mut all = meeting(DAY, DAY + 1.0);
        all.all_day = true;
        write_range(&all, &mut s);
        assert_eq!(s, "全天");
    }

    #[test]
    fn minute_of_day_rounds_float_noise() {
        assert_eq!(minute_of_day(at(9, 59) + 0.999 / 1440.0), 600);
        assert_eq!(minute_of_day(at(0, 0)), 0);
    }

    #[test]
    fn header_counts_down_to_next_or_current_meeting() {
        let mut s = String::new();
        write_header(&[meeting(at(10, 0), at(11, 0))], at(9, 50), &mut s);
        assert_eq!(s, "下一個會議・10 分鐘後");
        write_header(&[meeting(at(10, 0), at(11, 30))], at(10, 5), &mut s);
        assert_eq!(s, "進行中・還有 1 小時 25 分");
        write_header(&[meeting(at(14, 0), at(15, 0))], at(12, 0), &mut s);
        assert_eq!(s, "下一個會議・2 小時後");
        write_header(&[], at(12, 0), &mut s);
        assert_eq!(s, "今天沒有其他會議");
    }
}
