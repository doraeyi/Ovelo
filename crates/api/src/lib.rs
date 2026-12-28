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
mod list;

pub use canvas::{Align, Canvas, Color, Image, RING_SEGMENTS, Rect, Resources, Size, TextStyle, Theme, contrast, rgb};
pub use config::{Table, Value};
pub use list::ListView;

use std::path::PathBuf;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::DirectComposition::{IDCompositionDesktopDevice, IDCompositionVisual2};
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
    /// 滑鼠在模組範圍內滾動滾輪（只在面板展開時）。座標為模組內的 DIP。
    /// `notches`：滾了幾格，往上（遠離使用者）為正，觸控板可能有小數。
    Wheel { x: f32, y: f32, notches: f32 },
    /// 系統剪貼簿的內容變了（只送給 [`Module::watches_clipboard`] 回傳 true 的模組，收合時也會送）。
    /// 內容要自己在背景執行緒讀：剪貼簿可能被其他程式占用，不可以在這裡等。
    ClipboardChanged,
    /// 使用者正拖著檔案停在膠囊或面板上（true）／離開或放下（false）。只送給 [`Module::accepts_files`] 的模組。
    FilesHover(bool),
    /// 檔案放下了，用 [`Context::take_dropped_files`] 取得路徑。面板還沒展開時也可能收到。
    FilesDropped,
    /// 使用者點了這個模組用 [`Context::show_action`] 顯示的即時活動。
    ActivityClicked,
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
    /// 可以點的即時活動：樣子和 [`Context::show_activity`] 一樣，但顯示期間滑鼠移上去不會展開面板，
    /// 點一下膠囊就收起來，並送 [`Event::ActivityClicked`] 給這個模組。
    /// 只用在「點一下就能完成」的事；沒點的話時間到自己收掉。面板展開時只顯示文字，不能點。
    fn show_action(&mut self, text: &str, color: Color, duration_ms: u32) {
        self.show_activity(text, color, duration_ms);
    }
    /// 收合膠囊右側的小標記（例如輸入法的「中」「英」），面板收起時也看得到。
    /// 最多 [`BADGE_MAX`] 位元組（UTF-8，超過會在字元邊界截斷），空字串＝不顯示。
    /// 第一個字是 Segoe Fluent Icons 的圖示字元（U+E000–U+F8FF）時，用圖示字型、警示色畫。
    /// 值跟目前一樣時什麼都不做；不同時核心只重畫標記那一小塊，全螢幕期間只記住、恢復時畫一次。
    /// 整個膠囊只有一個標記位置：每個模組各自記住自己的，核心顯示圖示標記優先、其次最近設定的那個；
    /// 模組清掉自己的標記（設成空字串）時，會改顯示其他模組的。
    fn set_badge(&mut self, text: &str);
    /// 收合膠囊中間的一行文字（例如正在播放的歌名），使用者在設定開啟 `[capsule] now_playing` 時取代膠囊文字。
    /// 空字串＝不顯示（回到膠囊文字）。值跟目前一樣時什麼都不做；不同時核心重畫膠囊背景一次，
    /// 所以只在內容真的改變時呼叫（例如換歌），不要逐秒更新。全螢幕期間只記住，恢復時畫一次。
    fn set_caption(&mut self, _text: &str) {}
    /// 大型即時活動（卡片）：膠囊往下展開成 [`RICH_ACTIVITY`] 大小，內容由 [`Module::draw_activity`] 畫，
    /// `duration_ms` 後自動收回（最少 500 ms）。例如 AirPods 連線時顯示左右耳與充電盒電量。
    /// - 只在顯示的當下畫一次；資料變了（例如電量更新）就再呼叫一次，核心會重畫並重新計時。
    /// - 面板展開時不顯示（模組自己的內容就看得到）；全螢幕期間直接丟棄（內容是當下的狀態，事後補看沒有意義）。
    /// - 使用者展開面板、或有新的即時活動（任何模組）時被取代。收回後核心釋放它的 surface。
    ///
    /// `placement`：在膠囊往下展開（`Capsule`，上面三點），或螢幕右下角另開的卡片（`BottomRight`）。
    /// 右下角卡片面板展開中也顯示、不被新的即時活動取代、點一下就收回；全螢幕期間同樣丟棄。
    fn show_rich_activity(&mut self, duration_ms: u32, placement: Placement);
    /// 剛放下的檔案路徑（取走後就清空），在 [`Event::FilesDropped`] 裡呼叫。
    fn take_dropped_files(&mut self) -> Vec<PathBuf> {
        Vec::new()
    }
    /// 模組區塊底下的空 visual（在模組自己的 surface 下面、核心卡片上面），給要顯示 Direct2D 畫不出來的內容
    /// （例如擷取的影片畫面）的模組掛自己的 DirectComposition 內容。只在面板上看得到時回傳 `Some`；
    /// 見 [`Backdrop`]。預設沒有。
    fn backdrop(&self) -> Option<Backdrop> {
        None
    }
}

