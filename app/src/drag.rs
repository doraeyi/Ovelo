//! 檔案拖進、拖出的流程（OLE 介面在 dragdrop.rs）。誰要檔案由模組決定（`Module::accepts_files`），核心只負責：
//!
//! - 有模組要才註冊拖放；拖到收合的膠囊上，停留 `hover_delay_ms` 後展開到有那個模組的模式。
//! - 拖曳期間面板不收合；結束後依滑鼠還在不在面板上，回到平常的規則。
//! - 在面板上按住拖動時，問模組要拖出哪些檔案。

use std::path::PathBuf;

use ovelo_api::Event;
use windows::Win32::Foundation::{LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::SystemServices::{MK_LBUTTON, MK_RBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, SetTimer, WindowFromPoint};
use windows::core::Result;

use crate::{App, TIMER_COLLAPSE, TIMER_EXPAND, Target, WM_APP_DRAG, check, dragdrop};

/// 按住移動超過這個距離（DIP）才算拖曳，否則放開時是點擊。
const THRESHOLD: f32 = 4.0;

#[derive(Default)]
pub struct State {
    /// 已向系統註冊拖放。
    registered: bool,
    /// 有人拖著檔案停在膠囊或面板上。
    over: bool,
    /// 正在從面板拖出去。
    out: bool,
    /// 左鍵按下的位置（視窗座標，像素）；還沒變成拖曳。
    press: Option<(i32, i32)>,
    /// 這次按下已經變成拖曳：按 Esc 取消後才放開左鍵時，不要當成點擊。
    skip_click: bool,
}

impl State {
    pub fn active(&self) -> bool {
        self.over || self.out
    }
}

fn point(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

impl App {
    /// 要接收檔案的模組。
    fn file_module(&self) -> Option<usize> {
        self.slots.iter().position(|s| s.module.accepts_files())
    }

    pub(crate) fn sync_drop_target(&mut self) {
        let want = self.file_module().is_some();
        if want && !self.drag.registered {
            self.drag.registered = dragdrop::register(self.hwnd, WM_APP_DRAG).is_ok();
        } else if !want {
            self.close_drop_target();
            self.drag.over = false;
        }
    }

    pub(crate) fn close_drop_target(&mut self) {
        if std::mem::take(&mut self.drag.registered) {
            dragdrop::revoke(self.hwnd);
        }
    }

    /// 進入全螢幕：視窗要隱藏了，不再等拖曳結束。
    pub(crate) fn cancel_drag(&mut self) {
        self.drag.press = None;
        if std::mem::take(&mut self.drag.over)
            && let Some(i) = self.file_module()
        {
            self.dispatch(i, Event::FilesHover(false));
        }
    }

    // ── 拖進來 ────────────────────────────────────────────

    /// dragdrop.rs 的通知。回傳是否接受。
    pub(crate) fn on_drag(&mut self, what: usize) -> bool {
        match what {
            dragdrop::ENTER => self.on_drag_enter(),
            _ => {
                self.on_drag_end(what == dragdrop::DROP);
                true
            }
        }
    }

    fn on_drag_enter(&mut self) -> bool {
        let Some(i) = self.file_module().filter(|_| !self.fullscreen) else {
            return false;
        };
        self.drag.over = true;
        self.clear_tip();
        self.kill_timer(TIMER_COLLAPSE);
        self.dispatch(i, Event::FilesHover(true));
        // 和滑鼠停留一樣等一下才展開：只是路過膠囊的拖曳不打擾
        if !self.on_panel(i) {
            self.expand_pending = true;
            unsafe { SetTimer(Some(self.hwnd), TIMER_EXPAND, self.config.hover_delay_ms.max(1), None) };
        }
        check(self.hwnd, self.flush());
        true
    }

    /// 拖著檔案要展開時，先切到有置物架的模式。平常展開不做任何事。
    pub(crate) fn show_drop_page(&mut self) -> Result<()> {
        if !self.drag.over {
            return Ok(());
        }
        let Some(id) = self.file_module().map(|i| self.slots[i].module.id()) else {
            return Ok(());
        };
        let has = |page: usize| self.config.pages.get(page).is_some_and(|p| p.modules.iter().any(|m| m == id));
        if has(self.page) {
            return Ok(());
        }
        match (0..self.config.pages.len()).find(|&p| has(p)) {
            Some(page) => self.switch_page(page),
            None => Ok(()),
        }
    }

    fn on_drag_end(&mut self, dropped: bool) {
        // 放下時一律交給模組，就算 over 已經被提早清掉
        if std::mem::take(&mut self.drag.over) || dropped {
            self.kill_timer(TIMER_EXPAND);
            self.expand_pending = false;
            if let Some(i) = self.file_module() {
                self.dispatch(i, Event::FilesHover(false));
                if dropped {
                    self.dispatch(i, Event::FilesDropped);
                }
            }
            check(self.hwnd, self.flush());
            self.settle_mouse();
        }
        // 沒有模組取走的話不要留著
        dragdrop::take_dropped();
    }

    // ── 拖出去 ────────────────────────────────────────────

    pub(crate) fn on_press(&mut self, lp: LPARAM) {
        self.drag.press = Some(point(lp));
        self.drag.skip_click = false;
    }

    /// 放開左鍵。回傳是否算點擊。
    pub(crate) fn on_release(&mut self) -> bool {
        self.drag.press = None;
        !std::mem::take(&mut self.drag.skip_click)
    }

    /// 滑鼠移動：按住左鍵移動夠遠時，問按下位置的模組要拖出哪些檔案。空的代表沒有開始拖曳。
    pub(crate) fn drag_start(&mut self, wp: WPARAM, lp: LPARAM) -> Vec<PathBuf> {
        // 拖曳期間滑鼠訊息都歸來源程式；沒按任何鍵還收得到，代表來源沒通知就結束了（例如當掉）
        if self.drag.over && wp.0 as u32 & (MK_LBUTTON.0 | MK_RBUTTON.0) == 0 {
            self.on_drag_end(false);
        }
        let Some((px, py)) = self.drag.press else {
            return Vec::new();
        };
        if wp.0 as u32 & MK_LBUTTON.0 == 0 {
            self.drag.press = None;
            return Vec::new();
        }
        let (x, y) = point(lp);
        let limit = THRESHOLD * self.layout.scale;
        if ((x - px).abs() as f32) < limit && ((y - py).abs() as f32) < limit {
            return Vec::new();
        }
        self.drag.press = None;
        if self.target != Target::Expanded || !self.drag.registered {
            return Vec::new();
        }
        let (x, y) = self.layout.client_to_dip(px, py);
        let Some(n) = self.layout.slots.iter().position(|r| r.contains(x, y)) else {
            return Vec::new();
        };
        let r = self.layout.slots[n];
        let module = &self.slots[self.shown[n]].module;
        let files = if module.accepts_files() { module.drag_files(x - r.x, y - r.y) } else { Vec::new() };
        if !files.is_empty() {
            self.drag.out = true;
            self.drag.skip_click = true;
            self.clear_tip();
            self.kill_timer(TIMER_COLLAPSE);
        }
        files
    }

    pub(crate) fn on_drag_out_done(&mut self) {
        self.drag.out = false;
        self.settle_mouse();
    }

    /// 拖曳結束：拖曳期間收不到滑鼠進出的訊息，依現在的位置補上。
    fn settle_mouse(&mut self) {
        self.tracking_mouse = false;
        let mut pt = POINT::default();
        unsafe {
            if GetCursorPos(&mut pt).is_ok() && WindowFromPoint(pt) == self.hwnd {
                let _ = ScreenToClient(self.hwnd, &mut pt);
                let lp = (pt.y as u16 as u32) << 16 | pt.x as u16 as u32;
                self.on_mouse_move(LPARAM(lp as isize));
            } else {
                self.on_mouse_leave();
            }
        }
    }
}
