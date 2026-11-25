//! Ovelo 模組介面。
//!
//! 每個功能（時鐘、音樂、Claude 用量…）都是一個實作 [`Module`] 的 crate，只依賴本 crate。
//! 核心負責視窗、動畫、排版、計時器與設定檔；模組只管「收到事件 → 更新狀態 → 要求重繪 → 畫出來」。
//!
//! 效能規則（違反會被核心擋下或在 code review 退回）：
//! - **不准輪詢。** 需要週期更新時用 [`Context::set_timer`]，核心會在面板收起時自動停掉所有計時器。
//! - **面板收起時不會呼叫 [`Module::draw`]。** 要求重繪會被記下來，等面板展開時才畫。
//! - **`draw` 裡不准配置記憶體。** 字串用預先配置好的 `String` 重複寫入，[`Canvas`] 內部也重用緩衝區。
//! - **背景工作開自己的執行緒**，做完用 [`Waker::wake`] 通知，在 [`Event::Wake`] 裡取結果。

mod canvas;
pub mod config;
pub mod json;

pub use canvas::{Align, Canvas, Color, Image, RING_SEGMENTS, Rect, Resources, Size, TextStyle, Theme, rgb};
pub use config::{Table, Value};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

/// 每個模組最多可用的計時器數量（id 0 ~ 15）。
pub const MAX_TIMERS: u8 = 16;

/// 核心送給模組的事件。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    /// 面板展開、模組變成可見。適合在這裡更新資料並啟動計時器。
    Shown,
    /// 面板收起。核心已經停掉這個模組的所有計時器。
    Hidden,
    /// 用 [`Context::set_timer`] 設定的計時器到期（一次性）。
    Timer(u8),
    /// 背景執行緒呼叫了 [`Waker::wake`]。
    Wake,
    /// 在模組範圍內點擊左鍵。座標為模組內的 DIP。
    Click { x: f32, y: f32 },
}

/// 模組透過它向核心提出要求。
pub trait Context {
    /// 下次可見時重畫這個模組。可見時會在本次事件處理完後立刻重畫。
    fn request_redraw(&mut self);
    /// 設定一次性計時器，`ms` 毫秒後收到 [`Event::Timer`]。同 id 重設會取代舊的。
    /// 面板收起時無效（核心會忽略並回傳 false），符合「只在畫面看得到時才計時」的規則。
    fn set_timer(&mut self, id: u8, ms: u32) -> bool;
    fn kill_timer(&mut self, id: u8);
    /// 給背景執行緒用的喚醒器。
    fn waker(&self) -> Waker;
    /// 即時活動：膠囊往兩側拉長，顯示一行訊息，`duration_ms` 後自動收回。
    /// `duration_ms` 為 0 時停留到使用者展開面板看過為止（用於「需要使用者回應」這類不能錯過的事）。
    /// 面板展開時，訊息以醒目的標籤顯示在面板頂端並閃兩下。
    /// 面板收起時也能用（這正是它的用途）。新的活動會取代正在顯示的活動。
    /// `color` 是訊息前小圓點的顏色，通常用 `Accent`（一般）或 `Danger`（警告）。
    fn show_activity(&mut self, text: &str, color: Color, duration_ms: u32);
    /// 收合膠囊右側的小標記（例如輸入法的「中」「英」），面板收起時也看得到。
    /// 最多 [`BADGE_MAX`] 位元組（UTF-8，超過會在字元邊界截斷），空字串＝不顯示。
    /// 值跟目前一樣時什麼都不做；不同時核心只重畫標記那一小塊，全螢幕期間只記住、恢復時畫一次。
    /// 整個膠囊只有一個標記，多個模組都設定時以最後一次為準。
    fn set_badge(&mut self, text: &str);
    /// 大型即時活動（卡片）：膠囊往下展開成 [`RICH_ACTIVITY`] 大小，內容由 [`Module::draw_activity`] 畫，
    /// `duration_ms` 後自動收回（最少 500 ms）。例如 AirPods 連線時顯示左右耳與充電盒電量。
    /// - 只在顯示的當下畫一次；資料變了（例如電量更新）就再呼叫一次，核心會重畫並重新計時。
    /// - 面板展開時不顯示（模組自己的內容就看得到）；全螢幕期間直接丟棄（內容是當下的狀態，事後補看沒有意義）。
    /// - 使用者展開面板、或有新的即時活動（任何模組）時被取代。收回後核心釋放它的 surface。
    fn show_rich_activity(&mut self, duration_ms: u32);
}

