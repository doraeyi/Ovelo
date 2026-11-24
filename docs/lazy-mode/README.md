# 偷懶模式（子母畫面）原型結論 — 2026-11-24

使用者需求：膠囊展開後點「偷懶模式」，膠囊變成長方形顯示正在播放的影片（類似子母畫面）；
點一下固定懸浮，再點一下變回動態島。**不能用的情況就不要顯示「偷懶模式」按鈕。**

原型：`src/main.rs`（獨立小專案，用法 `thumbprobe list`、`thumbprobe show <plain|rgn|inset> <秒> [hwnd]`）。

## 做法：DWM 縮圖（DwmRegisterThumbnail）
- 能在 Ovelo 這種視窗（WS_POPUP + TOPMOST + TOOLWINDOW + NOACTIVATE + NOREDIRECTIONBITMAP + DirectComposition）
  正常顯示另一個視窗的即時畫面。
- 顯示期間本行程 CPU 0.0 ms（3 秒 × 3 次）：每一幀都由 DWM 合成，我們不碰影格。DWM 那邊的 GPU 成本未量測。
- 不用 Windows.Graphics.Capture：要逐格複製，CPU/GPU/記憶體都高。

## 圓角：縮圖不受任何裁切
- DirectComposition 的圓角 clip 裁不到縮圖（plain）；`SetWindowRgn` 圓角區域也裁不到（rgn）。見 corners.png。
- 可行：**內縮**（inset）——膠囊圓角深色底，影片內縮 12 px 放在裡面，像小電視。見 thumb_inset.png。
- 不建議：未公開的 `DwmpCreateSharedThumbnailVisual`（可轉成 DComp visual 再裁圓角），Windows 更新可能失效。

## 何時「可用」（不可用就不顯示按鈕）
1. 有 SMTC 媒體工作階段。
2. 找得到可見、未縮到最小（!IsIconic）、未隱藏（DWMWA_CLOAKED = 0）的頂層視窗，**標題包含 SMTC 的曲名**。
   - Chrome／Edge 的視窗標題是目前分頁的標題，所以這條同時保證「影片是該視窗目前顯示的分頁」。
   - 實測：使用者的 YouTube 在背景分頁時，沒有任何視窗標題對得上 → 判定不可用（正確，Chrome 不畫背景分頁）。
3. 不是已知有 DRM 的來源（Netflix、Disney+ 等會是黑畫面）。DRM 無法事先偵測，只能用 App／視窗標題黑名單，不保證完整。
- 可用狀態要事件驅動更新：SMTC 事件（已有）+ `SetWinEventHook` 的 EVENT_OBJECT_NAMECHANGE（換分頁改標題）、
  EVENT_SYSTEM_MINIMIZESTART/END。只在面板展開時掛 hook，收起時拿掉。待原型驗證。

## 已決定：影片區域「第一次讓使用者框選」（2026-11-24 使用者決定）
建議流程（細節實作時再調）：
1. 點「偷懶模式」時，若這個來源還沒有記住的範圍，就在來源視窗上蓋一層半透明的框選視窗，
   提示「拖曳框出影片範圍，Enter 確定、Esc 取消」。
2. 範圍存成來源視窗內容區的**比例**（0~1），視窗改大小後仍大致對得上；用 `rcSource` 裁切，等比顯示。
3. 記住的單位：`exe + 網站`。瀏覽器從視窗標題取網站名，例如「… - YouTube - Google Chrome」→ `chrome.exe|YouTube`；
   一般 App 只用 exe。
4. 存在獨立的狀態檔（例如 `%APPDATA%\Ovelo\lazy-regions.toml`），不要寫進使用者手動編輯的 config.toml。
5. 子母畫面上要有「重新框選」的入口（例如滑鼠停在上面時出現的小按鈕），因為 YouTube 一般／劇院模式的位置不同。
6. 框選視窗是要接收拖曳的新視窗，只在框選時建立、結束就銷毀，平常不佔資源。

## 長寬比
- 原型直接拉伸，正式版依框選範圍的長寬比決定子母畫面大小（上限例如 480×270），或等比 letterbox。

## 需要核心配合（主 session）
- 視窗大小目前固定為「展開後的最大尺寸」，子母畫面需要更大的長方形（例如 480×270 以上）。
- 新狀態「固定懸浮」：點一下後滑鼠離開也不收起；再點一下回到動態島。
- 縮圖掛在核心的 HWND 上，位置要跟著膠囊形狀動畫同步（縮圖不能做 DComp 動畫，只能在動畫結束後顯示）。
- 全螢幕偵測：來源視窗不能切成全螢幕，否則膠囊會被隱藏。
