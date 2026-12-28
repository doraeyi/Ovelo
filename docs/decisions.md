# 設計決策紀錄

記錄經過實測才確定的技術決策。每一筆寫清楚：做了什麼、為什麼、怎麼驗證的。

---

## 2026-11-20　繪製裝置預設用 WARP（CPU），不用 GPU 硬體裝置

**決定**：D3D11 裝置預設建立 WARP 軟體裝置。可用環境變數 `OVELO_RENDERER=hardware` 改回 GPU。

**理由**：膠囊的內容只在啟動、DPI 改變、資料更新時才畫，而且區域很小；展開收合動畫是 DirectComposition 交給 DWM 用 **DWM 自己的 GPU** 執行，跟我們的繪製裝置無關。用硬體裝置會載入顯示卡驅動，驅動會開大量背景執行緒並定期喚醒。

**實測**（`scripts/measure.ps1`，閒置 60 秒）：

| | GPU 硬體裝置 | WARP |
|---|---|---|
| 閒置記憶體 | 13.81 MB | 5.92 MB |
| 閒置 CPU | 78.1 ms | 0 ms |
| 執行緒數 | 34 | 8 |

動畫流暢度肉眼無差異。

**之後要注意**：如果未來有大面積、高頻率的繪製（例如專輯封面動態模糊、頻譜動畫），要重新評估，可能改成「需要時才建立硬體裝置」。

## 2026-11-20　停用輸入法（ImmDisableIME）

**決定**：啟動時呼叫 `ImmDisableIME(u32::MAX)`。

**理由**：Ovelo 沒有任何文字輸入。不停用時，系統會在建立第一個視窗時初始化輸入法框架。

**實測**（`examples/winprobe.rs`）：第一個視窗的建立時間從約 205 ms 降到約 103 ms。

**之後要注意**：如果未來加入需要打字的功能（例如搜尋框、快速筆記），要改成只在那個視窗啟用輸入法。

**設定視窗**（2026-12-25 補充）：改模式名稱要能打中文，不能整個停用。改成只有主視窗不接輸入法（`ImmAssociateContext(hwnd, NULL)`），輸入框保留自己的，點進去才載入。從啟動到內容畫好，六次的中位數從約 920 ms 降到約 670 ms；代價是第一次點進輸入框多等約 230 ms。用真的按鍵打注音、選字、存檔都正常。

## 2026-11-20　點擊穿透用 SetWindowRgn（已驗證）

**決定**：沿用 CLAUDE.md 的做法：視窗固定為展開後的最大尺寸，用 `SetWindowRgn` 限定可點擊範圍；展開開始時放大、收合動畫結束後縮小，每次動畫只改一次。

**驗證**：用 `WindowFromPoint` 確認收合時，膠囊與上方感應區屬於 Ovelo，膠囊左右和下方的透明區域都會穿透到後面的視窗。

## 2026-11-20　設定檔用自己寫的 TOML 子集解析器，不用 `toml` crate

**決定**：`crates/api/src/config.rs` 自己實作 TOML 常用子集（約 300 行、零依賴）。

**理由**：設定檔只在啟動與修改時讀一次，需要的語法很少。`toml` crate 會帶入 serde 等依賴，增加編譯時間與執行檔大小；
自己寫還能用繁體中文直接告訴使用者哪一行錯、怎麼改，例如顏色沒加引號時提示「顏色要加雙引號」。

**實測**：啟動時讀取並解析設定檔約 1.4 ms。

**限制**：不支援 inline table、多行字串、日期、點分 key，遇到時會回報清楚的錯誤。如果之後真的需要，再評估改用 crate。

## 2026-11-20　每個模組有自己的 DirectComposition surface

**決定**：根 visual 放背景（底色、品牌列、錯誤訊息），每個模組是一個子 visual，各自有 surface。

**理由**：某個模組要重繪時，只重畫那一塊，不影響其他模組；背景只在排版或設定改變時重畫。

## 2026-11-20　模組用「代號」而不是陣列索引來對應計時器與 Waker

**決定**：每個模組建立時配發一個終生不變的代號（token），Win32 計時器 id 與 `Waker` 都用它來找模組。

**理由**：使用者在設定檔調整模組順序時，模組在陣列裡的位置會變。如果用索引，進行中的計時器和背景執行緒的喚醒會送給錯的模組。

## 2026-11-20　「看不見就不計時、不繪製」由核心強制執行

**決定**：面板收起時，`Context::set_timer` 直接回傳 false，核心也會停掉所有模組計時器；`draw` 只在可見時呼叫，收起期間的重繪要求延到展開時一次處理。

**理由**：效能規則不能只靠每個模組自律。由核心強制，任何模組都不可能在面板收起時消耗 CPU。

**實測**：加入模組架構、設定檔監看與時鐘模組後，閒置 60 秒 CPU 仍為 0 ms，記憶體 6.15 → 6.3 MB。

## 2026-11-20　即時活動是核心功能，模組透過 Context 觸發

**決定**：`Context::show_activity(text, color, ms)`。收合時膠囊拉長顯示一行訊息；展開時顯示在面板上方的品牌列；
時間到自動收回。新的活動取代舊的。滑鼠離開時如果活動還沒結束，會回到「活動」狀態而不是小膠囊。

**理由**：之後的通知、Claude Code 任務完成、設定檔錯誤等功能都需要「不打擾但看得到」的提示，統一由核心管理形狀與時間。
核心自己也用它：設定檔存檔後顯示「設定已套用」或「設定檔有誤，滑到這裡查看」。

## 2026-11-20　淡邊框用雙層 clip + 1×1 surface 放大

**決定**：外層 visual 用邊框色鋪滿，內層內容 visual 的 clip 內縮一個邊框寬度。兩層 clip 用同一組彈簧軌道、加減邊框寬度，
邊框跟著動畫一起變形。邊框色只用一張 1×1 的 surface，以縮放鋪滿。

**理由**：深色桌布上黑色膠囊幾乎看不見。若把邊框畫進背景 surface，形狀動畫時邊框不會跟著動；
若用整張圖大小的 surface 鋪底色，會多佔約 0.5–1 MB 記憶體。1×1 surface 幾乎零成本。

## 2026-11-20　裝置遺失：只重建繪圖層，合成層只建一次

**決定**：繪製管線分兩層。合成層（DirectComposition 裝置、target、visual、clip、動畫）每個視窗只建一次；
繪圖層（D3D、D2D、文字樣式、brush、所有 surface）透過 `IDCompositionSurfaceFactory` 接上。
繪製或提交失敗、或收到 `WM_DWMCOMPOSITIONCHANGED` 時只重建繪圖層並重新排版，模組狀態保留。
繪圖層重建後仍失敗，才整條連合成層一起重建。

**理由（實測）**：第一版是整條重建，連續重建 30 次後 handle 從 180 漲到 1050、記憶體從 6 MB 漲到 74 MB。
用 `examples/leakprobe.rs` 逐層測試後確認：D3D、D2D、DComp 裝置、surface 單獨重複建立都不洩漏，
**只有「對同一個視窗重複建立 composition target」每次洩漏約 25 個 handle**，先拆 visual、Commit、
`WaitForCommitCompletion`、清空 D3D context 都無效。改成 surface factory 架構後，重建 60 次 handle 維持 180，
private bytes 在 16.6 MB 左右停住。

**測試方式**：開發版（debug）在膠囊上按滑鼠中鍵會觸發重建；也可以用 PostMessage 送 `WM_MBUTTONUP` 給 `OveloCapsule` 視窗。
正式版沒有這個入口。

**未驗證**：本機無法觸發真正的顯示卡驅動重置（TDR）或 DWM 重啟，這兩種情況只驗證了重建流程本身。

## 2026-11-20　全螢幕偵測用 AppBar 的 ABN_FULLSCREENAPP 通知

**決定**：啟動時用 `SHAppBarMessage(ABM_NEW)` 註冊成 AppBar（不呼叫 `ABM_SETPOS`，所以不佔任何螢幕空間），
系統在有程式進入或離開全螢幕時送 `ABN_FULLSCREENAPP` 通知。收到後再確認「前景視窗是否蓋滿膠囊所在的螢幕」，
是才隱藏。啟動時用 `SHQueryUserNotificationState` 判斷是否已在全螢幕中。檔案總管重啟（`TaskbarCreated`）時重新註冊。

**理由**：完全事件驅動，沒有任何輪詢。其他做法：`SetWinEventHook` 只能抓到前景視窗切換，抓不到同一個視窗切換全螢幕（例如 YouTube 按 F）；
監聽 `EVENT_OBJECT_LOCATIONCHANGE` 則事件量極大。

**全螢幕期間的行為**：視窗隱藏、立即收起（不播動畫）、停掉所有計時器、模組收到 `Hidden`。
即時活動不顯示，改為累計；離開全螢幕時，一則就直接顯示，多則顯示「全螢幕期間有 N 則通知・最新：…」。
設定檔 `[general] hide_in_fullscreen = false` 可關閉，關閉時連 AppBar 都不註冊。

**實測**（用無邊框、蓋滿螢幕的測試視窗模擬全螢幕程式）：
- 主螢幕全螢幕 → 隱藏；關閉視窗 → 顯示，並補上期間的通知 ✅
- 全螢幕視窗縮小到工作列 → 顯示 ✅
- 期間兩則通知 → 整合成一則摘要 ✅
- 隱藏期間 Ovelo CPU 時間 0.0 ms（期間處理了兩次設定檔變更）✅
- `hide_in_fullscreen = false` → 不隱藏 ✅
- 副螢幕全螢幕 → 主螢幕膠囊不隱藏 ✅（只能確認沒有誤藏，無法確認系統當時有送通知）

**2026-12-25 補充**：同一個視窗從全螢幕縮回一般大小時，系統的「離開」通知比視窗縮小早到（實測當時視窗範圍仍蓋滿螢幕），
而且不會再送第二次，膠囊就一直藏著。改成這時隔 100、300、900、2700 毫秒各再看一次，看完就停；
只在收到「離開」通知後才會跑，全螢幕期間仍然沒有週期性喚醒。

**未實測**：真正的遊戲（獨佔全螢幕）、瀏覽器影片按 F 全螢幕、PowerPoint 簡報模式。

## 2026-11-23　本機 API 用 named pipe + 另一個主控台程式 ovelo-cli

**決定**：Ovelo 開一條背景執行緒服務 named pipe `\\.\pipe\ovelo-<工作階段編號>`；請求用 TOML（沿用設定檔解析器）。
指令列工具是另一個主控台程式 `ovelo-cli.exe`，和主程式共用 `app/src/ipc.rs`。建立管道時帶 `FILE_FLAG_FIRST_PIPE_INSTANCE`，順便做到單一執行個體。

**理由**：
- named pipe 不開 TCP 埠，不會被防火牆詢問、也不會被其他電腦連到；伺服器執行緒阻塞在 `ConnectNamedPipe`，沒有連線時零 CPU。
- 沿用 TOML 解析器：零新依賴，錯誤訊息一致。
- `ovelo.exe` 是視窗程式，PowerShell 不會等它結束、看不到輸出；獨立的主控台程式才能回報結果與結束代碼，讓腳本與 Claude Code hooks 判斷成功與否。

**實測**：`ovelo-cli notify` 從執行到收到回應約 35 ms；8 個客戶端同時送出全部成功；第二個 Ovelo 啟動後自動結束；
Ovelo 沒有執行時 `ovelo-cli` 回傳結束代碼 2。加入後閒置 CPU 仍為 0 ms、記憶體 6.73 MB；`ovelo-cli.exe` 130 KB。

## 2026-11-23　Claude Code 整合走 ovelo-cli + 本機 API，不讀 Claude 的檔案

**決定**：
- 完成／需要回應提醒：Claude Code 的 `Stop`、`Notification` hook 以 exec 形式執行 `ovelo-cli hook`，由它決定要不要通知。
- 用量：Claude Code 的 status line 執行 `ovelo-cli statusline`，把官方 `rate_limits` 透過本機 API 的新指令 `send`
  交給 `claude` 模組（新增的 `Module::receive`），同時印出狀態列文字。
- JSON 用 ovelo-cli 內建的小型解析器（約 150 行），不引入 serde。

**理由**：status line 的 `rate_limits` 是官方提供、Pro/Max/Ultra 都有的資料；不需要讀 Claude 的對話紀錄或登入憑證。
`send` 是通用機制，之後的外掛也能用同一條路把資料送進模組。exec 形式不經過 shell，啟動最快。

**實測**：hook 的完成與權限提醒、status line 的用量卡片與 80% 警告都以模擬資料驗證；
從 Windows PowerShell 管線送入時曾因編碼讀不到資料，已讓 ovelo-cli 接受 BOM 與 UTF-16。
加入後閒置 CPU 0 ms、記憶體 8.06 MB；ovelo-cli.exe 208 KB。

**未驗證**：真實 Claude Code 工作階段送來的資料（需要寫入使用者的 Claude Code 設定）。

## 2026-11-23　啟動時 CoIncrementMTAUsage，讓 COM 的 MTA 在整個程式期間存在

**問題**：從設定檔拿掉音樂模組、約 1 分鐘後再加回來，Ovelo 存取違規當掉（`0xc0000005`，偏移 `0x2bb77`，可穩定重現）。

**原因（以反組譯確認）**：當掉的指令是透過一個**全域變數**裡的 COM 指標呼叫函式表第 7 個方法，對應音樂模組取得媒體管理器的
`RequestAsync`。`windows` crate 會把 WinRT 的工廠物件快取在全域變數；音樂模組的背景執行緒結束時呼叫 `CoUninitialize`，
而整個程式只有它用 COM，MTA 就被完全拆除，快取的工廠物件失效。系統過一段時間才卸載相關元件，
所以 4 秒內加回不會當，等約 1 分鐘才會。

**決定**：核心在 `main` 一開始呼叫 `CoIncrementMTAUsage()`（微軟建議的做法），MTA 在整個程式執行期間都不會被拆除。
修在核心而不是音樂模組，因為任何用到 WinRT 的模組都可能踩到同一個問題。

**驗證**：修正前「拿掉 → 等 70 秒 → 加回」必定當掉；修正後同樣步驟正常，加回的音樂模組運作正常。

**怎麼查的**（之後遇到類似當機可以照做）：Windows 事件檢視器的「Application Error」會給出例外代碼與偏移量；
用 `dumpbin /disasm /range:<基底+偏移>` 反組譯 release 版當掉位置附近的指令，從指令形狀推斷是哪個呼叫。

