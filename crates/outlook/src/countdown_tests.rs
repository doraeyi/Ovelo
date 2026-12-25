//! 倒數文字什麼時候更新（不連 Outlook）。

use ovelo_api::{Color, Context, Event, Module, Placement, Waker};

use crate::com::{Fetch, now_ole};
use crate::logic::Meeting;
use crate::{Outlook, TICK};

/// 記住有沒有排計時器。
#[derive(Default)]
struct Cx {
    timer: bool,
}

impl Context for Cx {
    fn request_redraw(&mut self) {}
    fn set_timer(&mut self, id: u8, _: u32) -> bool {
        self.timer |= id == TICK;
        true
    }
    fn kill_timer(&mut self, _: u8) {}
    fn waker(&self) -> Waker {
        Waker::new(Default::default(), 0, 0)
    }
    fn show_activity(&mut self, _: &str, _: Color, _: u32) {}
    fn set_badge(&mut self, _: &str) {}
    fn show_rich_activity(&mut self, _: u32, _: Placement) {}
}

const MINUTE: f64 = 1.0 / 1440.0;

fn meeting(subject: &str, start: f64, end: f64) -> Meeting {
    Meeting { subject: subject.to_owned(), location: String::new(), start, end, all_day: false }
}

/// 面板收起來 40 分鐘後的樣子：會議是那時候讀到的，文字也停在那時候。
fn closed_for_40_minutes() -> Outlook {
    let now = now_ole();
    let mut m = Outlook::new();
    let meetings = vec![
        meeting("已經開完", now - 35.0 * MINUTE, now - 5.0 * MINUTE),
        meeting("下一個", now + 20.5 * MINUTE, now + 50.0 * MINUTE),
    ];
    m.apply(Fetch::Ok { meetings, now: now - 40.0 * MINUTE }, &mut Cx::default());
    assert_eq!(m.header, "下一個會議・5 分鐘後");
    // 假裝還在等 Outlook 回答，測試就不會真的去連
    m.loading = Some(std::sync::mpsc::channel().1);
    m
}

#[test]
fn reopening_updates_the_countdown_before_outlook_answers() {
    let mut m = closed_for_40_minutes();
    let mut cx = Cx::default();
    m.event(Event::Shown, &mut cx);
    assert_eq!(m.header, "下一個會議・21 分鐘後");
    assert_eq!(m.lines.len(), 1, "開完的會議不再列出來");
    assert!(cx.timer, "Outlook 一直沒回答時，倒數還是會繼續走");
}

#[test]
fn a_failed_read_does_not_keep_the_old_countdown() {
    let mut m = closed_for_40_minutes();
    m.apply(Fetch::Failed("忙線中".to_owned()), &mut Cx::default());
    assert_eq!(m.header, "Outlook 會議");
    assert_eq!(m.status, "讀取行事曆失敗：忙線中");
}
