# 本機 API

讓其他程式（腳本、建置工具、Claude Code hooks…）叫執行中的 Ovelo 顯示通知。

## 最簡單的用法：ovelo-cli

日常版安裝在 `D:\Apps\Ovelo\`（`scripts/install-local.ps1` 的預設位置），裡面有 `ovelo-cli.exe`：

```powershell
ovelo-cli notify "Claude 任務完成"
ovelo-cli notify "建置失敗：3 個錯誤" --danger --ms 5000
ovelo-cli ping
ovelo-cli lazy "影片標題"     # 偷懶模式：在膠囊顯示正在播放這部影片的視窗
```

| 選項 | 說明 |
|---|---|
| `--danger` | 紅點（警告），預設是強調色 |
| `--ms <n>` | 顯示多久，500 到 30000 毫秒，預設 3000 |

**結束代碼**：`0` 成功、`1` 參數或請求錯誤（錯誤訊息印在 stderr）、`2` Ovelo 沒有在執行。

- 文字有空白時要用引號包起來；超過 200 個字會被截斷，膠囊只顯示一行，建議 20 個中文字以內。
- 全螢幕期間送出的通知不會打擾你，會在離開全螢幕時整合成一則摘要。
- 為什麼不是 `ovelo.exe notify`：`ovelo.exe` 是視窗程式，PowerShell 不會等它結束，也看不到錯誤訊息。

## 協定（給想直接串接的程式）

- **管道**：`\\.\pipe\ovelo-<工作階段編號>`（`ProcessIdToSessionId` 取得），訊息模式（message mode）。
- **安全性**：只接受本機連線；使用預設安全性，只有同一個使用者能寫入。
- **一次連線一則請求**：連上 → 寫入請求 → 讀回應 → 關閉。請求與回應最長 4 KB，UTF-8。
- **請求格式**：TOML（和設定檔同一個解析器）。

```toml
cmd = "notify"
text = "Claude 任務完成"
color = "accent"        # 或 "danger"，可省略
duration_ms = 3000      # 500 到 30000，可省略
```

```toml
cmd = "ping"
```

```toml
# 把資料交給指定模組（Module::receive），模組只讀自己認得的欄位
cmd = "send"
module = "claude"
five_hour_pct = 23.5
five_hour_resets_at = 1738425600
```

```toml
# 偷懶模式（子母畫面）：找出標題包含 title 的視窗，在膠囊裡即時顯示它的畫面
cmd = "lazy"
title = "影片標題"
```

`lazy` 找不到可見、未縮到最小的視窗，或來源是已知有 DRM 的網站時，膠囊會顯示錯誤（仍回 `ok`）。

`send` 的欄位值只能是字串、整數、小數、true/false。模組沒有啟用時，資料會被直接忽略（仍回 `ok`）。

- **回應**：成功是 `ok`（`ping` 會回 `ok Ovelo <版本>`）；失敗是 `error: <繁體中文原因>`。
- 同時有多個客戶端時，後來的會收到 `ERROR_PIPE_BUSY`，用 `WaitNamedPipeW` 等待後重試即可（`ovelo-cli` 已處理）。

## 單一執行個體

Ovelo 啟動時用 `FILE_FLAG_FIRST_PIPE_INSTANCE` 建立管道；已經有 Ovelo 在執行時建立會失敗，新開的那個會直接結束。
所以不會出現兩顆膠囊。開發測試時要先停掉日常版（`scripts/measure.ps1` 會自動處理並在測完後開回來）。
