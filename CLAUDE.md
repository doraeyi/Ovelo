# Ovelo 開發規範

Ovelo 是 Windows 10/11 上的頂端動態膠囊（類似動態島）。名字取自 **Over**（在上方）+ **Velo**（速度）。

**效能是第一優先。** 任何功能、任何依賴、任何寫法，跟效能衝突時，以效能為準；真的要取捨，先記錄理由再做。

所有 session 開工前都要讀完這份文件。修改這份文件本身要經過使用者同意。

---

## 1. 效能預算（硬性指標）

| 指標 | 目標 | 上限（超過即為退步） |
|---|---|---|
| 閒置記憶體（Private Working Set） | ≤ 15 MB | 25 MB |
| 閒置 CPU | 0%（沒有任何週期性喚醒） | 60 秒內 CPU 時間 < 10 ms |
| 展開／收合動畫 | 跟上螢幕更新率，不掉幀 | 動畫期間 UI 執行緒 CPU < 5%（單核） |
| 冷啟動到膠囊出現 | ≤ 150 ms | 300 ms |
| Release 執行檔大小 | ≤ 3 MB | 5 MB |
| 全螢幕／追劇模式 | 0 次繪製、0 次計時器喚醒 | — |

- 每次合併前跑 `scripts/measure.ps1`，結果追加到 `docs/perf-log.md`。
- 任何指標比上一筆退步超過 10%，必須在 perf-log 寫明原因，否則不能合併。

## 2. 核心原則

1. **事件驅動，禁止輪詢。** 不准用「每 N 毫秒檢查一次」。一律用系統事件：
   - 滑鼠進出：`WM_MOUSEMOVE` + `TrackMouseEvent(TME_LEAVE)`
   - 前景視窗／全螢幕：`SetWinEventHook`、AppBar 的 `ABN_FULLSCREENAPP` 通知（待原型驗證）
   - 媒體：`GlobalSystemMediaTransportControlsSessionManager` 的事件
   - 設定檔變更：`ReadDirectoryChangesW`
   - 唯一例外：只在**畫面看得到**時才跑的計時器，例如展開時的音樂進度條。收合或隱藏時必須停掉。
2. **沒變就不畫。** 用 dirty flag，狀態沒變不重繪。
3. **動畫交給 GPU 合成器。** 用 DirectComposition 的屬性動畫（`IDCompositionAnimation`），由 DWM 執行，不在我們的執行緒逐幀計算。彈簧曲線事先算成數段三次曲線。
4. **繪製路徑零配置。** 畫面更新時不准 `Vec::new`、`String::format`、建立新的 brush 或 text format；這些全部在初始化時建好、重複使用。
5. **核心不准被外掛拖慢。** 外掛一律在獨立行程執行，透過 named pipe 傳 JSON；核心對每個外掛限制更新頻率。
6. **能用系統的就不要自己帶。** 圖片解碼用 WIC，文字用 DirectWrite，不引入圖片或字型相關的 crate。

## 3. 技術架構

- **語言**：Rust（stable，edition 2024），Windows API 只透過微軟官方的 `windows` crate 呼叫。
- **行程與執行緒**：
  - 單一行程。主執行緒跑 Win32 訊息迴圈，所有 UI 狀態只在主執行緒上改。
  - 不使用 tokio 或任何 async runtime。需要背景工作的模組開自己的執行緒或使用 WinRT 非同步回呼，結果用 `PostMessage(WM_APP + n)` 丟回主執行緒。
- **視窗**：
  - 一個 `WS_POPUP` 視窗，擴充樣式 `WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP`。
  - 視窗大小固定為「展開後的最大尺寸」，膠囊形狀用 DirectComposition 的 clip 動畫做，**不在動畫中改視窗大小**。
  - 點擊穿透：用 `SetWindowRgn` 設定可點擊範圍，只在動畫開始（展開）和結束（收合）時各改一次（待原型驗證）。
  - 必須支援 Per-Monitor DPI Awareness V2。
- **繪製**：Direct2D（`ID2D1DeviceContext`）畫進 DirectComposition surface。只重畫有變動的 surface。
- **本機 API**：named pipe `\\.\pipe\ovelo`。`ovelo.exe notify "..."` 這類 CLI 指令透過 pipe 傳給執行中的 Ovelo。不開 TCP 埠。
- **設定**：`%APPDATA%\Ovelo\config.toml`，啟動時讀一次，之後靠檔案變更事件重新載入。

## 4. 專案結構

```
Ovelo/
├─ Cargo.toml          # workspace 與 release profile
├─ app/                # ovelo.exe 主程式：視窗、繪製、動畫、模組調度
├─ crates/             # 各功能模組（音樂、RustDesk、Claude bridge…），每個模組一個 crate
├─ scripts/            # 量測、打包腳本
└─ docs/               # roadmap、perf-log、設計決策
```

模組之間不准互相依賴，只能依賴核心定義的介面。這樣每個模組可以在獨立的 session、獨立的 worktree 平行開發，不會互相衝突。

## 5. 依賴政策

- 新增任何 crate 前，先確認：(1) 能不能用 Windows API 直接做到；(2) 對 release 執行檔大小的影響。兩者都要寫在 PR／commit 說明裡。
- `windows` crate 只開啟實際用到的 features。
- 禁止：tokio 等 async runtime、任何 GUI 框架（egui、iced、slint、tauri…）、webview、圖片解碼 crate。

## 6. 開發流程

- 文件、註解、commit 說明用繁體中文；程式識別字用英文。
- 第 1 階段（地基）在主 session 完成。之後每個模組開獨立 session，在自己的 git worktree 開發，只動自己的 crate；需要改核心介面時，先回主 session 討論。
- 只在使用者要求時 commit 或 push。
- 不確定的技術做法標「待原型驗證」，驗證後更新本文件。

## 7. 設計語言（UI/UX）

- 三種狀態：**收合**（小膠囊）→ **即時活動**（往兩側拉長顯示一行重點，數秒後自動收回）→ **展開**（完整面板）。
- 間距以 8px 為基準；字型 Segoe UI Variable，圖示 Segoe Fluent Icons。
- 動畫用彈簧曲線；展開時寬度先動、高度再跟上。
- 展開面板一次最多 3–4 個區塊，其餘放進分頁。
- 所有按鈕都要有 tooltip；提供全域快捷鍵開啟。
