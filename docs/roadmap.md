# Ovelo 開發路線

## 第 1 階段：地基（主 session）
- [x] 頂端膠囊視窗：置頂、不搶焦點、不出現在工作列、DPI 正確
- [x] DirectComposition + Direct2D 繪製管線（預設 WARP）
- [x] 彈簧動畫：收合 ↔ 展開，可中途打斷
- [x] 第三種狀態「即時活動」（`Context::show_activity`）
- [x] 點擊穿透
- [x] 深色背景下的辨識度（淡邊框，可在設定檔調整或關閉）
- [x] 裝置遺失時自動重建繪圖層（不洩漏；真正的 TDR 尚未實測）
- [x] 模組介面（trait）與調度（`crates/api`，開發指南見 `docs/modules.md`）
- [x] 設定檔讀取與熱重載（錯誤顯示在面板下方，沿用上一次正確的設定）
- [x] `scripts/measure.ps1` 與第一筆效能紀錄

## 第 2 階段：核心功能
- [x] 音樂控制（`crates/media`：封面、曲名、播放控制、進度、換歌即時活動）
- [x] 同步歌詞（`crates/lyrics`：SMTC 事件取得曲目與進度，向 LRCLIB 查歌詞；預設不啟用，啟用後才連網）
- [x] 時鐘（`crates/clock`）
- [x] 全螢幕偵測：隱藏膠囊、通知延後、離開時摘要（設定 `hide_in_fullscreen`）
- [ ] 追劇模式加強：滑鼠碰到頂端時浮出「還剩 N 分鐘・播完約 HH:MM」（需要音樂模組提供播放進度）

## 第 3 階段：專屬功能
- [x] 本機 API（named pipe）與 `ovelo-cli notify` 指令列工具（見 `docs/local-api.md`）；單一執行個體
- [x] Claude 用量：`ovelo-cli statusline` 橋接 + `claude` 模組（5 小時／每週用量、80%／95% 提醒）
- [x] Claude Code hooks：`ovelo-cli hook` 完成與需要回應時通知（設定見 `docs/claude-code.md`）
- [ ] RustDesk 常用主機與一鍵來回切換（延伸為任意兩視窗快速切換）

## 第 4 階段：擴充性
- [x] 外掛系統（獨立行程 + JSON）：外掛區塊 `widget-<名稱>`，標準輸出入 JSON 雙向、`ovelo-cli widget`（見 `docs/plugins.md`）
- [x] 副螢幕儀表板（`[dashboard]`）：一個模式放大鋪滿另一個螢幕，支援觸控（例如 Xeneon Edge 2560×720）
- [x] 主題、顏色、位置、模組排版自訂（設定視窗：模式、預覽、模組選項、瀏海）
- [x] 設定頁（獨立的 ovelo-settings.exe）
- [ ] 主題匯出匯入

## 第 5 階段：進階
- [ ] 系統通知（`UserNotificationListener`，需確認套件身分需求）
- [ ] 情境模式自動切換
- [x] 麥克風／鏡頭使用指示燈（`crates/privacy`）
- [x] 麥克風靜音（隱私指示燈面板，點一下）
- [x] 剪貼簿歷史（`crates/clipboard`：文字、去重、釘選、略過敏感內容、選用的加密存檔）；圖片與檔案尚未支援
- [x] 檔案置物架（`crates/shelf`：拖進膠囊暫存、拖出、開啟）；拖曳手感待使用者實測
- [x] 回到剛才（`crates/resume`：通話結束或解鎖後，點一下回到原本在做的視窗）；真正鎖定／解鎖待使用者實測