/// 模組區塊的底層 visual。核心已設好位置（整張等高卡片，可能比模組高）與圓角裁切；模組只能改它的內容（`SetContent`）、
/// 變換與效果，**不准加子 visual 以外的東西到核心的樹上**。改完要自己呼叫 `device.Commit()`。
/// - 面板收起、模組換頁時核心不會清它；模組在 `Hidden` 時自己 `SetContent(None)` 並 Commit，閒置不留資源。
/// - 核心重建繪圖裝置時會換一個新的 visual，舊的就不在畫面上了；模組每次 `Shown` 都重新取一次。
#[derive(Clone)]
pub struct Backdrop {
    pub device: IDCompositionDesktopDevice,
    pub visual: IDCompositionVisual2,
    /// 區塊大小（像素）。
    pub width: u32,
    pub height: u32,
}

/// 大型即時活動的大小（DIP）。核心保證視窗放得下；模組在 [`Module::draw_activity`] 裡以這個大小排版。
/// 上方約 34 DIP 是收合膠囊原本的位置，建議放標題。
/// 卡片零件的進場動畫（秒、DIP）。由 DirectComposition 執行，彈簧曲線與膠囊相同。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Intro {
    /// 不動。
    Still,
    /// 從下方 `dy` 處浮上來並淡入。
    Rise { dy: f32, delay: f32 },
    /// 從左邊往右長出來（電量填色）。
    Grow { delay: f32 },
    /// 以左下角為軸往上掀 `angle` 度並抬高 `dy`（盒蓋打開），停在打開的樣子。
    Lift { dy: f32, angle: f32, delay: f32 },
    /// 逐格動畫（sprite sheet）：`count` 格由左到右、由上到下排成每列 `cols` 格，每秒 `fps` 格。
    /// `looping` 為 false 時播完停在最後一格；true 時一直循環（例如旋轉），直到卡片收回。
    /// [`Module::draw_activity_layer`] 收到的 Canvas 是整張 sheet（`rect.w * cols` × `rect.h * 列數`），畫滿即可；
    /// 換格由 DirectComposition 執行，不會再呼叫模組。資料更新重畫時，循環的零件會從頭再轉，不循環的停在最後一格。
    Frames { count: u16, cols: u16, fps: f32, delay: f32, looping: bool },
}

/// 卡片上的一個零件：在卡片裡的範圍（DIP）與進場動畫。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layer {
    pub rect: Rect,
    pub intro: Intro,
}

