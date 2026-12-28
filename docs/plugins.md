# 外掛區塊（widget）

用任何語言寫的程式都能在 Ovelo 面板上放一個自己的區塊，不用改 Ovelo、不用寫 Rust。
外掛在獨立行程執行：當掉、卡住、狂印都不會拖慢膠囊（CLAUDE.md 第 2 節第 5 條）。

## 一分鐘上手

1. 在 `%APPDATA%\Ovelo\config.toml` 加一個區段，名稱是 `module.widget-<名稱>`（小寫英文、數字、`-`）：

   ```toml
   [module.widget-sysinfo]
   title = "系統"
   icon = "\uE7F4"                                   # Segoe Fluent Icons 的字元，可省略
   command = "pythonw D:\\Ovelo\\scripts\\plugins\\sysinfo.py"
   ```

2. 在設定視窗的「模式」頁把 `widget-sysinfo` 拖進某個模式（或直接在 `[page.xxx] modules` 寫 `"widget-sysinfo"`）。

範例外掛 `scripts/plugins/sysinfo.py` 顯示 CPU／記憶體使用率，只用 Python 標準函式庫。

## 設定欄位

| 欄位 | 說明 |
|---|---|
| `title` | 標題（外掛沒送 `title` 時顯示這個） |
| `icon` | 左邊的圖示，Segoe Fluent Icons 字元，例如 `"\uE753"`（雲） |
| `command` | Ovelo 啟動時執行的程式，工作目錄是 `%APPDATA%\Ovelo`。可省略（只用 `ovelo-cli widget` 更新） |
| `on_click` | 點區塊時開啟的程式、檔案或網址，例如 `"https://www.cwa.gov.tw"` |
| `width` | 區塊寬度（DIP），160～480，預設 240 |
| `badge` | 外掛送的 `badge` 要不要顯示在收合膠囊右側，預設 true |

改 `command` 會重新啟動外掛；其他欄位即時套用。

## 外掛 → Ovelo：每行一個 JSON 物件

外掛寫到**標準輸出**，一行一則更新。只寫要改的欄位，沒寫的維持原樣：

```json
{"title": "台北", "text": "23°C", "sub": "晴・降雨 10%", "value": 0.1}
```

| 欄位 | 型別 | 說明 |
|---|---|---|
| `title` | 字串 | 小標題 |
| `text` | 字串 | 大字（主要內容） |
| `sub` | 字串 | 下面一行說明 |
| `value` | 數字或 null | 0～1 的進度條；`null` 或負數＝不顯示 |
| `danger` | true/false | 用警示色（紅）畫圖示與進度條 |
| `color` | `"accent"`／`"danger"` | 同上的另一種寫法 |
| `badge` | 字串 | 收合膠囊右側的小標記（最多 4 個中文字），`""` 清掉 |
| `notify` | 字串 | 用即時活動提醒一句話（每個外掛最快 3 秒一則，多的丟掉） |

- 編碼用 UTF-8，不是的話會照系統的編碼（繁體中文 Windows 是 Big5）讀；每行最多 4 KB，每個欄位最多 120 個字。不是 JSON 物件的行直接略過（可以拿來印除錯訊息，但最好別印）。
- **Python 建議先設編碼**：`sys.stdout.reconfigure(encoding="utf-8")`。Python 輸出到 pipe 時預設用系統的編碼，遇到 Big5 沒有的字（表情符號、簡體字）會出錯結束，畫面顯示「外掛已結束（代碼 1）」。
- **記得 flush**：Python 用 `print(..., flush=True)` 或 `python -u`；Node 的 `console.log` 本來就會送出。
- 外掛一次印很多行時，Ovelo 只取合併後的最新狀態，而且只在面板展開時才重畫。每 0.1 秒最多讀 8 KB，超過時外掛會停在輸出那一行，等 Ovelo 讀完才繼續。

## Ovelo → 外掛：事件寫到標準輸入

每行一個 JSON：

| 事件 | 什麼時候 |
|---|---|
| `{"event":"shown"}` | 面板展開、這個區塊看得到 |
| `{"event":"hidden"}` | 面板收合 |
| `{"event":"click","x":12,"y":40,"w":240,"h":84}` | 點了區塊（座標是區塊內的 DIP） |
| `{"event":"wheel","notches":1.0}` | 在區塊上滾滾輪（往上為正） |

**請照著效能原則寫**：收到 `hidden` 之後就停止量測與輸出，收到 `shown` 再開始。範例外掛就是這樣做的，收合時 0 CPU。
需要在收合時也提醒的（例如股價到價、建置完成），才在背景繼續，用 `notify`／`badge` 告訴使用者。

標準輸入關閉代表 Ovelo 要你結束。就算外掛不理會，Ovelo 也會把它放在 Job object 裡，Ovelo 結束時系統會連同子行程一起關掉，不會留下孤兒行程。

外掛自己結束時，區塊會顯示「外掛已結束（代碼 N）」，點一下重新啟動；它在膠囊上的標記會收掉。Ovelo 不會自動一直重啟壞掉的外掛。

## 不常駐的外掛：ovelo-cli widget

偶爾才更新的資料（排程工作、建置腳本、Home Assistant 自動化…）不必一直開著程式，直接用指令列：

```powershell
ovelo-cli widget build --title "建置" --text "通過" --sub "3 分 12 秒"
ovelo-cli widget build --text "失敗：3 個錯誤" --danger --notify "建置失敗"
ovelo-cli widget backup --value 0.42 --sub "備份中 42%"
```

選項：`--title`、`--text`、`--sub`、`--value <0~1>`、`--badge`、`--notify`、`--danger`。
`--danger` 只對這一次的內容有效：下次送新的 `--text` 時沒加 `--danger`，就回到一般顏色；只更新 `--value`、`--sub` 等欄位時顏色不變。
設定檔只要有 `[module.widget-build]`（可以是空的）並放進某個模式就會顯示。

直接串 named pipe 的程式送 `cmd = "send"`、`module = "widget-<名稱>"`，欄位同上（見 [local-api.md](local-api.md)）。