## 2026-11-23　Claude 用量：桌面 App 用「探測」取得

**背景**：Claude 桌面 App 不執行 status line；登入由桌面 App 保管，終端機版 Claude Code 的憑證檔沒有 token；
本機也沒有任何快取或對話紀錄存有用量。Claude Session Browser 也因為終端機版登入過期，從 10/19 起就沒拿到用量。

**決定**：`claude` 模組在設定 `probe = true` 時，執行 `claude -p --model haiku … -- "Reply with just: ok"`，
從 stream-json 輸出的 `rate_limit_event.rate_limit_info.unifiedWindows` 讀取 5 小時與每週用量
（`utilization` 為 0–1、`resetsAt` 為 Unix 秒）。參數停用所有 hooks（不會觸發「Claude 完成」）、不保存對話、不載入工具與 MCP。

**成本與頻率**：實測每次約 7,600 個 Haiku token、約 0.0014 美元（大部分被快取）。
只在「展開面板」或「Claude 剛回應完（Stop hook 通知模組）」時考慮，且同時滿足：資料超過 10 分鐘、
5 小時週期正在進行（避免為了查用量開啟新週期）、沒有探測在進行。預設關閉，要使用者在設定檔開啟。

**前提**：使用者要在終端機執行過 `claude /login`；之後 Claude Code 會自行更新登入。
登入過期時卡片顯示「終端機執行 claude /login」，10 分鐘內不重試。

**附帶**：新增每週用量 90% 提醒；JSON 解析器移到 `ovelo-api` 讓模組共用。

## 2026-11-23　日常使用版裝在 D:\Apps\Ovelo，與開發資料夾分開

