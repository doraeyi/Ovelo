# 本機 API

讓其他程式（腳本、建置工具、Claude Code hooks…）叫執行中的 Ovelo 顯示通知。

## 最簡單的用法：ovelo-cli

日常版安裝在 `D:\Apps\Ovelo\`（`scripts/install-local.ps1` 的預設位置），裡面有 `ovelo-cli.exe`：

```powershell
ovelo-cli notify "Claude 任務完成"
ovelo-cli notify "建置失敗：3 個錯誤" --danger --ms 5000
ovelo-cli ping
```

| 選項 | 說明 |
|---|---|
| `--danger` | 紅點（警告），預設是強調色 |
| `--ms <n>` | 顯示多久，500 到 30000 毫秒，預設 3000 |
| `--sticky` | 一直停留，直到你把滑鼠移到膠囊上展開面板看過為止 |

**結束代碼**：`0` 成功、`1` 參數或請求錯誤（錯誤訊息印在 stderr）、`2` Ovelo 沒有在執行。

- 文字有空白時要用引號包起來；超過 200 個字會被截斷，膠囊只顯示一行，建議 20 個中文字以內。
- 全螢幕期間送出的通知不會打擾你，會在離開全螢幕時整合成一則摘要。
- 有啟用通知列（`notifications` 模組）時，每則通知也會放進通知列清單，展開面板就看得到。
- 備忘錄：`ovelo-cli memo "買牛奶"` 直接加到 `%APPDATA%\Ovelo\memo.txt` 最後一行（不經過 Ovelo，沒在執行也能記）。
- 計時器：`ovelo-cli timer 25` 開始倒數 25 分鐘（1–600），`ovelo-cli timer stop` 停止；計時器模組要放在某個模式裡。
- 外掛區塊：`ovelo-cli widget build --text "通過" --sub "3 分 12 秒"` 更新 `widget-build` 區塊（選項 `--title`、`--text`、`--sub`、`--value 0~1`、`--badge`、`--notify`、`--danger`），見 [plugins.md](plugins.md)。
- 為什麼不是 `ovelo.exe notify`：`ovelo.exe` 是視窗程式，PowerShell 不會等它結束，也看不到錯誤訊息。

## 協定（給想直接串接的程式）

- **管道**：`\\.\pipe\ovelo-<工作階段編號>`（`ProcessIdToSessionId` 取得），訊息模式（message mode）。
- **安全性**：只接受本機連線；使用預設安全性，只有同一個使用者能寫入。
- **一次連線一則請求**：連上 → 寫入請求 → 讀回應 → 關閉。請求與回應最長 4 KB，UTF-8。
- **不能佔著不放**：一次只服務一個客戶端，連上後 0.8 秒內要送出請求、回應也要在 0.8 秒內讀走，逾時就斷線。先準備好內容再連線。
- **請求格式**：TOML（和設定檔同一個解析器）。

```toml
cmd = "notify"
text = "Claude 任務完成"
color = "accent"        # 或 "danger"，可省略
duration_ms = 3000      # 500 到 30000，或 0（停留到展開面板看過為止），可省略
```

```toml
cmd = "ping"
```

```toml
# 把資料交給指定模組（Module::receive），模組只讀自己認得的欄位
cmd = "send"
module = "claude"
five_hour_pct = 23.5
five_hour_resets_at = 1999999999   # Unix 秒；重置時間已經過去的用量會被忽略
```

`send` 的欄位值只能是字串、整數、小數、true/false。模組沒有放進任何模式時，資料會被忽略；回應仍是 `ok` 開頭，後面說明沒有作用。

- **回應**：成功是 `ok` 開頭，後面可能有說明（例如 `ping` 會回 `ok Ovelo <版本>`）；失敗是 `error: <繁體中文原因>`。
- 同時有多個客戶端時，後來的會收到 `ERROR_PIPE_BUSY`，用 `WaitNamedPipeW` 等待後重試即可（`ovelo-cli` 已處理）。

## 單一執行個體

Ovelo 啟動時用 `FILE_FLAG_FIRST_PIPE_INSTANCE` 建立管道；已經有 Ovelo 在執行時建立會失敗，新開的那個會請執行中的 Ovelo 顯示「Ovelo 已經在執行」，然後結束。
所以不會出現兩顆膠囊。開發測試時要先停掉日常版（`scripts/measure.ps1` 會自動處理並在測完後開回來）。