/// 大型即時活動的大小（DIP）。核心保證視窗放得下；模組在 [`Module::draw_activity`] 裡以這個大小排版。
/// 上方約 34 DIP 是收合膠囊原本的位置，建議放標題。
pub const RICH_ACTIVITY: Size = Size { w: 340.0, h: 176.0 };

/// 標記最多幾個位元組（UTF-8）。中文字一個 3 位元組。
pub const BADGE_MAX: usize = 12;

/// 固定大小的標記文字緩衝區：更新與繪製都不配置記憶體。核心用它保存 [`Context::set_badge`] 的值。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Badge {
    buf: [u8; BADGE_MAX],
    len: u8,
}

impl Badge {
    /// 設成 `text`（超過 [`BADGE_MAX`] 時在字元邊界截斷）。值有改變時回傳 true。
    pub fn set(&mut self, text: &str) -> bool {
        let mut n = text.len().min(BADGE_MAX);
        while !text.is_char_boundary(n) {
            n -= 1;
        }
        if self.buf[..self.len as usize] == text.as_bytes()[..n] {
            return false;
        }
        self.buf[..n].copy_from_slice(&text.as_bytes()[..n]);
        self.len = n as u8;
        true
    }

    pub fn as_str(&self) -> &str {
        // set 只會寫入完整字元，所以一定是合法 UTF-8
        std::str::from_utf8(&self.buf[..self.len as usize]).unwrap_or("")
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// 功能模組。
pub trait Module {
    /// 唯一識別名稱，也是設定檔區段名：`[module.<id>]`。只能用小寫英文、數字和 `-`。
    fn id(&self) -> &'static str;

    /// 在展開面板中佔的大小（DIP）。核心在排版時讀取；改變時要呼叫 `request_redraw`，
    /// 核心目前只在設定檔重載時重新排版。
    fn size(&self) -> Size;

    /// 套用設定。啟動時和設定檔重載時呼叫；`table` 是 `[module.<id>]` 區段（不存在時為空表）。
    /// 回傳錯誤訊息時，核心會顯示在面板上，模組應保留原本的設定。
    fn configure(&mut self, _table: &Table) -> Result<(), String> {
        Ok(())
    }

    fn event(&mut self, event: Event, cx: &mut dyn Context);

    /// 外部程式透過本機 API 送資料給這個模組（`ovelo-cli` 或 `cmd = "send"` 的請求，見 docs/local-api.md）。
    /// `data` 是整則請求（含 `cmd`、`module` 欄位），只讀自己認得的欄位、忽略其他。
    /// 面板收起時也會呼叫；需要畫面更新時呼叫 `cx.request_redraw()`，展開時才會真的畫。
    fn receive(&mut self, _data: &Table, _cx: &mut dyn Context) {}

    /// 畫出模組內容。Canvas 已經填好背景色，座標原點是模組左上角（DIP）。
    fn draw(&mut self, canvas: &mut Canvas);

    /// 畫大型即時活動（[`Context::show_rich_activity`]）的內容。Canvas 大小為 [`RICH_ACTIVITY`]，已填好背景色。
    /// 只在顯示當下、再次要求、或重新排版時呼叫。預設不畫。
    fn draw_activity(&mut self, _canvas: &mut Canvas) {}
}

/// 讓背景執行緒喚醒模組。可以複製、跨執行緒傳遞。
#[derive(Clone, Copy, Debug)]
pub struct Waker {
    hwnd: isize,
    msg: u32,
    slot: usize,
}

impl Waker {
    /// 由核心建立，模組不需要呼叫。
    #[doc(hidden)]
    pub fn new(hwnd: HWND, msg: u32, slot: usize) -> Self {
        Waker { hwnd: hwnd.0 as isize, msg, slot }
    }

    /// 通知核心在主執行緒送 [`Event::Wake`] 給模組。多次呼叫可能合併成一次事件。
    pub fn wake(&self) {
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as _)), self.msg, WPARAM(self.slot), LPARAM(0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badge_reports_changes_and_truncates_on_char_boundary() {
        let mut b = Badge::default();
        assert!(b.is_empty());
        assert!(b.set("中"));
        assert!(!b.set("中"), "相同的值不算改變");
        assert_eq!(b.as_str(), "中");
        assert!(b.set("英"));
        // 5 個中文字 = 15 位元組，截成 4 個字（12 位元組），不會切到半個字
        assert!(b.set("一二三四五"));
        assert_eq!(b.as_str(), "一二三四");
        assert!(b.set(""));
        assert!(b.is_empty());
    }
}
