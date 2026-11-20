//! 時鐘模組：顯示時間、日期與星期。
//!
//! 效能重點：
//! - 面板收起時完全不計時（核心會自動停掉計時器）。
//! - 展開時只在「下一個整分」喚醒一次，不是每秒更新。
//! - 字串存在結構裡重複寫入，更新與繪製都不配置記憶體。

use std::fmt::Write as _;

use ovelo_api::{Align, Canvas, Color, Context, Event, Module, Rect, Size, Table, TextStyle};
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::System::SystemInformation::GetLocalTime;

const TICK: u8 = 0;
const WEEKDAYS: [&str; 7] = ["日", "一", "二", "三", "四", "五", "六"];

pub struct Clock {
    hour12: bool,
    show_date: bool,
    time: String,
    date: String,
}

impl Default for Clock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock {
    pub fn new() -> Self {
        Clock { hour12: false, show_date: true, time: String::with_capacity(16), date: String::with_capacity(32) }
    }

    fn refresh(&mut self, now: &SYSTEMTIME) {
        format_time(now.wHour, now.wMinute, self.hour12, &mut self.time);
        format_date(now.wMonth, now.wDay, now.wDayOfWeek, &mut self.date);
    }

    /// 排定在下一個整分鐘後一點點喚醒，確保醒來時分鐘數已經換了。
    fn schedule(now: &SYSTEMTIME, cx: &mut dyn Context) {
        let elapsed = u32::from(now.wSecond) * 1000 + u32::from(now.wMilliseconds);
        cx.set_timer(TICK, 60_000 - elapsed.min(59_999) + 30);
    }

    fn tick(&mut self, cx: &mut dyn Context) {
        let now = unsafe { GetLocalTime() };
        self.refresh(&now);
        cx.request_redraw();
        Self::schedule(&now, cx);
    }
}

impl Module for Clock {
    fn id(&self) -> &'static str {
        "clock"
    }

    fn size(&self) -> Size {
        // 12 小時制多了「上午／下午」，要加寬，否則大字會超出卡片
        Size { w: if self.hour12 { 216.0 } else { 168.0 }, h: if self.show_date { 84.0 } else { 60.0 } }
    }

    fn configure(&mut self, table: &Table) -> Result<(), String> {
        // 先全部驗證，有錯就不套用，保留原本的設定
        let hour12 = table.bool("hour12")?.unwrap_or(false);
        let show_date = table.bool("show_date")?.unwrap_or(true);
        self.hour12 = hour12;
        self.show_date = show_date;
        Ok(())
    }

    fn event(&mut self, event: Event, cx: &mut dyn Context) {
        match event {
            Event::Shown | Event::Timer(TICK) => self.tick(cx),
            _ => {}
        }
    }

    fn draw(&mut self, canvas: &mut Canvas) {
        let Size { w, h } = canvas.size();
        canvas.fill(Rect::new(0.0, 0.0, w, h), Color::Surface, 14.0);
        if self.show_date {
            canvas.text(&self.time, Rect::new(0.0, 8.0, w, 48.0), TextStyle::Display, Color::Text, Align::Center);
            canvas.text(&self.date, Rect::new(0.0, 56.0, w, 20.0), TextStyle::Small, Color::TextDim, Align::Center);
        } else {
            canvas.text(&self.time, Rect::new(0.0, 0.0, w, h), TextStyle::Display, Color::Text, Align::Center);
        }
    }
}

fn format_time(hour: u16, minute: u16, hour12: bool, out: &mut String) {
    out.clear();
    if hour12 {
        let period = if hour < 12 { "上午" } else { "下午" };
        let h = match hour % 12 {
            0 => 12,
            h => h,
        };
        let _ = write!(out, "{period} {h}:{minute:02}");
    } else {
        let _ = write!(out, "{hour:02}:{minute:02}");
    }
}

fn format_date(month: u16, day: u16, weekday: u16, out: &mut String) {
    out.clear();
    let wd = WEEKDAYS.get(usize::from(weekday)).copied().unwrap_or("?");
    let _ = write!(out, "{month}月{day}日 星期{wd}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_formats() {
        let mut s = String::new();
        format_time(15, 5, false, &mut s);
        assert_eq!(s, "15:05");
        format_time(15, 5, true, &mut s);
        assert_eq!(s, "下午 3:05");
        format_time(0, 0, true, &mut s);
        assert_eq!(s, "上午 12:00");
        format_time(12, 30, true, &mut s);
        assert_eq!(s, "下午 12:30");
        format_time(9, 7, false, &mut s);
        assert_eq!(s, "09:07");
    }

    #[test]
    fn date_format() {
        let mut s = String::new();
        format_date(11, 20, 5, &mut s);
        assert_eq!(s, "11月20日 星期五");
        format_date(1, 1, 0, &mut s);
        assert_eq!(s, "1月1日 星期日");
    }

    #[test]
    fn reuses_buffers_without_reallocating() {
        let mut clock = Clock::new();
        let cap = (clock.time.capacity(), clock.date.capacity());
        let now = SYSTEMTIME { wMonth: 12, wDay: 31, wDayOfWeek: 3, wHour: 23, wMinute: 59, ..Default::default() };
        for _ in 0..100 {
            clock.refresh(&now);
        }
        assert_eq!((clock.time.capacity(), clock.date.capacity()), cap);
    }

    #[test]
    fn configure_rejects_bad_types_and_keeps_old_values() {
        let mut clock = Clock::new();
        let good = ovelo_api::config::parse("hour12 = true").unwrap();
        clock.configure(&good).unwrap();
        assert!(clock.hour12);
        let bad = ovelo_api::config::parse("hour12 = false\nshow_date = \"no\"").unwrap();
        assert!(clock.configure(&bad).is_err());
        assert!(clock.hour12, "設定有錯時不應套用任何一項");
    }
}
