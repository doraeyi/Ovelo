# Claude Code 整合

讓 Ovelo 在 Claude Code 完成工作、需要你回應時提醒你，並在面板顯示 Claude 訂閱方案的用量。

## 功能

| 事件 | 膠囊顯示 |
|---|---|
| Claude 回應完成（`Stop`） | 綠點「Claude 完成・<專案名稱>」，顯示 8 秒 |
| 等你允許權限、回答問題（`Notification`：`permission_prompt`、`elicitation_dialog`、`elicitation_url_dialog`、`agent_needs_input`） | 紅點「Claude 需要你回應・<專案名稱>」，**一直停留到你把滑鼠移上去展開面板看過為止** |
| 5 小時用量達 80%、95%（每個重置週期各一次） | 紅點「Claude 5 小時用量已達 N%」 |

面板展開中收到通知時，會在面板頂端顯示彩色外框的標籤並閃兩下，不會只是一行容易漏看的小字。

展開面板時，`claude` 模組顯示 5 小時與每週用量條，以及 5 小時窗口的重置倒數。

**不通知的事件**：`idle_prompt`（完成後 60 秒沒動作的提醒，完成時已經通知過）、登入相關通知、
以及 `stop_hook_active` 為 true 的 `Stop`（Claude 是被其他 stop hook 要求繼續，不是真的完成）。

**限制**：用量只有 claude.ai Pro、Max、Ultra 訂閱才有；API 用戶看不到用量，但完成提醒照常運作。
用量只在 Claude Code 有回應時更新（網頁版、App 的使用量會反映在百分比裡，但要等 Claude Code 下次回應才看得到）。

## 設定

**最簡單的做法**：設定視窗（系統匣「設定…」）→「模組選項」→「Claude 用量」卡片最下面按「連接」。
Ovelo 會把下面第 2 步的 hook 與 status line 寫進 Claude Code 的 `settings.json`：
- 寫入前先備份成 `settings.json.ovelo-backup`；你原本的 hook 全部保留。
- 已經有別的 status line 就不動（狀態顯示「已連接提醒」：有完成提醒，但終端機版拿不到用量，可改開「主動查詢用量」）。
- 舊位置或格式寫錯的 Ovelo 項目會一併換成正確的；路徑用 `ovelo-settings.exe` 旁邊的 `ovelo-cli.exe`。
- 「中斷連接」只拿掉 Ovelo 加的項目。`settings.json` 不是合法 JSON 時不會修改。
- 遵守 `CLAUDE_CONFIG_DIR`（沒設定就是 `%USERPROFILE%\.claude`）。

下面是手動設定的方法。

### 1. Ovelo 設定檔

在 `%APPDATA%\Ovelo\config.toml` 把 `claude` 加進面板。設定檔裡有 `[page.<名稱>]`（用設定視窗安排過模式）時，
加進其中一個模式的 `modules`；這時 `[modules] enabled` 沒有作用：

```toml
[page.work]
modules = ["clock", "media", "claude"]
```

沒有任何 `[page.<名稱>]` 時，加進 `[modules]`：

```toml
[modules]
enabled = ["clock", "media", "claude"]
```

提醒的選項：

```toml
[module.claude]
alerts = true       # 用量達 80%、95% 時提醒
```

### 2. Claude Code 設定檔

`%USERPROFILE%\.claude\settings.json`。路徑以日常版安裝位置 `D:\Apps\Ovelo` 為例。
（開發機目前因防護軟體限制，暫時指向 `D:/Ovelo/target/release/ovelo-cli.exe`，見 `docs/decisions.md`。）

**桌面 App 的限制**：Claude 桌面 App 會執行 hooks（完成與需要回應的提醒正常），但實測**不會執行 status line**。
這時可以開啟「探測」：

```toml
[module.claude]
probe = true
```

Ovelo 會在你展開面板、或 Claude 剛回應完時，執行 `claude -p` 送一則極短的 Haiku 訊息讀取用量。
**每次約消耗 0.0014 美元的額度**，最多 10 分鐘一次，而且只在 5 小時週期進行中才查。
需要先在終端機執行一次 `claude /login`（桌面 App 的登入不會共用給終端機版）。詳細見 `docs/decisions.md`。

**Hooks**：在 `Stop` 與 `Notification` 加入下面這個 handler。已經有其他 hook 的話，加在同一個陣列裡，不要取代：

```json
{
  "type": "command",
  "command": "D:/Apps/Ovelo/ovelo-cli.exe",
  "args": ["hook"],
  "timeout": 5
}
```

用 exec 形式（`command` + `args`）直接執行 `.exe`，不經過 Git Bash 或 PowerShell，最快也最不容易出錯。

**Status line**：

```json
"statusLine": {
  "type": "command",
  "command": "D:/Apps/Ovelo/ovelo-cli.exe statusline"
}
```

路徑有空白時要加引號，在 JSON 裡寫成 `"\"D:/My Apps/Ovelo/ovelo-cli.exe\" statusline"`。
沒有安裝 Git Bash 時，Claude Code 改用 PowerShell 執行，引號前面還要加 `& `。

Claude Code 底部會顯示 `Opus · 5h 23% · 本週 41%`，同時把用量送給 Ovelo。

## 安全與相容性

- `ovelo-cli hook` 與 `ovelo-cli statusline` **一律以結束代碼 0 結束**：Ovelo 沒開、出錯都不會影響 Claude Code。
- 只透過本機 named pipe 傳給同一個使用者的 Ovelo，不連網。最後一次的結果（事件、專案資料夾名稱、用量文字）記在 `%LOCALAPPDATA%\Ovelo\last-hook.txt` 與 `last-statusline.txt`，每次覆寫，用來排查「為什麼沒反應」。
- stdin 接受 UTF-8（Claude Code 的格式），也接受 BOM 與 UTF-16（方便從 Windows PowerShell 手動測試）。

## 手動測試

```powershell
'{"hook_event_name":"Stop","cwd":"D:\\Workspace\\Ovelo"}' | D:\Apps\Ovelo\ovelo-cli.exe hook
'{"rate_limits":{"five_hour":{"used_percentage":23.5,"resets_at":1999999999}}}' | D:\Apps\Ovelo\ovelo-cli.exe statusline
```