/// 大型即時活動顯示在哪裡。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Placement {
    /// 膠囊往下展開成卡片（面板展開中不顯示）。
    #[default]
    Capsule,
    /// 主工作列所在螢幕的右下角（工作區域內），與通知區域同一個角落。面板展開中也會顯示。
    BottomRight,
}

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

    /// 滑鼠停在模組內 `(x, y)`（DIP）時要顯示的提示文字；按鈕都要有（CLAUDE.md 第 7 節）。
    /// 核心只在面板展開、滑鼠移動時呼叫，停留約半秒才顯示，所以這裡只做判斷、不要做重的事。預設沒有提示。
    fn tooltip(&self, _x: f32, _y: f32) -> Option<&str> {
        None
    }

    /// 要收到 [`Event::ClipboardChanged`] 時回傳 true。只要有一個模組要，核心才註冊剪貼簿監聽；
    /// 沒有就完全不註冊。只在模組清單改變時問一次。
    fn watches_clipboard(&self) -> bool {
        false
    }

    /// 要接收拖進來的檔案時回傳 true。只要有一個模組要，核心才初始化 OLE 並註冊拖放；沒有就完全不碰。
    /// 有多個時交給第一個。拖著檔案停在膠囊上會自動展開到有這個模組的模式，拖曳期間面板不收合。
    fn accepts_files(&self) -> bool {
        false
    }

    /// 使用者從模組內 `(x, y)`（按下的位置，DIP）開始拖曳時，要拖出去的檔案。空的代表這裡不能拖。
    /// 核心用 OLE 拖曳交給目的程式，只提供「複製」與「建立連結」，不提供「搬移」，原檔不會被移走。
    /// 只對 [`Module::accepts_files`] 的模組、在膠囊面板上有效（副螢幕儀表板上不能拖）。
    fn drag_files(&self, _x: f32, _y: f32) -> Vec<PathBuf> {
        Vec::new()
    }

    /// 面板上同一列的卡片等高（取最高的模組），比較矮的模組預設在卡片裡垂直置中。
    /// 有標題列、內容往下排的模組（清單、用量）回傳 true，改成貼齊卡片上緣。
    fn anchor_top(&self) -> bool {
        false
    }

    /// 回傳 true 時，模組的區塊撐滿整張等高卡片，而不是只有 [`Module::size`] 的高度（給有滿版背景的模組）。
    /// 實際大小用 `Canvas::size` 取得，可能比 `size()` 高；儀表板上沒有等高卡片，照 `size()` 的大小。
    fn fill_card(&self) -> bool {
        false
    }

    /// 這個區塊實際多高（DIP）。撐滿卡片的清單用它決定顯示幾列（見 [`ListView`]）。預設忽略。
    /// 核心在畫、點擊、滾輪、提示與拖曳之前都會呼叫：同一個模組同時在面板和儀表板上時，兩邊的高度可能不同。
    /// 呼叫很頻繁，只記下數字，不要做其他事。
    fn set_height(&mut self, _height: f32) {}

    /// 畫出模組內容。背景是透明的，模組自己畫卡片底（`Color::Surface`、圓角 14）；
    /// 核心會在底下畫一張同色、同寬、和同列最高模組等高的卡片。座標原點是模組左上角（DIP）。
    fn draw(&mut self, canvas: &mut Canvas);

    /// 畫大型即時活動（[`Context::show_rich_activity`]）的內容。Canvas 大小為 [`RICH_ACTIVITY`]，已填好背景色。
    /// 只在顯示當下、再次要求、或重新排版時呼叫。預設不畫。
    fn draw_activity(&mut self, _canvas: &mut Canvas) {}

    /// 卡片上要單獨動起來的零件（例如盒蓋、耳機、電池的填色）。每個零件是一層，核心各畫一次，
    /// 再交給 DirectComposition 播 [`Intro`] 進場動畫：不逐幀重畫，不佔我們的 CPU。
    /// 底圖（[`Module::draw_activity`]）不要畫這些零件。預設沒有零件。
    fn activity_layers(&self) -> &[Layer] {
        &[]
    }

    /// 畫第 `index` 個零件。Canvas 大小為該零件的 `rect`（[`Intro::Frames`] 時為整張 sheet），原點在零件左上角，背景透明。
    fn draw_activity_layer(&mut self, _index: usize, _canvas: &mut Canvas) {}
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

/// 多行文字接成一行：膠囊、區塊和清單的一列都只有一行，第二行以後會看不到。行內的空白不動。
pub fn one_line(text: &str) -> String {
    let lines = text.split(['\n', '\r', '\x0B', '\x0C', '\u{85}', '\u{2028}', '\u{2029}']);
    lines.map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_joined_with_a_space() {
        assert_eq!(one_line("第一行\r\n\n  第二行  a  b\u{2028}c\n"), "第一行 第二行  a  b c");
        assert_eq!(one_line(" \n "), "");
    }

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