**決定**：`scripts/install-local.ps1` 把 release 版複製到 `D:\Apps\Ovelo\`（可用 `-InstallDir` 改），可選擇開機自動執行。
`scripts/measure.ps1` 量測前會暫停任何執行中的 Ovelo，量完從原位置開回來。

**理由**：使用者要邊開發邊使用。直接執行 `target\release\ovelo.exe` 會鎖住檔案，導致重新編譯失敗。

**為什麼不是 `%LOCALAPPDATA%\Programs`**：一開始裝在那裡，前兩次安裝都能執行，第三次更新後被拒絕執行（存取被拒）。
同一個檔案（Hash 相同）在 `D:\Ovelo\target\release` 可以執行。這台開發機裝有 Trend Micro 安全代理程式，
推測是它對 AppData 底下被替換過的未簽章執行檔有限制，但無法讀取它的紀錄確認。經使用者同意改裝到 D 槽。
之後若要給其他人使用，應考慮程式碼簽章與正式安裝程式。

**量測注意**：單一執行個體由管道判斷，行程被結束後系統要一點時間才回收管道，量測腳本會等管道消失再啟動測試版。
有程式在全螢幕時膠囊會依設計隱藏，量測腳本會說明原因而不是只回報「沒有偵測到視窗」。

**後續（同日）**：D 槽一樣：第一次安裝的檔案可以執行，用腳本複製覆蓋後就被拒絕（`ovelo.exe` 與 `ovelo-cli.exe` 都是）；
而編譯器直接產生在 `target\release` 的同一個檔案一直都能執行。推測防護軟體擋的是「被腳本複製、覆蓋的未簽章執行檔」，與位置無關。
不再嘗試換位置或換複製方式（那等於繞過公司的防護軟體），改為：
- 開機捷徑與 Claude Code 的 hooks／status line 暫時指向 `D:\Ovelo\target\release\`；
- 請 IT 把 Ovelo 加入允許清單後，再執行 `scripts/install-local.ps1` 改回 `D:\Apps\Ovelo`（Claude Code 設定的路徑也要一起改回）。
- 代價：編譯 release 版的那一瞬間檔案會被替換，剛好在那時觸發的 hook 會失敗（不影響 Claude Code，只是少一則提醒）。

**附帶驗證**：量測時剛好 Chrome 在全螢幕（前景視窗 `Chrome_WidgetWin_1` 蓋滿主螢幕、通知狀態 QUNS_BUSY），
Ovelo 正確以隱藏狀態啟動。這補上了「瀏覽器全螢幕」這個原本未實測的情況（啟動時的判斷路徑）。

## 2026-11-20　已知環境因素：本機每次建立視窗約 100 ms

**現象**：在開發機上，`CreateWindowExW` 不論視窗樣式，每次都固定花約 100 ms，連同一行程的第二個視窗也一樣。行程內沒有被注入的外部 DLL，推測是其他程式掛了 out-of-context 的全域 hook。

**影響**：這台電腦上的所有程式都受影響，不是 Ovelo 能控制的。扣掉這段，Ovelo 自己的啟動成本約 95 ms（行程載入約 45 ms + 繪製管線約 50 ms）。

**工具**：`cargo run --release --example winprobe -- <variant>` 可以在任何電腦上重現量測；`OVELO_TRACE=1` 會把啟動各階段耗時寫到 `%TEMP%\ovelo-trace.txt`。

## 2026-11-20　音樂模組：SMTC 在背景執行緒、收起時退訂進度事件

**決定**：`crates/media` 用 `GlobalSystemMediaTransportControlsSessionManager` 取得目前的媒體工作階段。
- 一條背景執行緒（MTA）負責所有 WinRT 呼叫：非同步操作直接 `join()` 等結果，主執行緒永遠不等。
  WinRT 事件在系統執行緒池觸發，處理函式只把指令丟進 channel，由背景執行緒依序處理。
- 結果寫進共用的 `Inbox`（`Mutex`，每個欄位只留最新一筆，不會堆積），需要時才 `Waker::wake()`。
- **面板收起時取消訂閱 `TimelinePropertiesChanged`**，不只是過濾：退訂後系統根本不送事件過來，連背景執行緒都不會醒。
  播放狀態改變只記進 Inbox、不喚醒；只有換歌會喚醒主執行緒（為了即時活動）。展開時重新訂閱並重取一次狀態。
- 曲目資訊變更後等 300 ms 再讀（`recv_timeout`，一次性，不是輪詢）：瀏覽器、Spotify 換歌時會連續觸發好幾次，
  合併成一次，避免即時活動出現半套資訊。
- 進度：背景執行緒取樣時用 `LastUpdatedTime` 補上「系統回報之後經過的時間」，主執行緒再用 `Instant` 往後推算；
  只在展開且正在播放時設計時器，對齊到下一個整秒。
- 封面：背景執行緒用 WIC 解碼、裁成置中正方形（YouTube 縮圖是 16:9）、縮到 136 px（顯示 68 DIP 的兩倍），
  只把像素交給主執行緒。

**新增 API**：`ovelo_api::Image` 與 `Canvas::image(&mut Image, Rect, radius)`。
像素留在 CPU 記憶體；第一次畫時才上傳成 D2D bitmap + bitmap brush 並快取在 `Image` 裡。
`Resources` 每次建立都有新的 generation 編號，繪圖裝置重建後 generation 不同，`Canvas::image` 會用保留的像素重新上傳，
模組不需要知道裝置遺失。圓角用 bitmap brush 填圓角矩形，每次只改 brush 的變換矩陣，不建立物件。

**驗證**：
- 用瀏覽器播放（Media Session 提供曲名、歌手、封面；含 16:9 封面與超長曲名）：展開畫面、上一首／播放暫停／下一首、
  進度每秒更新、暫停時進度停住、收起時換歌出現「♪ 曲名 – 歌手」即時活動，都以截圖確認。
- `scripts/measure.ps1 -IdleSeconds 60`，播放中、面板收起：閒置 CPU 0 ms，記憶體 6.5 → 10.0 MB
  （+3.5 MB，來自 WinRT 媒體堆疊、WIC 與封面；模組從未展開過時與之前相同）。
  曲目換歌那一刻會有一次 15.6 ms 的 CPU（即時活動動畫 + 封面解碼），這是事件本身的工作，不是週期喚醒。
- 開發版按中鍵觸發繪圖層重建：確認 `Image` 以新的 generation 重新上傳、封面照常顯示。

**系統音量（2026-11-23 追加）**：用 Core Audio 的 `IAudioEndpointVolume` 調整預設輸出裝置的總音量，
設定 `show_volume`（預設開）。
- 完全事件驅動：`IAudioEndpointVolumeCallback` 通知音量／靜音改變（含鍵盤音量鍵、其他程式改的），
  `IMMNotificationClient::OnDefaultDeviceChanged` 通知預設裝置換了（插拔耳機）就重新綁定。
  兩個回呼都只丟指令給背景執行緒，收起時只記下、不喚醒主執行緒。
- 設定與讀取也在背景執行緒做；點擊時主執行緒先在畫面上反應，系統通知稍後帶回同樣的值。
- 拉音量時順便解除靜音，和 Windows 音量面板一致。
- 沒選「只調播放中 App 的音量」：要把 SMTC 的 App 對應到音訊工作階段，瀏覽器和商店 App 常對不起來。
- 支援點擊與滾輪（一格 2%），不支援拖曳：核心不送拖曳事件給模組。
- `show_volume = false` 時完全不載入音訊元件。
- 驗證：截圖確認點音量條設成 25%、點喇叭靜音／解除、按鍵盤音量鍵後畫面同步更新（70% → 72%）。
  記憶體約 +1.1 MB（MMDevAPI）；面板收起時每 10 秒取樣觀察 2 分鐘，CPU 皆為 0。

**已知限制（需要核心配合）**：核心在面板第一次展開前不會送任何事件給模組，模組拿不到 `Waker`，
所以背景執行緒在第一次展開時才啟動；在那之前換歌不會有即時活動。建議核心在建立模組後送一次事件
（例如啟動時對所有模組送 `Hidden`，或新增 `Event::Started`）。

## 2026-11-24　輸入法中／英指示：跨程式讀取（已驗證）

**原型**：`app/examples/imeprobe.rs`（`watch <秒>`、`toggle <視窗標題>`）。

**讀取方式（已驗證）**：前景視窗 → `GetGUIThreadInfo` 取**焦點視窗** → `ImmGetDefaultIMEWnd` → `SendMessageTimeoutW(WM_IME_CONTROL, IMC_GETOPENSTATUS / IMC_GETCONVERSIONMODE)`，`IME_CMODE_NATIVE` 位元為 1 就是「中」。
- 記事本、Chrome、Claude 桌面 App（Electron）讀得到微軟注音的中／英模式。VS Code、Windows Terminal、Office、UWP 尚未測到。
- 一定要讀焦點視窗：記事本頂層視窗回報「輸入法關閉」，裡面的 RichEdit 才回報「中」。
- 剛切到前景時焦點常常還沒過去、或對方忙碌，`SendMessageTimeout` 會逾時（實測 Claude App 切回來後約 1 秒內讀不到）。要以之後的 `EVENT_OBJECT_FOCUS` 為準，逾時一律用 200 ms 以下的 `SMTO_ABORTIFHUNG`，不能用 `SendMessage`。
- 讀取端呼叫 `ImmDisableIME` 不影響讀別的程式（原型有 `noime` 參數可比較，待補測）。
- TSF（`ITfCompartmentMgr`）只能讀自己執行緒的狀態，跨程式要注入 DLL，不採用。

**得知變化**：
- 切換程式：`SetWinEventHook(EVENT_SYSTEM_FOREGROUND)` + `EVENT_OBJECT_FOCUS`，`WINEVENT_OUTOFCONTEXT`，已驗證收得到。
- 在同一程式內按 Shift 切中英：**實測沒有事件**。記事本在前景、使用者按 Shift 數次（依使用者回報；紀錄中這段期間沒有任何事件，也看不到按鍵本身），180 秒內 `EVENT_OBJECT_IME_SHOW/HIDE/CHANGE` 一次都沒觸發（微軟注音走 TSF，不發這些 IMM 事件）。只測過一次、一個程式，其他程式沒測。程式模擬的 Shift（`SendInput`，含掃描碼）切不動微軟注音；在 Claude App 的終端機面板裡執行 hook 收不到任何事件，要用獨立行程跑。
- 若沒有事件，替代方案：(a) 只在切換程式／焦點時更新，成本 0，但同程式內按 Shift 不會更新；(b) `WH_KEYBOARD_LL` 只在 Shift / Ctrl+Space 放開時讀一次，但每次按鍵都會喚醒 Ovelo，且 hook 慢了系統會移除它。

**成本（已驗證）**：三個 out-of-context hook，閒置 300 秒 CPU 時間 0 ms；只在事件發生時喚醒。

## 2026-11-24　膠囊標記（Context::set_badge）與輸入法模組

**決定**：`ovelo-api` 加 `Context::set_badge(&str)`，核心在收合膠囊右側畫一個小標記；第一個使用者是 `crates/ime`（輸入法中／英）。

- **零配置**：值存在固定大小的 `Badge`（12 位元組），相同就直接返回；不同才重畫。
- **只重畫一小塊**：標記是獨立的 DirectComposition visual 與 36×34 DIP 的 surface，不重畫背景、不改視窗大小與 `SetWindowRgn`。收合膠囊 188 DIP 寬放得下（品牌名置中，標記在右側 10 DIP 內）。
- **全螢幕**：期間只記住，恢復顯示時畫一次。
- **展開時保留**：展開後標記留在品牌列（膠囊原位置的右側），打字時仍看得到；即時活動顯示時被活動蓋住（活動 visual 在上層）。
- **ime 模組**：背景執行緒用 `SetWinEventHook`（前景、焦點）收事件，事件停 60 ms（最多 300 ms）後讀一次，結果改變才喚醒主執行緒；讀取用 `SendMessageTimeoutW`（200 ms），不阻塞主執行緒。同一程式內按 Shift 切換不會即時更新（見上一則）。已驗證 Ovelo 呼叫 `ImmDisableIME` 後仍讀得到別的程式。
- 已知小限制：設定檔把 `badge` 改成 false 時，要等下一次切換程式才會收掉標記。

## 2026-11-24　程式切換模組：用 Shell hook，不用 SetWinEventHook

**做了什麼**：`crates/apps` 列出工作列會顯示的視窗（看得見、沒被 cloak、沒有 owner 且不是工具視窗，或標了
`WS_EX_APPWINDOW`），點一下切過去（最小化的先還原；點已經在最前面的就最小化，和工作列一樣）。
視窗變動用背景執行緒上一個不顯示的視窗 `RegisterShellHookWindow` 接收。

**為什麼選 Shell hook**：
- `SetWinEventHook` 要監看開關視窗得訂 `EVENT_OBJECT_SHOW/HIDE/DESTROY`，這些是**全系統所有 UI 物件**的事件
  （每個按鈕、選單、游標、提示框），即使設了 `WINEVENT_SKIPOWNPROCESS`，別的程式畫 UI 時我們的執行緒也一直被喚醒、
  再自己過濾，違反「閒置 0 喚醒」。
- Shell hook 是 Explorer 自己給工作列用的通知，只在「工作列層級」的事件才送：程式視窗開啟、關閉、切到前景、標題改變
  （`HSHELL_WINDOWCREATED/DESTROYED/WINDOWACTIVATED/REDRAW/WINDOWREPLACED`）。事件數量和使用者的實際操作同級。
- 代價：要一個頂層視窗（message-only 視窗收不到）與一條執行緒。視窗在背景執行緒建立，不影響啟動時間。
- 已知限制：Explorer 沒在跑時收不到通知（那時也沒有工作列）。

**怎麼守住效能**：
- 收起時通知只把 `dirty` 設起來，不喚醒主執行緒、不列舉、不重繪；展開時看到 dirty 才 `EnumWindows` 一次。
- 圖示只在展開時讀、只讀目前那一頁，依視窗快取，視窗關掉時一起丟。`WM_GETICON` 要等對方程式回應，
  放在背景執行緒用 `SendMessageTimeout(SMTO_ABORTIFHUNG, 100 ms)`；順序：`WM_GETICON` → 類別圖示 → 執行檔圖示
  （`SHGetFileInfo`）→ 通用圖示。HICON 用 WIC 的 `CreateBitmapFromHICON` 轉成 premultiplied BGRA。
- 標題用 `GetWindowText`：對其他行程的視窗直接讀系統保存的標題，不送訊息，不會被沒回應的程式卡住。

**已知限制**：
- 商店 App（UWP，外框類別 `ApplicationFrameWindow`）拿不到自己的圖示，顯示通用圖示。要拿正確圖示得透過
  AppUserModelID 查套件資訊，之後再做。
- 一般程式的圖示多半只有 32 px，高 DPI 下稍微模糊。
- 核心沒有 tooltip 機制，按鈕沒有 tooltip；以圖示下方的標題代替（`show_titles`）。已回報主 session。
- 每頁 8 個（4 × 2），超過時右側出現上下翻頁。

## 2026-11-25　藍牙裝置模組：DeviceWatcher 推送狀態與電量，BLE 廣播只短暫掃描

原型：`app/examples/btprobe.rs`（`list`／`watch <秒>`／`adv <秒>`／`connect <ContainerId> on|off`）。本機：AirPods Pro 2（USB-C，PID 0x2024）與一支 GTS15 PRO 已配對。

**連線狀態**：`DeviceInformation` 的 AssociationEndpoint watcher，AQS 限定傳統藍牙與 BLE 的協定 ID，並要求 `System.Devices.Aep.IsConnected`。
- 一定要加 `System.Devices.Aep.IsPaired:=True`。沒加時系統會去掃描附近裝置；有加時 `FindAllAsync` 仍要 30 秒（等 inquiry 結束），
  但 watcher 的 Added 在 50–230 ms 內就到，所以只用 watcher，不等 `EnumerationCompleted`。
- 連線、斷線時系統推 Updated（只帶有變的屬性）。

**電量**：一般裝置讀 PnP 屬性 `DEVPKEY_Bluetooth_Battery`（`{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2`），用 Device 種類的 watcher 監看，電量改變時系統推 Updated。
- 電量在服務節點上（例如 HFP 的 `BTHENUM\{0000111E-…}`），不在裝置本身的節點；用 ContainerId 和 AEP 對起來。
- DevQuery 不支援「屬性存在」條件（`"{…} 2":<>[]` 回傳 "Full text search is not supported"），改用裝置 ID 前綴 `BTHENUM\`、`BTHLE` 篩選。
- 斷線後屬性仍保留上次的值（實測 GTS15 PRO 斷線後仍是 80），所以只在連線中才顯示電量。
- Apple 型號從節點 ID 的 `_VID&0001004C_PID&xxxx` 取得，與 proximity pairing 訊息的型號欄位相同，用來過濾。
- 量測：兩個 watcher 同時開著，閒置 5–8 秒 CPU 0 ms（Windows CPU 時間最小單位 15.6 ms）。

**AirPods 左右耳與充電盒**：`BluetoothLEAdvertisementWatcher`，被動掃描，用 `BluetoothLEAdvertisementBytePattern` 只收 AD type 0xFF 開頭 `4C 00 07`。
- 量測（辦公室，附近無 AirPods）：不過濾 10 秒收到 299 則廣播、CPU 250 ms（約 2.5%）；過濾後 15 秒 0 則、CPU 31 ms（幾乎都是開關掃描本身）。
  過濾在藍牙堆疊裡做，別人的一般 BLE 廣播不會叫醒我們。
- **只在需要時掃描**：Apple 耳機剛連上（最多 10 秒，收到電量就停）、面板展開中（最多 30 秒，收起就停）。到期由背景執行緒的
  `recv_timeout` 處理，掃描結束後 watcher 直接丟掉。閒置時沒有任何掃描與計時器。
- **過濾別人的 AirPods**：(1) 只在自己的 Apple 耳機已連線時採用；(2) 型號要等於自己那副的 PID；(3) 訊號要強於 `rssi_min`（預設 −70 dBm）；
  (4) 同一次掃描中比最強訊號弱 10 dBm 以上的丟掉（自己的通常就在旁邊）。
- 解析格式採社群逆向結果（AirPodsDesktop、OpenPods）：狀態位元組 bit5 決定左右 nibble 是否對調，電量 0–10 對應 0–100%，15 為未知。
- 實機驗證（AirPods Pro 2 USB-C，兩耳在盒內）：15 秒收到 71 則、CPU 125 ms（約 0.8%），只在短暫掃描期間付出。
  **型號欄位是小端序**（實機送 `24 20`＝0x2024，與硬體 ID 的 PID 相同），社群文件寫的大端序是錯的；
  兩耳各用一個隨機位址輪流廣播（狀態位元組 0x75／0x15），內容一致。另有子類型 0x06 的 0x07 訊息（附近別的 Apple 裝置），
  要檢查 `[2] == 0x01` 排除。AirPods 的 PnP 節點**沒有**電量屬性，左右耳電量只能靠廣播。

**連線／中斷**：Windows 沒有公開 API。做法同設定 App 與 ToothTray：音訊端點（含未連線的 UNPLUGGED）→ 用 ContainerId 對到裝置 →
`IDeviceTopology` 接頭另一端的 KS filter → `IKsControl::KsProperty(KSPROPSETID_BtAudio, ONESHOT_RECONNECT／DISCONNECT)`。
- 實機（AirPods Pro）：連線指令 36 ms 回傳，約 1 秒後 watcher 推 IsConnected=true；中斷指令 218 ms 回傳，約 3.4 秒後推 false。
- 裝置不在範圍內時驅動照樣回成功但不會連上，所以畫面以 watcher 推來的實際狀態為準（按下後顯示「連線中…」直到狀態改變）。
- 只有音訊裝置（耳機、喇叭）有這條路；滑鼠、鍵盤不顯示按鈕。
- 會阻塞，放在背景執行緒。

**為什麼不用 CM_Register_Notification**：它只通知節點出現／移除，不通知屬性（電量、連線）改變；DeviceWatcher 底層的 DevQuery 會推屬性變更。
**依賴**：`windows-collections`（`Vec<HSTRING>` 轉 `IIterable`；windows crate 本來就依賴，不增加執行檔大小）。

**閒置量測**：用 `OVELO_TRACE` 以外的臨時紀錄確認，閒置期間模組的 watcher 回呼與背景執行緒都是 0 次。
當天環境（AirPods 連著）主執行緒本身有雜訊：只開 clock 時 60 秒 15.6–46.9 ms；開 bluetooth 但兩個 watcher 都關掉時 93.8 ms；
全開時 15.6–140 ms。CPU 全在主執行緒（視窗訊息），不在藍牙執行緒，與 watcher 開關無關，原因未查明（另案追蹤）。

## 2026-11-25　已知環境因素：Word 開著時一直廣播 WM_MSO_BROADCASTCHANGE

量測藍牙模組時，閒置 CPU 一直有 15–140 ms／60 秒，而且全在主執行緒、和模組開關無關。暫時在訊息迴圈加紀錄後發現：
閒置 60 秒主執行緒收到 2,111 次註冊訊息 `0xC297`，名稱是 `WM_MSO_BROADCASTCHANGE`（用 `GetClipboardFormatNameW` 查到），
是 Office 廣播給所有頂層視窗的訊息，wParam 在 0x50／0x52 間交替，lParam 是遞增的計數器。

**怎麼確認來源**：用一個只計數這個訊息的頂層視窗（先用自己註冊的訊息廣播驗證收得到），每 30 秒量一次，請使用者逐一關掉 Office：
全開 1,124 次 → 關 PowerPoint 1,086 → 關 Excel 1,078 → **關 Word 0**。Outlook 開著也是 0。

**影響與處理**：膠囊必須是頂層視窗，收得到廣播；同權限等級的程式送的廣播也無法用訊息過濾擋掉。這不是 Ovelo 的問題，
處理成本也只有一次 `DefWindowProc`。量測閒置 CPU 前要先關掉 Word，或在 perf-log 註明 Word 開著。
（為什麼這個 Word 一直廣播未查明；可能和某個增益集或文件狀態有關。）

## 2026-11-25　大型即時活動（卡片）與圓環

需求：AirPods 連上時，像 AirPodsDesktop 一樣跳出一張卡片顯示左耳、右耳、充電盒電量。主 session 授權在本 session 修改 `ovelo-api` 與核心。

**介面**：`Context::show_rich_activity(duration_ms)` + `Module::draw_activity(&mut Canvas)`（預設不畫），大小固定 `RICH_ACTIVITY`（340 × 176 DIP）。
大小固定而不是由模組指定：視窗大小只在排版時決定，固定大小才能保證「放得下、不在動畫中改視窗」。

**怎麼守住效能與既有規則**：
- **視窗不變**：`Layout` 多一個 `rich` 形狀；視窗高度取 `max(面板, 卡片)`，模組都很矮時視窗才會稍微變高（只在排版時）。
  單元測試涵蓋沒有模組、矮模組、高模組 × 96／144／192 DPI。
- **動畫**：沿用 clip 的四條軌道與 DComp 動畫。`animate_to` 改成用「形狀是否變大／變高」決定彈簧與延遲，
  而不是看狀態名稱（同樣是 Activity，卡片比一行字大）；變高時寬度先動、高度延遲 `OPEN_HEIGHT_LAG`，收回時高度先縮、寬度延遲。
- **點擊範圍**：和其他狀態一樣，只在動畫開始（變大）與結束（縮小，`TIMER_REGION`）各設一次 `SetWindowRgn`。
- **繪製**：顯示時建立一個 visual + surface，呼叫一次模組的 `draw_activity`；收回動畫播完（或被取代、展開、全螢幕）就移除 visual、釋放 surface。
  唯一的計時器是既有的一次性 `TIMER_ACTIVITY`。重新排版或裝置重建時依新版面重畫；模組被移除時直接結束卡片。
- **優先順序**：面板展開中不顯示；展開面板時取代卡片；任何新的即時活動取代卡片（從卡片縮回一行字的膠囊）；
  同一輪事件裡同時要求文字與卡片時，卡片優先。**全螢幕期間直接丟棄**，不像文字活動那樣延後摘要：卡片是當下的狀態，事後補看沒意義，
  需要「一定要讓使用者知道」的事應該用 `show_activity`。**滑鼠移上去不延長**：停留超過 hover 延遲就會展開面板，卡片本來就被取代。

**圓環 `Canvas::ring`**：部分圓弧若用 `ID2D1PathGeometry`，每個比例都要建立新的 geometry（不能在繪製中配置）。
改成固定段數：一整圈 64 段，比例多少就畫幾段 `DrawLine`，用 `Resources` 裡建立一次的圓頭 stroke style 接起來；底環用 `DrawEllipse`。
繪製時不建立任何物件，40 DIP 的圓環上看不出折角。

**圖示**：不使用 Apple 的耳機圖片或商標外觀；卡片只有標題、三個電量環（環內百分比）與「左耳／右耳／充電盒」文字，充電中加「⚡」。

**實機驗證**：AirPods Pro 斷線再重連，約 3 秒後卡片跳出（左耳 70、右耳 100 ⚡、充電盒 60），5 秒後收回。第一次實測發現面板模組與輸入法標記蓋在卡片上：DComp 的 `AddVisual(visual, insertAbove, None)` 在沒有參考 visual 時，`true` 是放到**最底層**，要傳 `false` 才在最上層。

## 2026-11-25　AirPods 開盒自動連線（常駐開盒偵測）

需求：打開充電盒就自動連到電腦並跳出電量卡片；耳機連著 iPhone 時也能切過來。這改變了「BLE 只短時間掃描」的原則，所以先實測。

**實測**（`btprobe adv`，被動掃描 + `4C 00 07` 位元組過濾）：

| 設定 | 結果 |
|---|---|
| 只有位元組過濾 | 60 秒 79 則、CPU 156 ms（附近還有別人的 AirPods） |
| 加 `SignalStrengthFilter`（-70 dBm 以上、同位址 10 秒一次） | 3 分鐘 23 則、47 ms |
| 同上、30 秒一次，耳機收在盒內 | 3 分鐘 1 則、0 ms |
| 30 秒一次，使用者開關盒兩次 | 2 分鐘 9 則、31 ms；開盒當下 1 秒內就收到 |

- **AirPods 每次開盒都換新的 BLE 位址**，堆疊把它當新裝置，開盒那一刻一定通知，之後同位址被節流。所以節流不影響開盒反應速度。
- 從 Windows 送 `KSPROPERTY_ONESHOT_RECONNECT`：耳機連著 iPhone 播音樂時，8 秒內切到電腦，iPhone 那邊斷開（實測成功）。

**做法**：
- 開盒 watcher 只在「有已配對、但**沒連上**的 Apple 耳機」時開著；連上就停。平常戴著用（已連線）時不會有任何廣播喚醒。
- 堆疊過濾：訊號 ≥ `rssi_min`、同位址 60 秒最多一次。程式再檢查型號相同、蓋子開著（蓋子位元組第 3 位元為 0），且開蓋計數和上次不同，才算一次開盒。
- 開盒 → 送連線指令 → 連上後沿用原本流程（短掃描拿電量 → 卡片）。
- 「切換裝置」就是面板上的「連線」按鈕：一樣會從 iPhone 搶過來。反方向（切回 iPhone）只能在 iPhone 上操作。
- 設定 `auto_connect = false` 可關掉自動連線（開盒 watcher 也不會開）。

**風險**：蓋子位元組的解讀參考開源專案，實測只看過開盒時的 0x11、0x51、0x31 與一次 0x58。若之後發現誤判，在 `logic::lid_open` 修正。

**開盒判斷修正（實測後）**：蓋子位元組的低位元計數實測不一定每次開盒都變（連續開盒都收到 0x51），而且耳機戴在耳上時蓋子位元組也是「開」（0x11）。
改成：蓋子開著 **且** 廣播帶有充電盒電量（戴在耳上時沒有）**且** 廣播位址與上次觸發不同（實測每次開盒、左右耳各用新位址）。

**卡片改成 iPhone 式版面**（使用者要求）：上方名稱與狀態，左邊一對耳機、右邊充電盒，下面橫向電池條與百分比。
耳機與充電盒是用 `Canvas::fill` 的圓角矩形組出來的簡單圖形，不使用 Apple 的產品照片。卡片高度改為 176 DIP（`RICH_ACTIVITY`），
模組很矮時視窗高度由卡片決定（只在排版時，動畫中不變）。

## 2026-11-25　AirPods 低延遲模式（`low_latency`，預設關）

問題：藍牙耳機閒置一陣子後音訊通道會休眠，按播放要等幾秒才有聲音。

做法：連著 Apple 耳機時，對它的播放端點開一條 WASAPI shared 串流，**只在開始時寫一次 1 秒靜音、之後不再補**；
underrun 後由音訊引擎自己補靜音，串流維持 running，藍牙音訊通道就不會休眠。斷線或關掉設定時停止。

實測（`btprobe keepalive`，電腦沒有其他聲音時）：
- Ovelo 自己：開串流 15 ms，之後 30 秒 **0 ms**（我們的執行緒完全不被叫醒）。
- audiodg（系統混音）：無聲 30 秒 281 ms → 開串流 703 ms，等於每分鐘約多 0.8 秒 CPU，跟一直播放音樂差不多；耳機也會因為一直收音訊而較耗電。
- 使用者體感：按播放明顯較快出聲。

因為代價落在系統與耳機電池，而不是 Ovelo 本身，**預設關閉**，由使用者自己決定要不要開。
端點剛連上可能還沒準備好（開串流失敗）時，等下一次狀態事件再試，不輪詢。

## 2026-11-25　AirPods 入耳偵測（`ear_detection`，預設關）

拿下耳機自動暫停、戴回去只恢復「我們暫停的那次」（使用者自己按的暫停不會被恢復）。暫停／播放透過 `GlobalSystemMediaTransportControlsSessionManager`。

需要在耳機戴著時持續聽廣播，而戴著時位址不換，所以不能沿用開盒偵測的 60 秒節流。實測（`btprobe adv`，不印輸出）：
不節流 60 秒 152 則、234 ms（含別人的耳機）；加 -70 dBm 與每位址 2 秒一則：50 則、46 ms。每則廣播約 1–1.8 ms，主要是 WinRT 傳遞成本。
選 2 秒：拿下後最慢約 2 秒暫停，戴著時每分鐘約 50 ms CPU，**超過閒置預算（10 ms）**，所以預設關、只在耳機連著電腦且開了設定時才聽。
狀態（`d[5]` bit1｜bit3）有變才叫醒主執行緒；第一次收到只記狀態，不當成拿下或戴上。

## 2026-11-25　右下角卡片視窗（`Placement::BottomRight`）與卡片動畫

**做了什麼**
- `show_rich_activity` 多一個 `Placement`：`Capsule`（原本的膠囊卡片）或 `BottomRight`（核心另開的小視窗，`app/src/corner.rs`）。
  模組只選位置；藍牙模組原本以 `card_position` 設定，2026-11-26 起固定為右下角（見下方）。
- 卡片零件動畫：`Module::activity_layers` 回傳 `Layer { rect, intro }`，核心各畫一次後交給 DComp 播 `Intro`（Rise／Grow／Lift／Frames）。
- **跟著 Windows 的「動畫效果」設定**（2026-12-25 補）：使用者關掉它（設定 → 協助工具 → 視覺效果）時，膠囊、面板與卡片一步到位、通知不閃、零件直接停在最後的樣子；右下角卡片只留 0.15 秒的淡入。
  每次動畫開始前用 `SPI_GETCLIENTAREAANIMATION` 問一次（`spring::motion_on`），不監聽、不加自己的設定。關掉時改用 1 毫秒走完的 `Spring::jump()`，中途打斷與結束計時器都照原本的流程。
- AirPods 卡片照 iPhone 的樣子：左邊一對耳機、右邊充電盒持續旋轉，下面各一個電量圓環（耳機取左右耳較低者）。
  旋轉圖是兩張 96 格（每列 12 格）的 sprite sheet（`crates/bluetooth/assets/pro_buds.png`、`pro_case.png`，共 740 KB 內嵌），
  `Intro::Frames { looping: true }` 用 X、Y 兩條步進位移動畫換格，預先寫好 30 秒，由 DWM 執行。
  素材授權見 `crates/bluetooth/assets/CREDITS.md`（PodPop 自己算的圖，MIT）。

**為什麼**
- 使用者要跟 iPhone 一樣的卡片（對照使用者 iPhone 的錄影）。AirPodsDesktop 用 Apple 的影片（每型號約 2.5 MB AVI）＋每格 CPU 去背，
  授權（GPL）與效能都不適合；改用 PodPop 自己算的旋轉圖，用 DComp 換格，播放期間我們的執行緒零 CPU。
- 中間試過 PodPop 用 CC BY 4.0 模型算的開盒片段（播一次停在最後一格），使用者看過 iPhone 錄影後改成持續旋轉。
- 需要時才建立視窗、不預先建立隱藏視窗：實測從要求到第一格 59.5–65.9 ms（10 次，release），
  其中大部分是本機每建立一個視窗約 55–65 ms 的外部延遲，仍在「冷啟動 150 ms」的同級預算內；
  預先建立要讓視窗、DComp target 與 surface 常駐。這個方案沒有實作來量，判斷依據是常駐物件的大小，以及現在的延遲已經可以接受。
- 螢幕：用**主工作列所在的螢幕**（`SHAppBarMessage(ABM_GETTASKBARPOS)` + `MonitorFromRect`），與通知區域同一角，不跟著游標跳。
  位置取該螢幕的工作區域（`rcWork`）右下角、留 12 DIP；工作列自動隱藏且在下／右邊時再讓出 4 像素的觸發帶。

**驗證**
- 5 次顯示／收起（release）：要求到第一格 64.8–70.9 ms，handle 不累積。
- 顯示中 Private Working Set 約 +7 MB（兩張 sheet 的 surface）。**WARP 會把用過的記憶體留著**：收起後停在約 24 MB，
  所以卡片視窗銷毀後呼叫 `ID2D1Device::ClearResources(0)` + `IDXGIDevice3::Trim()`，實測回到 9.5 MB（與閒置相同）。
- sprite 只在畫卡片時用 WIC 解碼、畫進 surface 後即丟，閒置時不占記憶體。
- 全螢幕時兩種位置都不顯示；進入全螢幕時右下角視窗直接銷毀。

## 2026-11-26　偷懶模式（子母畫面）：放棄

**做了什麼**：原型用 `DwmRegisterThumbnail` 把 Chrome 的影片區域縮圖放進 Ovelo，以 `PrintWindow` 抓畫面、8×8 格亮度差自動找影片位置，也做了手動框選。CPU 0、點擊與框選都正常。

**為什麼放棄**：Chrome 有原生的視窗遮蔽偵測，視窗被完全蓋住或最小化時就停止繪製，縮圖變白。使用者要的正是「Chrome 縮小或被蓋住時也能在 Ovelo 看影片」，所以核心需求做不到。OnTopReplica、PiP-Tool 也有同樣限制。繞過的方法只有瀏覽器擴充功能，但使用者不上架、也不要求使用者開開發人員模式，因此不採用。

**程式碼保留在**：標籤 `archive/lazy-mode`（3c6a695），含 `docs/lazy-mode/` 原型筆記。

## 2026-11-26　AirPods 卡片只留右下角

使用者最後要的是右下角的 iPhone 風格卡片，膠囊下方的版本不再使用。移除藍牙模組的 `card_position` 設定，固定呼叫 `show_rich_activity(.., Placement::BottomRight)`，少一個要維護的路徑。核心的 `Placement::Capsule` 是通用 API，保留給其他模組。舊設定檔裡若還有 `card_position` 會被忽略。

## 2026-11-26　通知列原型：UserNotificationListener 在未打包程式的能力

目標：做 `crates/notifications`，收集各程式的 Windows 通知。原型在 scratchpad（不在 repo），用 PowerShell 5.1 與一支 `windows` 0.62 的 Rust 小程式測，兩者都是未打包程式。

| 項目 | 結果 | 狀態 |
|---|---|---|
| `GetAccessStatus` / `RequestAccessAsync` | 都回 `Allowed`，沒有跳出詢問 | 已驗證 |
| `GetNotificationsAsync(Toast)` | 讀得到 26 筆（Discord、Claude…），有 AUMID、標題、內文 | 已驗證 |
| `NotificationChanged` 訂閱 | 失敗 `0x80070490`（找不到元素）；未打包就收不到 | 已驗證 |
| 監看 `%LOCALAPPDATA%\Microsoft\Windows\Notifications\wpndatabase.db*` | 新通知進來（清單從 26 筆變 28 筆）後 15 秒內，檔案沒有任何變更事件，修改時間也沒變；通知服務延後寫檔 | 已驗證：不可用 |
| `SetWinEventHook(EVENT_OBJECT_SHOW)` 抓通知橫幅視窗 | 測兩次都沒看到橫幅視窗出現；可能是本機關了橫幅或開了勿擾。就算可用，勿擾或全螢幕時也不會有橫幅 | 待驗證，不可靠 |
| 點通知讓原 App 執行對應動作 | `UserNotification` 沒有觸發 launch 參數或按鈕的 API，只拿得到 AUMID，最多用 AUMID 把 App 叫起來（`IApplicationActivationManager`） | API 層面確認；叫起 App 待驗證 |

可選的方向（不准輪詢）：

1. **只在需要時讀**：展開面板時呼叫一次 `GetNotificationsAsync`。Ovelo 自己的通知（CLI、Claude）照常即時。成本零，但其他 App 的新通知不會有即時活動提示。
2. **Sparse package**（帶 external location 的簽章 MSIX）取得 package identity，`NotificationChanged` 照文件應可用（待驗證）。成本：要 Windows SDK 的 makeappx/signtool、自簽憑證必須裝進「受信任的人」（要系統管理員權限），公司政策可能擋側載。這等於改電腦的信任設定，要使用者和 IT 同意。
3. **橫幅視窗 hook + 1 的補讀**：橫幅出現時重讀清單。勿擾或全螢幕時會漏，要先驗證本機的橫幅視窗。

- `RemoveNotification(id)` 未打包可用（已驗證：移除 6 則 PowerShell 測試通知，回傳成功）。「全部清除」用逐一移除面板上看得到的那些，不呼叫 `ClearNotifications`，避免刪掉讀取之後才進來、使用者還沒看過的通知。`ClearNotifications` 未測。

**決定（2026-11-26，使用者選 1）**：`crates/notifications` 只在展開面板時讀清單。背景執行緒停在 `recv()`，第一次展開才建立；圖示用 `AppDisplayInfo.GetLogo` + WIC 解碼成 48 px，每個 App 只解碼一次。點通知用 `ShellExecute("shell:AppsFolder\<AUMID>")` 把 App 叫到前景（待實測：AUMID 沒有對應開始功能表捷徑的 App 可能叫不起來）。
Ovelo 自己的通知：外部程式用 `send` 送給 `notifications` 模組會進清單；`ovelo-cli notify` 也會進清單：核心處理 notify 時，把同一則請求（`cmd = "notify"`）用 `deliver` 轉給 `notifications` 模組，模組只收進清單、不再顯示即時活動（避免跳兩次）；沒啟用通知列時直接略過（2026-11-26 使用者同意，已實測）。

**LINE 收不到（2026-11-26 已驗證）**：LINE 電腦版（`%LOCALAPPDATA%\LINE\bin\current\LINE.exe`）用自己畫的右下角彈出視窗，不走 Windows 通知，所以通知中心裡沒有它（當下清單只有 Claude、Outlook、Discord、系統列印通知）。`UserNotificationListener` 讀不到。可能的替代：用 `SetWinEventHook` 只監看 LINE 行程的視窗出現，再用 UI Automation 讀彈出視窗的文字。待原型驗證：彈出視窗的文字是否讀得到、LINE 改版是否容易壞。

**LINE 原型結果（2026-11-26）**：
- 偵測彈出視窗：可行（已驗證）。`SetWinEventHook(EVENT_OBJECT_SHOW)` 只掛 LINE 行程，新訊息時收到一次事件：Qt 視窗 `Qt663QWindowToolTipSaveBits`，UIA class `ToastMessageWindow`，出現在主螢幕右下角。事件驅動，沒有輪詢。class 名稱含 Qt 版本號，LINE 升級 Qt 時會變，比對要用 UIA class `ToastMessageWindow` 或前綴。
- 讀內容：UI Automation 不行（已驗證）。整個視窗只有 3 個元素，唯一有名字的是視窗本身「LINE」，傳訊人和內文沒有公開給 UIA。
- 剩下的做法：只提示「LINE 有新訊息」（不含內容）；或在彈出時擷取視窗畫面，用系統內建的 `Windows.Media.Ocr` 辨識文字（不需外部 crate，待驗證：未打包可用性、繁中辨識品質、耗時與記憶體）。

**LINE 只提示「有新訊息」（2026-11-26，使用者選定，已實測）**：`crates/notifications/src/line.rs`。啟動時開一條執行緒，掛**全域**的 `EVENT_OBJECT_SHOW`（`WINEVENT_SKIPOWNPROCESS`），在 `GetMessageW` 等事件；比對標題「LINE」→ class `Qt*ToolTipSaveBits` → 行程是 `LINE.exe`，便宜的先比。符合時累加計數並喚醒模組：膠囊即時活動「LINE 有新訊息」，清單裡同一則累加「N 則新訊息」，點了用 `ShellExecute(LINE.exe)` 叫到前景。實測：收到訊息後清單出現「LINE · 有新訊息」。
- 為什麼是全域 hook：只掛 LINE 行程需要知道 LINE 何時啟動、重開，又沒有便宜的事件可接。代價是任何程式顯示視窗（選單、tooltip…）都會叫醒這條執行緒一次，做一次 `GetWindowTextW` 就丟掉。使用者沒在操作時不會有這類事件。
- 量測（60 秒，臨時設定 clock + notifications）：`line = true` 4 次為 0、0、0、62.5 ms；`line = false` 為 0。62.5 ms 那次推測是量測期間其他程式在開關視窗，未確認。不想要這個代價可以設 `line = false`。

## 2026-11-26　膠囊標記改成透明底

面板展開時，即時活動標籤顯示「Claude 完成 · Ovelo」，右半邊被一塊黑色方塊蓋住。原因：`Gfx::draw_badge` 就算標記是空字串也填 `Color::Background` 的不透明底色，而標記的 visual 疊在活動之上。改成先 `Clear` 成透明，有文字才畫底色小方塊。收合時標記下面就是膠囊底色，看起來一樣。

## 2026-11-26　模組滾輪事件（Event::Wheel）

核心收到 `WM_MOUSEWHEEL`（螢幕座標，`ScreenToClient` 換算）時，只在面板展開時交給滑鼠底下的模組：`Event::Wheel { x, y, notches }`，往上為正。
主視窗是 `WS_EX_NOACTIVATE`，不會有焦點；滾輪靠系統「捲動停留在上方的非使用中視窗」（`HKCU\Control Panel\Desktop\MouseWheelRouting = 2`，Windows 10/11 預設）送進來。已驗證：焦點在別的程式時，在通知列上滾 3 格，訊息送到 Ovelo，清單往下捲 3 則。若使用者關掉這個系統設定，滾輪會送到前景程式，Ovelo 收不到（未處理）。

## 2026-11-26　頁面：膠囊上的點點切換（只靠手點）

**做了什麼**：設定檔可以寫 `[page.<名稱>]`（`color`、`modules`），最多 4 頁、依檔案順序。膠囊左側原本的綠點變成一排點點，目前那頁實心、其他頁 35% 不透明；點一下切換（收合時點點點會切頁並展開）。沒寫 `[page.*]` 時只有一頁，行為和以前完全一樣。不記住上次的頁面，啟動時一律第一頁。

**怎麼守住效能**：
- 所有頁面的模組都會建立（背景工作照常，例如藍牙、通知），但只有目前那頁收得到 `Shown`、能設計時器、會被畫；其他頁的模組 visual 拿掉內容、釋放 surface（`Gfx::park_slot`）。
- 視窗大小取所有頁面中最大的面板（`Layout::compute` 的 `room`），切頁只重新排版並用 clip 彈簧動畫改變面板大小，不改視窗大小。
- 展開時可點擊範圍改成「目前面板＋回彈邊距」，不是整個視窗，小頁面旁邊的空白處滑鼠會穿透。
- 點點顏色由設定決定、數量不定：背景重畫時建一支 brush 重複 `SetColor`。背景只在排版、固定、切頁（使用者操作）時重畫，不在每幀的路徑上，與 `draw_border_color` 同樣做法。

**驗證**：release 版模擬點擊兩個點點來回切換，截圖確認面板內容與寬度隨頁面改變、點點狀態正確；measure.ps1 閒置 CPU 0、記憶體 9.16 MB（見 perf-log）。

## 2026-11-26　拖曳排列模組（編輯模式）

**操作**：展開面板後按右鍵進入編輯模式（品牌列左側顯示「拖曳排列・右鍵完成」，面板自動固定），拖曳模組換位置，拖到另一頁的點點就移到那一頁；再按右鍵或收合面板結束。原本「右鍵結束程式」改到系統匣選單。

**寫回設定檔，不加 crate**：只把 `[page.<名稱>] modules`（沒寫頁面時是 `[modules] enabled`）那個陣列的文字換掉（`config::set_array`），其他註解、空行、排版、換行字元原樣保留；陣列跨行、字串或註解裡有括號都處理（有單元測試）。因此不需要引入 `toml_edit`。寫完立即重新讀取並套用，設定檔監看隨後的通知會因內容相同而略過。

**效能**：拖曳時每次滑鼠移動只改模組 visual 的位移（DirectComposition offset）並提交，不重畫內容；只在使用者按住拖曳期間發生，放開就停止。被拖的模組在第一次移動時移到最上層。編輯模式本身沒有動畫、沒有計時器。

**待確認**：實際手感（拖曳門檻 4 DIP、放下位置的判定）由使用者手動測試；沒有用腳本模擬（公司防毒會攔 PowerShell 腳本）。

## 2026-11-26　設定改成獨立程式 ovelo-settings.exe（取代面板內設定頁）

**經過**：先做了面板內的設定頁（齒輪打開、取代模組區），使用者要的是一個獨立的設定視窗：管理模式（新增、改名、改顏色、刪除）、預覽各模式的面板、從「支援的模組」拖進去排列，以及設定瀏海的顯示（收合時顯示什麼、顏色與主題、展開／收合的時機、大小與位置）。面板內設定頁沒有合併就拿掉了。

**決定**：參考 PowerToys（常駐的核心很小，`PowerToys.Settings.exe` 只在打開設定時執行），做獨立的 `ovelo-settings.exe`：
- 只在打開時執行、關掉就整個結束，Ovelo 本體不常駐它的任何資源，所以它可以用 GPU 繪製。
- 一樣用 Rust + Direct2D 自己畫（使用者選擇，不用 GUI 框架）；好處是可以載入各模組、用模組自己的 `draw` 畫出真實預覽。
- 設定寫回 `config.toml` 時只換掉改動的值（`config::set_raw`），註解保留；本體靠既有的檔案變更事件套用，兩個程式之間不需要其他溝通管道。
- 面板上的右鍵拖曳排列，等設定視窗能拖曳後再移除（使用者決定排列只在設定視窗做），避免中間有一段時間不能排列。

CLAUDE.md 第 3 節已加入「設定視窗」一段（使用者同意）。

**2026-12-25 補充：改用 CPU 繪製**（`D2D1_RENDER_TARGET_TYPE_SOFTWARE`）。原本用 GPU，第一次繪製要載入顯示卡驅動，視窗出現後會空白一下。設定視窗的畫面小、只在操作時重畫，GPU 沒有好處。同一台開發機實測：

| | GPU | CPU |
|---|---|---|
| 第一次繪製 | 173–211 ms | 22–38 ms |
| 之後每次重畫（1000×680） | 約 2.9 ms | 約 3.5 ms |
| 之後每次重畫（1920×1080 最大化） | 約 2.9 ms | 約 4.5 ms |
| 私有記憶體（剛開） | 57 MB | 18 MB |

兩種畫出來的畫面，五頁都只有不到 1% 的像素有細微差別，肉眼看不出來。

## 2026-11-26　設定視窗：編輯模式與拖曳排列

**做了什麼**（`app/src/bin/ovelo-settings/`）：
- 模式頁：模式卡片裡的小膠囊就是放在那個模式的模組；從右邊「支援的模組」拖進卡片就加入，拖動小膠囊可以排序、換到別的模式，拖出卡片就移除。
- 點卡片選取，下方可以改名稱（Windows 內建的 EDIT，打字與輸入法交給系統；按 Enter 或點別處就存）、選顏色（8 色）、刪除；「新增模式」最多 4 個。
- 每次修改把所有 `[page.*]` 區段刪掉、依序重寫成 `[page.p1]`、`[page.p2]`…（顯示名稱放在 `name`，可以是中文），其他設定與註解不動。缺點：使用者自己寫在 `[page.*]` 區段裡的註解會不見。
- 寫回設定檔的程式碼（`set_raw`、`add_section`、`remove_section`…）搬到設定程式的 `edit.rs`：只有設定視窗會寫設定檔，本體只讀。

**本體的配合**：
- 拿掉面板上的右鍵拖曳排列（使用者決定排列只在設定視窗做）。右鍵在面板上不再有作用，結束程式在系統匣選單。
- 設定檔重新載入時，若設定視窗開著（找得到 `OveloSettings` 視窗類別），不顯示「設定已套用」：修改是使用者在設定視窗裡做的，每點一下就跳一次通知太吵。

**驗證**：寫回設定檔的函式有單元測試（新增／刪除區段後解析結果正確、刪掉再加回內容不變）。拖曳與編輯的手感由使用者手動測試。

## 2026-11-26　瀏海頁：膠囊外觀、時機、主題可在設定視窗調整

**本體新增 `[capsule]`**：`label`（膠囊中間的文字，空字串就只留點點，最多 20 字）、`dots`（模式點點，關掉後也不能點來切換）、`width`（收合寬度 160–300）、`top`（離螢幕上緣 0–24）。`Layout::compute` 多一個 `Geometry` 參數；即時活動的膠囊寬度取 `max(340, 收合寬度 + 40)`，收合設得很寬時活動仍會變寬。位置固定在主螢幕上緣置中（換螢幕要處理顯示器變更事件，之後再做）。

**設定視窗「瀏海」頁**：兩欄四張卡片。
- 收合時顯示什麼：中間文字（Windows 輸入框）、模式點點開關。
- 大小與位置：寬度（每次 ±4）、離上緣（±2）。
- 展開／收合的時機：停留多久展開、離開多久收合（±20 ms，0–2000）、全螢幕時隱藏。
- 顏色與主題：4 組主題（預設、純黑、石墨、午夜藍，改背景／卡片／文字／次要文字／邊框）與 8 個強調色。設定視窗自己也跟著換色。
- 每點一下就用 `edit::set_raw` 只改那一個值寫回；設定檔沒有 `[capsule]` 區段時自動加在最後。

**沒做**：收合時顯示時鐘或正在播放的歌（時鐘要每分鐘喚醒一次，違反「閒置 0 喚醒」，要先討論；歌名要新的模組介面）、自訂顏色碼、選擇顯示在哪個螢幕。

## 2026-11-30　圖示、選擇螢幕、按鈕提示、設定預覽、備忘錄與 Outlook 會議

**圖示**：`scripts/make_icon.py` 只用 Python 標準函式庫畫出 `app/assets/ovelo.ico`（黑色膠囊、左邊綠點、右邊一條淺色字，16–256 px）。`app/build.rs` 用 Windows SDK 的 rc.exe 把圖示與 manifest 編進 ovelo.exe 和 ovelo-settings.exe，不引入 embed-resource 之類的 crate；找不到 rc.exe 只警告，圖示退回系統預設。系統匣與設定視窗用資源編號 1 載入。

**manifest**：宣告 Common Controls 6，tooltip 與輸入框才是現代樣式。DPI 感知仍由程式碼設定。

**選擇螢幕**：`[capsule] monitor`，0 = 主螢幕，1、2… = 依位置由左到右（同一欄由上到下）第幾個螢幕；指定的螢幕不在了就回到主螢幕。只在排版時（啟動、設定變更、`WM_DISPLAYCHANGE`）列舉一次（`app/src/monitors.rs`）。設定視窗「瀏海」頁可以選。右下角卡片仍在主工作列所在的螢幕。

**按鈕提示**（CLAUDE.md 第 7 節「所有按鈕都要有 tooltip」）：
- `Module::tooltip(x, y) -> Option<&str>`（預設 None），核心只在面板展開（或儀表板開著）、滑鼠移動時問；觸控點儀表板不會跳提示；文字沒變就什麼都不做，所以平常的滑鼠移動不配置記憶體。
- 用 Windows 內建 tooltip 的追蹤模式，停留 450 ms 才顯示（只在滑鼠停在按鈕上時計時，符合「只在看得到時計時」）。第一次要顯示時才載入 comctl32、建立 tooltip 視窗；從沒停在按鈕上就不花任何資源。
- 模式點點顯示模式名稱、齒輪顯示「設定」；音樂、通知、藍牙、程式切換、備忘錄、Outlook 的按鈕都有提示。設定視窗的按鈕也有（同一份 `tooltip.rs`）。

**設定視窗「預覽」頁**：建立模式裡用到的模組（第一次打開預覽頁才建立），照常送 `Shown`／`Wake`／`Timer`，用模組自己的 `draw` 畫出面板，外框與品牌列用本體同一份 `Layout` 計算，所以看到的就是展開後的樣子。點擊不轉給模組；即時活動、標記、卡片忽略。Claude 用量模組在預覽裡強制 `probe = false`，避免多花額度。

**備忘錄模組**（`crates/memo`）：`%APPDATA%\Ovelo\memo.txt`，一行一項，格式同 Markdown 待辦（`- [ ]`／`- [x]`），用記事本就能改。不監看檔案：每次展開才在背景讀一次；打勾、清除已完成在背景寫回。新增：`ovelo-cli memo "文字"`（直接附加到檔案，Ovelo 沒在執行也能記）或點面板上的筆用記事本編輯。

**Outlook 會議模組**（`crates/outlook`）：每次展開在背景執行緒用 COM（IDispatch 晚期繫結）問**已經開著**的傳統版 Outlook，讀今天還沒結束的會議（只讀主旨、時間、地點、全天，不會觸發 Outlook 的程式存取安全提示），讀完執行緒就結束。展開期間只在整分喚醒更新倒數。
- `Restrict` 的日期要用使用者地區設定的格式，所以用 `GetDateFormatEx(DATE_SHORTDATE)` 加 24 小時制 `HH:mm` 組字串。
- 日期欄位是 `VT_DATE`，`f64::try_from(&VARIANT)` 讀不到（回傳 0），要直接讀 `date` 欄位。
- 新版 Outlook（olk.exe）沒有 COM 介面，讀不到。電腦上沒有傳統版時顯示「只能讀傳統版 Outlook，這台電腦沒有安裝」，點了沒有動作；有裝但沒開時顯示「沒有開啟傳統版 Outlook」，點一下會開啟。
- **驗證**：`cargo run -p ovelo-outlook --example outlook_probe` 在開發機上連到執行中的 Outlook，132 ms 讀完；把範圍暫時放寬到前後 14 天讀到 5 個會議，時間正確。

## 2026-11-30　全域快捷鍵、收合顯示歌名、模組選項頁、開機自動啟動

**全域快捷鍵**（CLAUDE.md 第 7 節）：`[general] hotkey = "Ctrl+Alt+O"`（`""` 不用）。`RegisterHotKey` 由系統送 `WM_HOTKEY`，不掛鍵盤 hook、不輪詢。收著時按：展開並固定；開著時按：收合；全螢幕時不動作。設定改了才重新註冊；被其他程式佔用時顯示在面板下方。設定視窗「瀏海」頁可以在幾個組合之間切換。**驗證**：Ovelo 執行中從外部再註冊 Ctrl+Alt+O 會失敗，代表 Ovelo 持有它。

**收合時顯示歌名**：`[capsule] now_playing = true`。新的 `Context::set_caption(&str)`（預設空實作），音樂模組在換歌、開始／停止播放時呼叫；核心只在文字真的改變時重畫一次膠囊背景，全螢幕期間只記住、恢復時再畫，閒置時仍然 0 喚醒。沒有做「收合顯示時鐘」：要每分鐘喚醒一次，違反閒置 0 喚醒（2026-12-25 起可以選用，預設關閉，見最後一節）。

**設定視窗「模組選項」頁**：各模組的開關與數值（時鐘 12 小時制、通知列數、藍牙低電量門檻…）。選項清單寫在設定程式（`MODULE_OPTIONS`），完整說明直接取自預設設定檔的註解，滑鼠停在選項上顯示；測試檢查清單裡的預設值、範圍、說明都和預設設定檔一致。內容比視窗高時用滾輪捲動。

**開機自動啟動**（設定視窗「關於」頁）：寫在 `HKCU\...\CurrentVersion\Run` 的 `Ovelo`。舊的安裝方式是「啟動」資料夾的 `Ovelo.lnk`，判斷時兩者都看，開啟時已有捷徑就不寫登錄檔（避免啟動兩次），關閉時兩者都移除。登錄檔指到別的資料夾、或在工作管理員停用過時，開關顯示關閉；再打開就改成現在的位置並取消停用。

**順便修正**：備忘錄模組單獨編譯時 `HSTRING::from(&OsStr)` 不存在（那個轉換要 windows-strings 的 std feature，和其他 crate 一起編時才被打開），改成 `&str`。

## 2026-11-30　隱私指示燈、計時器、每個模組各自的標記

**隱私指示燈**（`crates/privacy`）：Windows 把「誰在用麥克風／鏡頭」記在 `HKCU\...\CapabilityAccessManager\ConsentStore\{microphone,webcam}`（每個 App 一個子機碼，傳統程式在 `NonPackaged` 底下），`LastUsedTimeStop` 為 0 就是正在使用；工作列的麥克風圖示也是看這份紀錄。背景執行緒對兩個機碼用 `RegNotifyChangeKeyValue`（監看子樹）＋ `WaitForMultipleObjects` 等通知，平常 0 CPU；叫醒後重新列舉（實測約 1 ms），狀態變了才喚醒主執行緒。收合膠囊右側亮紅色的麥克風／鏡頭圖示，開始使用時即時活動說是哪個 App；啟動當下就在用的只亮燈不跳通知。只驗證了「沒有人在用」的情況（`cargo run -p ovelo-privacy --example privacy_probe`）；有人在用時的顯示要開會議或相機實測。

**標記可以畫圖示**：標記第一個字是 Segoe Fluent Icons 的私用區字元（U+E000–U+F8FF）時，用圖示字型、警示色畫。

**每個模組各自的標記**：以前整個膠囊只有一個標記值，後設定的蓋過先前的，計時器結束清掉標記時會連麥克風的紅色圖示一起清掉。現在每個 Slot 記住自己的標記與設定順序，核心挑一個顯示：圖示標記（警示）優先，其次最近設定的；模組清掉自己的，就改顯示別人的。模組介面不變。

**計時器**（`crates/timer`）：5／15／25／45 分鐘，可以暫停、停止；`ovelo-cli timer 25`／`timer stop`。收合時不逐秒更新：標記只顯示結束的時刻（⏱15:30），開始、暫停、結束各改一次；時間到由一條背景執行緒 `recv_timeout` 一次等到那一刻（停止或暫停時丟掉傳送端，執行緒立刻結束），用停留型即時活動提醒。面板展開時才每秒重畫剩餘時間。

**量測**：見 perf-log 2026-11-30。啟動到膠囊出現 103 ms（Ovelo 自身），閒置 9.56 MB、0 ms／60 秒。

**麥克風靜音**（隱私指示燈面板）：點麥克風那一列，把預設錄音裝置（「通訊」與「一般」兩個角色）一起靜音或取消，即時活動確認。Core Audio 的呼叫放在短命的背景執行緒（MTA），做完就結束；每次展開讀一次狀態（會議軟體也可能改過），不常駐 `IAudioEndpointVolumeCallback`。開發機目前沒有可用的錄音裝置（AirPods、耳機的麥克風只在連線時出現），所以只驗證了「找不到錄音裝置」的情況。

**每個 crate 要能單獨編譯**：workspace 一起編時 `windows` 的 features 會合併，模組少開了 feature 也編得過（例如 `IMMDevice::Activate` 需要 `Win32_System_Com_StructuredStorage`、`HSTRING::from(&OsStr)` 需要 windows-strings 的 std）。用 `cargo check -p <crate> --all-targets` 逐一檢查，12 個 crate 都通過。

## 2026-11-30　外掛區塊（widget）與副螢幕儀表板

**外掛區塊**（`crates/widget`，說明見 [plugins.md](plugins.md)）：設定檔寫 `[module.widget-<名稱>]`，把 `widget-<名稱>` 放進模式就出現。
- **做法**：Ovelo 用 `command` 啟動外掛，外掛每印一行 JSON 就更新；面板展開、收合、點擊、滾輪寫成 JSON 事件給外掛的標準輸入。不常駐的資料用 `ovelo-cli widget <名稱> --text ...`（走原本的本機 API `send`）。
- **為什麼用標準輸入輸出，不讓外掛自己連 named pipe**：CLAUDE.md 第 2 節第 5 條寫的是「透過 named pipe 傳 JSON」。標準輸入輸出本身就是匿名管道（同樣是 pipe、同樣是 JSON），而且外掛的生命週期由 Ovelo 管：外掛不用知道管道名稱、不用處理重連，任何語言 `print` 就能用；Ovelo 結束時外掛一起結束。需要外掛自己連線的情況（不是 Ovelo 啟動的程式）用本機 API 的 `send`。**CLAUDE.md 這一條的文字要不要改，待使用者決定。**
- **核心不被拖慢**：讀、寫各一條執行緒（32／64 KB 堆疊），主執行緒從不等外掛；外掛不讀標準輸入時，寫入佇列滿了就丟事件。連續很多行時只保留合併後的最新狀態，同一時間最多一則喚醒在排隊。提醒每個外掛最快 3 秒一則。一行最多 4 KB、欄位最多 120 字。
- **不留孤兒行程**：外掛放進 Job object（`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`）。模組被移除時關掉 Job；Ovelo 被強制結束時系統關掉 Job handle，一樣會結束外掛和它的子行程。
- **模組 id**：`Module::id` 是 `&'static str`，外掛名稱是設定檔裡的字串，所以核心把名稱 intern（每個名稱只 leak 一次，設定重載不會累積），模組介面不必改。
- **驗證**：`cargo run -p ovelo-widget --example widget_probe -- "python -u scripts\plugins\sysinfo.py"` 收到 `shown` 後開始輸出、收到 `click` 換成記憶體；結束後沒有殘留 python 行程。在 Ovelo 裡實測外掛區塊與 `ovelo-cli widget` 都正常更新。

**副螢幕儀表板**（`app/src/dashboard.rs`，`[dashboard]`）：把一個模式的模組放大鋪滿另一個螢幕的工作區域。起因是有人想把 Ovelo 放在 Corsair Xeneon Edge（14.5 吋、2560×720 觸控長條螢幕）上一直顯示時間、音樂、通知。
- **視窗**：`WS_POPUP`、`TOOLWINDOW | NOACTIVATE | NOREDIRECTIONBITMAP`，**不置頂**、放在 `HWND_BOTTOM`（像桌面小工具，拖到那個螢幕的視窗照常蓋住它），點擊不搶焦點。觸控點一下系統會轉成滑鼠左鍵，不必另外處理觸控。
- **放大**：模組照原本的 DIP 大小畫，只是用「螢幕 DPI × 放大倍數」的 DPI 畫進較大的 surface（Direct2D 向量繪製，放大不會糊；上限 3 倍，避免封面這類點陣圖太糊）。等比例放到剛好放得下，橫向平均分布、垂直置中。背景是 1×1 的 surface 用縮放鋪滿。
- **看得到的定義**：模組在儀表板上時一直算看得到：`set_timer` 有效、收合面板時不停它的計時器、不送 `Hidden`；內容改變就畫。面板與儀表板各有自己的 dirty 旗標。關掉儀表板時，面板上也看不到的模組停計時器、收到 `Hidden`，並 Trim 繪圖裝置把記憶體還給系統。
- **不重建**：排版依據（模組、大小、工作區域、DPI、底色）沒變就不動；螢幕改變（WM_DISPLAYCHANGE）、設定改變、繪製管線重建後才重排。重建時視窗一起重建，避免對同一個視窗重複建立 composition target 而洩漏。
- **DirectComposition 的坑**：`AddVisual(visual, insertAbove, None)` 沒有參考 visual 時，`insertAbove = true` 是放在**最底下**。第一次寫反了，背景蓋住所有模組。
- **驗證**（開發機兩台 2560×1440，用左邊那台當儀表板，臨時設定檔）：時鐘、音樂、外掛（CPU）、`ovelo-cli widget` 區塊都正確放大顯示；對儀表板送點擊，外掛收到 click 換頁；設定檔關掉儀表板後視窗消失、再打開又出現。開著儀表板（4 個模組、2 倍）Private Working Set 約 21.6 MB，關掉並 Trim 後 14.8 MB；閒置 CPU 開與關都是 0 ms／20 秒（音樂暫停中）。
- **限制**：儀表板上沒有按鈕提示（觸控螢幕用不到）；有程式在儀表板那台螢幕上全螢幕時，儀表板被蓋住但仍會照常更新。

**設定視窗**：「模式」頁右邊的模組清單改成兩欄、只顯示名稱（說明移到提示）：11 個模組加上外掛區塊原本會超出視窗下緣。設定檔有 `[module.widget-*]` 的外掛區塊自動出現在清單裡。「瀏海」頁新增「副螢幕儀表板」卡片（開關、哪個螢幕、哪個模式），這一頁也改成可以用滾輪捲動。

**一直看得到的模組不能只在 `Shown` 讀資料**（為了儀表板一起修）：通知列、Outlook、備忘錄原本只在展開時讀一次，放在儀表板上會一直停在舊資料。
- 通知列：看得到時每 30 秒重讀清單（Windows 不讓未打包的程式即時收到新通知，只能重讀；收起時核心停掉計時器，閒置仍 0 喚醒）。
- Outlook：本來就每分鐘更新倒數，現在每 5 分鐘順便重問一次 Outlook，接住新排的會議。
- 備忘錄：`ovelo-cli memo` 寫完檔案後送 `send module = "memo" reload = true`，模組重讀；Ovelo 沒開時照樣只寫檔案。
- 計時器每秒更新的狀態字串改用 `write!` 寫進原本的 `String`，不再每秒配置記憶體。
- 外掛換了 `command`（設定檔熱重載）：馬上結束舊外掛、啟動新的並清掉舊內容，不必等下一次展開。每次啟動用新的收件匣，舊外掛結束時的通知不會誤殺新外掛。**驗證**：儀表板上把外掛換成另一個指令，舊 python 行程結束、新內容出現；同時改強調色，儀表板也跟著重畫。

## 2026-12-01　繪圖裝置在背景執行緒建立，和建立視窗同時進行

**做了什麼**：啟動時一進 `main`（確認沒有別的 Ovelo 之後）就開一條背景執行緒 `ovelo-device`，建立 D3D11（WARP）、Direct2D 裝置與 context、DirectWrite 文字樣式；主題顏色等設定檔讀完再用 channel 傳過去，背景建 brush 前才等它。主執行緒同時讀設定檔、建立視窗，`App::new` 時 `join` 取回，只在主執行緒建立 DirectComposition 的 surface factory。背景失敗就在主執行緒照舊再建一次；裝置遺失後的重建不走背景。

**為什麼可以**：這是所有權移交、不是共用：背景建好後不再碰這些物件，主執行緒 `join` 之後才開始用。D3D11 裝置本身可跨執行緒；Direct2D（單執行緒 factory）與 DirectWrite 物件沒有執行緒綁定，只要求同一時間只有一個執行緒使用。程式裡用 `unsafe impl Send` 包一層 `Handoff` 表達這件事。

**驗證**（使用者設定的副本，`OVELO_TRACE` 量「顯示視窗」的 main 後累計，各 12 次）：
- 改前（`git stash` 同一時段編譯）：中位數 111.2 ms（105–241）。
- 改後：中位數 87.9 ms（81.8–99.5），快約 23 ms（−21%）。
- 試過的其他做法：只把 D3D11 放背景是 83–89 ms（6 次），和全部放背景差不多；讀完設定檔才開背景執行緒是 89–91 ms（晚開了約 4 ms）。最後選「一開始就開、主題稍後再傳」。
- 背景工作沒辦法完全和建立視窗重疊：建立視窗後還要等 12–17 ms（推測是載入 DLL 時搶 loader lock），所以省下的比裝置本身的 35 ms 少。
- 閒置記憶體 9.88 MB（改前 9.67 MB，波動範圍內），執行緒數不變（背景執行緒建完就結束），執行檔 1.70 MB。

## 2026-12-01　面板卡片等高

**做了什麼**：展開面板原本每個模組依自己的高度在一列裡垂直置中，高矮不一看起來參差。現在核心在背景 surface 上替每個模組畫一張卡片（同寬、高度取同一列最高的模組、`Color::Surface`、圓角 14），模組照舊畫在自己的 surface 上，放在卡片裡垂直置中；有標題列的模組（通知列、Claude、Outlook、備忘錄）用新的 `Module::anchor_top()` 貼齊卡片上緣，標題和隔壁對齊。設定視窗的預覽用同一套 `Layout::cards`。

**為什麼這樣做**：不改模組的大小與繪製（模組不用知道卡片多高），也不增加 surface：卡片畫在本來就有的背景 surface 上，只在排版、切換頁面時重畫。模組 surface 原本先填面板底色，改成清成透明，模組卡片的圓角才會透出底下同色的卡片，不會看到接縫。`anchor_top` 有預設值，既有模組與外掛區塊不用改。

**驗證**：使用者設定（時鐘、通知列、Claude、Outlook）展開截圖：四張卡片等高、沒有接縫，時鐘置中，三個標題在同一條線上。clippy 零警告、測試全過（新增 `cards_share_row_height_and_contain_their_module`）。

## 2026-12-01　設定視窗「連接 Claude Code」按鈕

**做了什麼**：設定視窗「模組選項」的 Claude 卡片加一列狀態與按鈕（`app/src/bin/ovelo-settings/claude_link.rs`），一鍵把 `ovelo-cli.exe hook`（Stop、Notification）與 `ovelo-cli.exe statusline` 寫進 Claude Code 的 `settings.json`，或拿掉。一般使用者不必手改 JSON、也不必知道 ovelo-cli 裝在哪。

**怎麼改檔案**：
- 自己寫一個保留原文的小 JSON 樹（數字、字串照原樣），寫回用和 Claude Code 相同的兩格縮排：Claude Code 寫的檔案改完只有 Ovelo 那幾行不同（測試 `round_trip_keeps_claude_code_formatting`）。不引入 serde_json，只在設定視窗裡，不影響 ovelo.exe。
- 連接前先拿掉所有指向 ovelo-cli 的項目再加新的：舊安裝位置、格式寫錯的項目都會被換掉，連按兩次不會重複。
- status line 只能有一個：別的程式在用就不搶。
- 先備份成 `settings.json.ovelo-backup`，寫到暫存檔再改名取代；不是合法 JSON 就不碰。

**順便發現**：開發機的 `settings.json` 裡，`Notification` 的 Ovelo handler 直接放在事件陣列裡、少了外層 `{ "hooks": [...] }`，Claude Code 不會執行它，所以「需要你回應」的提醒一直沒有生效。按「連接」會換成正確格式。

**驗證**：單元測試 6 項（保留格式、修正寫錯的項目、重複連接不重複、只拿掉 Ovelo、保留別人的 status line、跳脫字元與不合法 JSON）。實測用假的 `USERPROFILE`（仿照開發機格式的 settings.json），按「連接」後檔案正確、有備份、狀態變「已連接」；按「中斷連接」回到只剩原本的 hook。沒有動到開發機真正的 Claude Code 設定。

## 2026-12-01　鬧鐘模組與倒數計時器擴充

**做了什麼**：
- 倒數計時器擴充既有的 `crates/timer`：預設改為 5／15／25 分加一顆「開始」，大字兩側 −／＋ 一分鐘（閒置時調整自訂時長，計時中或暫停中調整剩餘時間）；時間到可播放系統的「鬧鐘」音效（`sound`）。順便修掉 `logic::buttons` 每次繪製配置 `Vec` 的問題，改回傳固定大小陣列。
- 鬧鐘另開 `crates/alarm`：`[module.alarm] times = ["07:30", …]`（最多 4 個、每天響）、`sound`。設定視窗「模組選項」的鬧鐘卡片每個鬧鐘一列：時 −／＋、分 −／＋（5 分鐘一格）、刪除，最後一列「新增」，寫回 `times`。

**為什麼分兩個模組**：倒數是短暫、操作在面板上的狀態，用相對時間；鬧鐘是存在設定檔裡的長期排程，用牆上時間，生命週期與設定來源都不同。合在一起會讓一個模組同時管兩種計時與兩種設定，使用者也無法只放其中一個。

**怎麼等**：一條 32 KB 堆疊的執行緒 `WaitForMultipleObjects([waitable timer, 取消事件])`。timer 用 `SetWaitableTimer` 的正數（UTC 絕對時間），本地時間先在 SYSTEMTIME 上加一天再用 `TzSpecificLocalTimeToSystemTime` 換算，夏令時間的日子也對。`fResume = false`：不為鬧鐘叫醒睡眠中的電腦，醒來時錯過的會馬上觸發。設定改變時設取消事件、執行緒自己關 handle 結束，再排下一個。響的那一秒內重新計算時，「剛好等於現在」算已過，不會重響。

**限制**：時區改變不會重排（要等下一次響或設定改變）；設定視窗開著時，預覽裡的鬧鐘模組也會排一份，同一刻可能多播一次音效。

**驗證**：單元測試（時間解析、下一個鬧鐘、跨午夜、設定全有或全無、到期時間在未來、設定視窗 ± 循環）；clippy 零警告。
實測（scratchpad 的獨立設定檔、debug 版）：鬧鐘設在一分鐘後，膠囊收合狀態準時跳出「⏰ 鬧鐘 14:42」，面板上的下一個鬧鐘隨即換成 23:50；倒數 −／＋ 調整時長、開始、計時中 −1 分鐘都正確；設定視窗「分＋」與「新增」把 `times` 寫成 `["14:45", "23:50", "07:00"]`，行尾註解保留。

## 2026-12-02　評估設定視窗改用 Native Shell（nsh）：先不採用

**做了什麼**：用 nsh v0.8.0（Longbridge 的 Rust UI 框架，Apache-2.0，<https://nsh.dev>）的 Rust 版（`nsh init --template rust`，不帶 QuickJS）做設定視窗原型。原型放在 repo 外的暫存資料夾，沒有改到 Ovelo 的程式碼。原型內容：三個開關、一個輸入框，加上一個自訂元件 `ovelo-module`，用 Ovelo 時鐘模組自己的 `draw` 畫預覽。平台功能全關（`nsh-platform-windows` 的 `default-features = false`），release 用 `opt-level = "s"`、fat LTO、`panic = "abort"`、strip。

**能做到的**：
- nsh 的自訂元件（`NativeComponent::draw`）拿到的是 `ID2D1DeviceContext`，nsh 也用 `windows` 0.62.2，和我們同一版。所以 `Resources::new`、`Canvas::new` 和模組的 `draw` 都不用改就能畫進 nsh 視窗。
- 模組的計時器可以這樣接：背景執行緒睡到時間 → 呼叫 `ComponentContext::redraw()`（可以跨執行緒） → 下一次 `draw` 時把 `Event::Timer` 送給模組。
- 控制項：開關（`nsh_base::switch`）、輸入框（`nsh_core::element::input`）都有無障礙角色，也支援輸入法組字（IMM32）。

**為什麼先不採用**：

| | nsh 原型 | 目前的 ovelo-settings |
|---|---|---|
| 執行檔 | 7.2 MB | 1.8 MB |
| 開窗時間（第二次之後） | 0.7–0.9 秒 | 0.2–0.5 秒 |
| 開啟後的記憶體（Private WS） | 約 15 MB | 約 14 MB（含使用者設定的所有模組） |
| 依賴 crate 數量 | 529 個（間接帶進 tokio） | 很少 |
| 第一次 release 編譯 | 約 9 分鐘 | 很快 |

- 發行用的 zip 會從約 1 MB 變成約 4 MB，而且依賴政策要改，才能接受 GUI 框架和間接帶進的 tokio。
- v0.8.0 才剛發布，官方說要到 0.9.0 才凍結 API。
- 換來的好處：寫介面比較快、原生的輸入法與無障礙支援。這些目前還不足以抵掉上面的代價。
- 膠囊本體（ovelo.exe）不考慮改用 nsh：它需要 DirectComposition 屬性動畫、`WS_EX_NOREDIRECTIONBITMAP`、`SetWindowRgn` 點擊穿透，還要在全螢幕時完全不繪製，框架做不到。

**什麼時候再評估**：nsh 0.9.0 凍結 API 之後，或者設定視窗要加大量新頁面、自己畫的輸入框問題太多的時候。到時可以照上面的做法重做原型。

**驗證**：
- 用 `nsh test` 在 headless 環境跑 3 項測試，全部通過：開關切換與無障礙的 checked 狀態、輸入框清空後輸入英文和中文、輸入法組字時值不變且確定後才寫入。nsh 在 Windows 上不能模擬組字，真正的注音／倉頡輸入沒有實測。
- 實際執行 release 版，用 `PrintWindow` 在跨分鐘前後各截一次圖：時鐘從 16:04 自動變成 16:05，等待的 11 秒內 CPU 用量是 0 ms。
- 開窗時間和記憶體各量 3 次。
- 注意：專案放在很深的暫存路徑時，`nsh test` 產生的檔案路徑會超過 260 字元，link.exe 會出現 LNK1104 錯誤。把 `CARGO_TARGET_DIR` 設到短一點的路徑就能解決。

## 2026-12-02　歌詞模組的影片背景：擷取播放器視窗，只在擷取期間用 GPU 裝置

**做了什麼**：使用者希望面板上歌詞後面能看到正在播放的影片畫面（例如 Chrome 裡的 YouTube MV）。Ovelo 不用 webview，所以改成用 Windows.Graphics.Capture 擷取播放器的視窗：
- 核心只加了一個最小的介面 `Context::backdrop()`：每個模組區塊多一個空的底層 visual（在模組自己的 surface 下面、核心卡片上面），位置與圓角裁切由核心設定，只在面板上看得到時交給模組。沒有內容時不佔記憶體。擷取的程式全部在 `crates/lyrics/src/capture.rs`，核心不知道有擷取這件事。
- 擷取的每一格由系統執行緒池回呼，在 GPU 上複製到 composition swap chain 再 Present，不經 CPU、不碰主執行緒；Windows 11 24H2 以上用 `MinUpdateInterval` 限制每秒 30 格。
- 找視窗：用 SMTC 的 `SourceAppUserModelId` 對應行程的執行檔名（Chrome、MSEdge、Spotify.exe…），同一個行程有好幾個視窗時優先挑標題含曲名的。最小化或找不到就改用封面縮圖（WIC 解碼、裁成卡片比例）。
- 歌詞上面疊一層 60% 的面板底色遮罩，讓字看得清楚（原本 50%，遇到白色畫面對比只有約 3）。下一行歌詞在有背景時用主要文字的顏色，次要的灰色在亮的畫面上幾乎看不見。
- 預設關閉（`[module.lyrics] video = false`），設定視窗「模組選項」有開關。

**為什麼違背「繪圖裝置用 WARP」的預設**：Windows.Graphics.Capture 的畫面是 GPU 上的貼圖，用 WARP 等於每格都在 CPU 上複製整個視窗，違反效能第一的原則。所以**只在擷取期間**另外建一個 D3D11 硬體裝置，停止擷取時跟 frame pool、swap chain 一起釋放；核心的繪圖裝置仍然是 WARP，不受影響。

**什麼時候擷取**：設定開啟、面板看得到（展開或固定）、正在播放、找得到沒最小化的視窗，四個條件都成立才擷取。收合、全螢幕（核心送 `Hidden`）、暫停、換頁時立刻停止並釋放。

**驗證**（release 版、`video = true`、歌詞在第二個模式）：

| 狀態 | Private WS | CPU |
|---|---|---|
| 啟動後收合、從沒展開 | 15.3 MB | 0–15.6 ms / 30 秒 |
| 用快捷鍵固定展開 | 17.9 MB | 0 ms / 20 秒 |
| 收合後 | 18.0 MB | 0 ms / 30 秒 |
| 再展開、再收合 | 18.7–18.8 MB | 0 ms / 30 秒 |

- 收合時 CPU 仍為 0，執行緒數回到原本的數量，沒有留下擷取的執行緒。展開後多出的約 3 MB 是面板各模組的 surface 與字型快取，沒開影片背景時也一樣。
- **待實測**：自動量測時，快捷鍵展開的是第一個模式（歌詞在第二個模式），而且當下沒有影片在播放，所以這次沒有真的擷取到畫面。「擷取中」的記憶體、CPU 與 GPU 用量，以及停止後是否回到上表的數字，要在使用者實際播放 YouTube 時補量，再更新這一節。

### 實測後的問題（2026-12-03）

- 擷取的是整個 Chrome 視窗，影片只占其中一塊，周圍是網頁；字幕常被裁掉。
- Chrome 視窗被其他視窗完全擋住時，Chrome 自己停止更新畫面（擷取到的是黑的）；最小化時 Windows 不畫視窗，擷取不到。使用者要的是「做別的事時也能看到」，這條路做不到。
- 底層 visual 原本只有模組大小；卡片等高後，改成鋪滿整張卡片（`Gfx::place_backdrop`）。影片縮放放在子 visual 上，因為 visual 的 transform 也會套到它的 clip。

## 2026-12-03　WebView2 試做：不放在歌詞模組，改成獨立的影片播放模組

使用者想要的不是「歌詞背景」，而是工作時能在膠囊裡直接看直播、追劇、看 MV。為此在歌詞模組裡試做了 WebView2（composition hosting 畫進卡片底層 visual），結論：

- **跟 Chrome 同步這條路走不通**：SMTC 沒有網址；用曲名搜尋 YouTube 常找錯（重新上傳的字幕版），劇集常不在 YouTube；讀網址列只拿得到目前顯示的分頁；用 Chrome 擴充功能（native messaging → `ovelo-cli` → 本機 API `send`）能拿到正在出聲音的分頁網址，但播放器框架常檢查來源頁、卡片太小時網站切成手機版，每個網站都要個別處理，還要多播一份影片。
- **決定**：歌詞模組只留 LRCLIB 歌詞與「擷取播放器視窗」背景，WebView2、擴充功能、native host 全部拿掉，`Backdrop` 不再帶 `hwnd`。
- 改成另開「影片播放模組」：Ovelo 自己就是播放器（只播一份、有聲音、卡片可操作），影片來源由使用者送進來（擴充功能「在 Ovelo 播放」、`ovelo-cli play <網址>`）。這需要改 CLAUDE.md「禁止 webview」與核心介面（輸入轉送、大卡片），在那個 session 與主 session 討論。
- 試做程式（`webview.rs`、擴充功能、native host diff）保存在 side-session 筆記資料夾的 `video-prototype/`，不進 repo。

## 2026-12-22　剪貼簿歷史模組（`crates/clipboard`）

**做了什麼**：核心在有模組要（`Module::watches_clipboard`）時才 `AddClipboardFormatListener`，收到 `WM_CLIPBOARDUPDATE` 就送 `Event::ClipboardChanged`；讀、寫、加密、存檔都在模組的一條背景執行緒（平常停在 `recv()`）。第一版只記文字：最近 30 則，另外最多釘選 10 則（釘選的不會被擠掉，所以要有自己的上限），單則最多 64 KB。內容最多約 40 × 64 KB = 2.5 MB。

**太長的整則不記錄，不截斷**：截斷後再貼上會少一段而使用者不知道，比沒記錄更糟。

**敏感內容**：打開剪貼簿後先看格式，再決定要不要碰內容。有 `ExcludeClipboardContentFromMonitorProcessing`、`Clipboard Viewer Ignore`，或 `CanIncludeInClipboardHistory` 為 0（或讀不到值）就略過。裝內容的型別不實作 `Debug`，避免不小心印進 log。

**自己寫回的不重複記錄**：寫回時多放一個自己的格式 `Ovelo Clipboard History`，看到就略過。比「記住序號」可靠，沒有先後順序的問題。

**打開剪貼簿一定要帶視窗**：`OpenClipboard(NULL)` 遇到對方也是用 NULL 打開時會「成功」，接著 `CloseClipboard` 把對方的關掉（實測）。讀取改用一個 message-only 視窗。寫入用另一個暫時的視窗、做完就銷毀：`EmptyClipboard` 後它會變成擁有者，別人清空剪貼簿時會同步送訊息給擁有者，而這條執行緒平常不處理訊息，留著會卡住對方。

**存到磁碟**：`persist` 預設關。開啟時用 DPAPI（`CryptProtectData`，綁 Windows 帳號）加密寫到 `%APPDATA%\Ovelo\clipboard.dat`，先寫暫存檔再換名；關閉時（含啟動時發現是關的）刪除檔案。同一個帳號執行的其他程式仍然解得開，防的是別的帳號和拿走硬碟的人。
存檔暫時讀不到（被別的程式鎖住）時先不存，下次清單改變再讀一次，免得蓋掉舊紀錄；解不開的存檔（例如換了電腦）改名成 `clipboard.bad` 留著，關閉 `persist` 時一起刪除。

**驗證**：
- 單元測試：去重、30 則上限、釘選上限、清除保留釘選、大小上限、敏感格式判斷、存檔格式、DPAPI 來回。
- `cargo run -p ovelo-clipboard --example clipprobe`：在另一個 window station（有自己的剪貼簿）測試，不碰使用者的剪貼簿。一般文字記錄、四種標記的判斷、寫回後不重複記錄都正確；剪貼簿被占用時試 8 次、424 ms 後放棄，對方的不受影響；改 8 次收到 8 次通知。
- 還沒做：在執行中的 Ovelo 上操作、閒置記憶體與 CPU 量測。

## 2026-12-23　C 執行階段連結進執行檔（`crt-static`）

**問題**：Rust 的 MSVC 版預設動態連結 `vcruntime140.dll`。它不是 Windows 內建的，要裝過 Visual C++ 可轉散發套件才有；開發機一定有，所以看不出來。沒有它的電腦解壓縮後打不開 Ovelo，和「不需要安裝」的說明不符。

**做法**：`.cargo/config.toml` 對 `x86_64-pc-windows-msvc` 加 `target-feature=+crt-static`。`scripts/package.ps1` 打包前檢查三個執行檔都沒有用到 `vcruntime140.dll`。

**代價**（同一台電腦、同一份設定交替各量兩次，簡化量法，不是 `measure.ps1`）：

| | 原本 | 連結進去 |
|---|---|---|
| `ovelo.exe` | 2,010,112 位元組 | 2,118,144 位元組（+5.4%） |
| 啟動到膠囊出現 | 261、326 ms | 280、187 ms |
| 閒置 20 秒 CPU | 0、0 ms | 0、0 ms |
| 收合時 Private Working Set | 5.48、4.96 MB | 5.67、5.62 MB |
| 開過面板後 | 7.08、6.88 MB | 7.23、7.05 MB |

## 2026-12-22　檔案置物架（`crates/shelf`）與檔案拖放

**分工**：OLE 介面在 `app/src/dragdrop.rs`，流程在 `app/src/drag.rs`，模組只看到 `accepts_files`、`drag_files`、`Event::FilesHover`／`FilesDropped`、`Context::take_dropped_files`。沒有模組要檔案時不 `OleInitialize`、不 `RegisterDragDrop`。

- **不會移走原檔**：拖進來只回報「連結」或「複製」，從不回報搬移（回報搬移時來源會刪掉原檔）；只允許搬移的來源不接受。拖出去只提供複製與連結。模組裡沒有任何刪除、搬移檔案的程式碼。
- **拖出的資料**用 `SHCreateDataObject` 建空的資料物件再放 `CF_HDROP`，只有路徑字串：不必自己實作 `IDataObject`，也不用 Shell 解析路徑（網路路徑會卡住主執行緒）。
- **重入**：主執行緒初始化 OLE 後，`DoDragDrop` 會自己跑訊息迴圈並重新進到 `wndproc`，所以呼叫時不能持有 `&mut App`。拖進來的通知一律用 `SendMessage` 經過 `wndproc`，並且等對來源的 COM 呼叫做完才送。
- **展開**：拖到膠囊上停留 `hover_delay_ms` 才展開（路過不打擾），沒有置物架的模式會先切過去。還沒展開就放下也會收，用即時活動告知。拖曳期間收不到滑鼠進出訊息，結束後 `settle_mouse` 依游標位置補上。
- **原檔狀態**：放下時與面板展開時在背景檢查，本機的先回報，網路的逐一回報。整份檢查沒做完前不重複開，卡住的網路路徑不會累積執行緒。只有錯誤碼 2、3 顯示「原檔不存在」，其他（沒有權限、網路離線）顯示「目前無法存取」。
- **新的依賴**：`app` 直接依賴 `windows-core`（`#[implement]` 展開後需要；`windows` 本來就依賴它）。

**限制**：清單只在記憶體，結束就清空；只收真正的檔案（`CF_HDROP`），Outlook 附件、瀏覽器圖片這類虛擬檔案不收；拖曳時不顯示來源的縮圖；副螢幕儀表板上不能拖進拖出；以系統管理員執行的程式因為 Windows 的權限隔離，不能和 Ovelo 互相拖放。

**驗證**：單元測試在和膠囊相同樣式的隱藏視窗上實際註冊，直接呼叫 `IDropTarget` 走完進入、放下、離開，檢查效果與路徑。曾想在看不見的桌面上跑真正的 `DoDragDrop`，但它在非作用中的桌面拿不到游標（`GetCursorPos` 被拒絕）會一直空轉，所以**用滑鼠拖曳的整個過程待使用者實測**。

## 2026-12-22　「回到剛才」模組（`crates/resume`）與可以點的即時活動

**為什麼做**：工作被打斷後，常常忘了原本在做什麼。Iqbal 與 Horvitz 的實地研究（CHI 2007，[Disruption and Recovery of Computing Tasks](https://www.microsoft.com/en-us/research/publication/disruption-recovery-computing-tasks-field-study-analysis-directions/)）就是在看人怎麼中斷與恢復電腦上的工作。12-22 看過岛仔、Fuyu、Atoll 的說明，也搜尋過 Windows 上的工具，沒有找到同樣的功能（只代表沒找到）。

**什麼時候提醒**：只在自然的空檔，也就是剛關掉一個視窗，或鎖定 3 分鐘以上回來。切換視窗的當下不提醒，不然會一直吵。而且要同時符合：
- 主要在做的事（一小時內看過的視窗裡，累計最久的那個）不在眼前；
- 它累計看了 5 分鐘以上、已經離開 3 分鐘以上；
- 它比剛關掉的視窗看得久（否則關掉的才是正事，而且做完了）。**關掉的是通話或會議時不看這一條**，離開的時間也從一小時放寬到四小時，否則做 30 分鐘文件、開 60 分鐘會議，回來反而不會提醒；
- 這次離開還沒提醒過。

**怎麼知道**：一條背景執行緒聽 `EVENT_SYSTEM_FOREGROUND` 與 `WM_WTSSESSION_CHANGE`，平常停在 `GetMessageW`。切換時會閃過工作列、Alt+Tab，所以事件後用一次性計時器等 300 ms 再看最前面是誰。視窗代號會被重複使用，所以和行程編號一起比對。解鎖的通知可能比原本的視窗回到最前面早到，所以解鎖後等 2 秒才判斷。沒有偵測「沒鎖定但人不在」：那需要輪詢或依賴螢幕關閉的設定。所以一次連續開在最前面最多只算 2 小時，整晚沒關的視窗才不會一直被當成主要的事。

**怎麼知道是通話**：視窗關掉時，看它的程式兩分鐘內有沒有用過麥克風。Windows 把使用時間記在登錄檔（和隱私指示模組看的是同一份），只在關掉的那一刻讀一次，不監看，也不碰麥克風。比對的是安裝資料夾而不是執行檔，因為通話可能由同一個資料夾裡的另一個執行檔負責；市集程式比套件名稱。沒有開過麥克風的會議（只聽）認不出來，照一般視窗處理。

**`Context::show_action`**：原本滑鼠移到膠囊上 `hover_delay_ms`（120 ms）就展開面板，即時活動根本點不到。所以加一種可以點的，顯示期間不因為滑鼠移上去而展開。其他即時活動的行為不變。

**隱私**：只記標題與時間，放在記憶體；不寫檔、不寫 log、不連網。無痕視窗的標題也會列出來（系統沒有可靠的辦法分辨），不想要就不要放這個模組。

## 2026-12-25　收合膠囊可以顯示時間（`[capsule] clock`，預設關閉）

**之前沒做的理由**：每分鐘要喚醒一次，和「閒置 0 喚醒」衝突。

**現在的做法**：使用者同意做成選用、預設關閉。關閉時沒有計時器，和以前完全一樣。開啟時用一次性計時器排到下一個整分，只在分鐘改變時重畫膠囊；全螢幕藏起來時停掉，恢復時立刻更新。改時間、換時區、睡醒靠系統事件（`WM_TIMECHANGE`、`WM_POWERBROADCAST`）馬上更新，不用縮短間隔去檢查。

**顯示**：歌名優先，沒在播才是時間。12 小時制只寫「3:05」：最窄的膠囊加四個模式點點放不下「下午 3:05」，實機看到的是「下午…」。旁邊有很長的標記而放不下時整個不畫，因為切成「15…」會看錯。

**驗證**：閒置 60 秒的 CPU 時間，開和關都是 0 ms（量測精度約 16 ms）；執行緒切換次數關 20、開 27；閒置記憶體 5.1 MB → 5.4 MB。

## 2026-12-25　清單撐滿卡片，多顯示幾列（`Module::set_height`、`ListView`）

**為什麼做**：同一列的卡片等高，但清單只照設定檔的列數畫。旁邊的模組比較高時，備忘錄下面空著一大塊，內容卻要捲動才看得到。

**做法**：通知列、備忘錄、剪貼簿、置物架、回到剛才、Outlook 會議改用 `fill_card()`，列數由實際高度決定，設定檔的 `rows` 變成「至少幾列」，也只有它決定模組自己要多高，所以面板不會因此變大。

**為什麼不是排版時告訴模組一次**：同一個模組可能同時在面板和副螢幕儀表板上，兩邊高度不同（儀表板沒有等高卡片）。只記最後一次的話，點儀表板會對到面板的列數。所以核心在畫、點擊、滾輪、提示、拖曳之前都告訴模組這次是哪一個高度；模組只記下數字，沒有配置記憶體。捲動位置只存一份，用的時候才收進範圍，畫比較高的一邊不會改到另一邊。

**驗證**：備忘錄設 2 列、旁邊的剪貼簿 7 列：面板顯示 7 列，點第 7 列打勾的是第 7 項，捲到底後第 1 列是第 6 項；同時開儀表板時，儀表板仍是 2 列。

## 2026-12-25　淺色主題（亮白、米白），強調色自動調暗

**做了什麼**：設定視窗的主題多兩個淺色的。和深色主題一樣只是寫入五個顏色，沒有新的設定值；設定視窗的標題列也跟著變淺。

**強調色為什麼要處理**：8 個強調色都是照深色底挑的亮色。預設的綠色放在白卡片上對比只有約 1.9，圖釘、「清除」、狀態燈會看不清楚。

**做法**：`Theme::readable` 在淺色主題時，把強調色、警示色、模式顏色依比例調暗，直到和底色、卡片的對比都有 4.5（小字的標準）。設定檔裡的顏色不變，換回深色主題就是原本的顏色；深色主題完全不調整。只在建立 brush 時算一次，不在每次繪製時算。

**沒有做**：為淺色主題另外挑一組強調色（使用者要選兩次、設定檔多一組值）；跟著 Windows 的深淺色自動切換（之後有需要再做）。

**驗證**：測試檢查 6 個主題 × 8 個強調色與警示色，對比都在 4.5 以上，深色主題不變。

## 2026-12-25　設定視窗完整鍵盤操作（`view/focus.rs`）

**做了什麼**：Tab 在控制項之間移動，Enter／空白鍵等於點一下，← → 調整數值，焦點會自動捲進畫面。只有拖曳才能做的事也有鍵盤按法：模組清單按 Enter 加入或移出選取的模式，小膠囊上 Ctrl+← → 排序、Delete 移除；焦點停在上面時，畫面最下面會寫出按法。

**同一組只停一次 Tab**：8 個色票、6 個主題、18 個左右的模組，一個一個停要按幾十次。組內改用方向鍵，Tab 進來時停在目前選取的那個。

**按下去就是點擊**：Enter 直接呼叫原本的 `click`，座標用控制項的中心，沒有第二套操作程式，之後新增控制項也不會兩邊不一致。焦點用「是什麼」記住，不用編號，刪掉或新增東西後才不會跳走。

**焦點框只在用鍵盤時出現**，滑鼠一點就收起，平常的畫面不變。

**順便修正**：「瀏海」頁捲動後，被標題蓋住、看不到的控制項還是點得到，現在和「模組選項」頁一樣不接受。

**驗證**：測試走過每一頁、兩種視窗大小，確認鍵盤到得了每個控制項，而且都在看得到的範圍裡；卡片頁新增一種控制項時，沒在 `card_spots` 補上鍵盤操作就編譯不過。
