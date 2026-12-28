<div align="center">

# Ovelo

**Windows 10/11 的頂端動態膠囊**

極輕量、事件驅動，為重度使用者與 AI 工作流程而生。

*A lightweight Dynamic Island–style notch for Windows 10/11, written in Rust.*

[![最新版本](https://img.shields.io/github/v/release/doraeyi/Ovelo?label=%E4%B8%8B%E8%BC%89)](https://github.com/doraeyi/Ovelo/releases/latest)
![Windows 10/11](https://img.shields.io/badge/Windows-10%20%7C%2011-0078D4)
![Rust](https://img.shields.io/badge/Rust-DirectComposition-B7410E)
[![MIT](https://img.shields.io/github/license/doraeyi/Ovelo)](LICENSE)

[官方網站](https://doraeyi.github.io/Ovelo/zh/) · [下載最新版](https://github.com/doraeyi/Ovelo/releases/latest) · [使用說明](#使用方式) · [Claude Code 整合](docs/claude-code.md) · [開發](#從原始碼編譯) · [English](#english)

</div>

---

Ovelo 在螢幕上方放一顆小膠囊，平常安靜地待著，有事情時往兩側拉長一行重點（換歌、Claude 跑完、會議快開始），滑鼠移上去或按快捷鍵就展開成完整面板。名字取自 **Over**（在上方）＋ **Velo**（速度）。

<p align="center">
  <img src="docs/images/capsule.png" alt="收合時的膠囊：模式點點與正在播放的歌" width="220"><br>
  <sub>收合：平常只是一顆小膠囊</sub>
</p>

<p align="center">
  <img src="docs/images/panel.png" alt="展開的面板：時鐘、音樂、倒數計時器、鬧鐘" width="900"><br>
  <sub>展開：時鐘、音樂、倒數計時器、鬧鐘</sub>
</p>

<p align="center">
  <img src="docs/images/settings.png" alt="設定視窗的模式頁：把模組拖進模式" width="720"><br>
  <sub>設定視窗：拖曳模組安排每個模式</sub>
</p>

## 特色

- **幾乎不佔資源**：閒置約 10 MB 記憶體、0% CPU（不輪詢，全部靠系統事件喚醒），執行檔約 2 MB。
- **快**：約 0.1 秒出現；展開／收合動畫交給 Windows 的合成器（DWM）用 GPU 跑，不掉幀。
- **不打擾**：全螢幕（看影片、簡報、遊戲）時自動隱藏，期間的通知等你離開全螢幕再整合成一則摘要。Windows 關掉「動畫效果」時，Ovelo 也不播動畫。
- **原生**：Rust + Direct2D + DirectComposition，不用網頁引擎、不用 GUI 框架。

想知道和岛仔、Fuyu、Atoll 差在哪，看[和其他 Windows 動態島比較](docs/comparison.md)。

## 模組

在設定視窗點一下模組（或拖曳）放進「模式」，每個模式最多 4 個區塊，可以有多個模式用點點切換。

| 模組 | 功能 |
|---|---|
| 時鐘 | 時間與日期；也可以選擇在收合的膠囊上顯示時間（預設關閉） |
| 音樂 | 任何支援系統媒體控制的播放器（Spotify、瀏覽器、YouTube Music…）的封面、曲名、進度與播放控制 |
| 歌詞 | 正在播放的歌曲的同步歌詞（目前行與下一行），歌詞來自 [LRCLIB](https://lrclib.net)；預設不啟用，啟用後才會連網 |
| Claude 用量 | Claude Code 的 5 小時與每週用量，接近上限時提醒；Claude 完成或需要你回應時跳通知 |
| 通知列 | 像手機的通知中心，列出 Outlook、Teams、LINE、瀏覽器等程式的通知 |
| Outlook 會議 | 今天接下來的會議與倒數（傳統版 Outlook） |
| 備忘錄 | 簡單的待辦清單，存成純文字檔，用記事本也能改 |
| 剪貼簿歷史 | 最近複製的 30 則文字，點一下再複製，可以釘選；密碼管理員的內容不記錄，預設只放在記憶體 |
| 檔案置物架 | 把檔案拖到膠囊上暫存，之後拖到其他程式或點一下開啟；只記住位置，不動原檔 |
| 回到剛才 | 關掉會議或通話的視窗後，膠囊提醒「回到 報告.docx・12 分鐘前」，點一下就回到原本的視窗；鎖定 3 分鐘以上再回來也會提醒。平常切換視窗不會出聲 |
| 倒數計時器 | 自訂時長、±1 分鐘、時間到提示音 |
| 鬧鐘 | 多組鬧鐘，膠囊收合時也會響 |
| 藍牙裝置 | 已配對裝置的連線狀態與電量，AirPods 左右耳與充電盒電量 |
| 程式切換 | 列出開著的視窗，點一下切過去（適合自動隱藏工作列的人） |
| 輸入法 | 中／英輸入狀態指示 |
| 隱私指示燈 | 麥克風、鏡頭使用中提示，點一下麥克風靜音 |
| 外掛區塊 | 讓你自己的腳本或程式在膠囊上顯示內容（見 [docs/plugins.md](docs/plugins.md)） |

另外支援**副螢幕儀表板**：把一個模式放大鋪滿另一個螢幕（例如 2560×720 的長條螢幕），支援觸控。

## 安裝

**系統需求**：Windows 10 或 11（64 位元）。

1. 到 [Releases](https://github.com/doraeyi/Ovelo/releases/latest) 下載 `Ovelo-v<版本>.zip`。
2. 解壓縮到固定的位置，例如 `D:\Apps\Ovelo`。資料夾裡的三個 `.exe` 要放在一起，不要拆開。
3. 執行 `ovelo.exe`，螢幕上方就會出現膠囊。

> **第一次執行出現「Windows 已保護您的電腦」？**
> Ovelo 目前沒有程式碼簽章，Windows 會先擋下來。按「其他資訊」→「仍要執行」即可，之後不會再問。

**更新**：在系統匣的 Ovelo 圖示按右鍵結束，用新版的檔案覆蓋舊的，再執行 `ovelo.exe`。設定會保留。

**移除**：在設定裡關掉開機自動啟動（連接過 Claude Code 的話先按「中斷連接」），結束 Ovelo 後刪掉資料夾。設定檔在 `%APPDATA%\Ovelo`，可以一起刪掉。

## 使用方式

| 操作 | 方式 |
|---|---|
| 展開面板 | 滑鼠移到膠囊上，或按 `Ctrl+Alt+O`（再按一次收合） |
| 開啟設定 | 系統匣圖示按右鍵 →「設定…」，或面板上的齒輪 |
| 切換模式 | 點膠囊左邊的點點，一個點是一個模式 |
| 結束 | 系統匣圖示按右鍵 →「結束 Ovelo」 |

設定視窗可以調整：模式與模組排列（有即時預覽）、各模組選項、膠囊寬度與位置、深色或淺色主題與強調色、全螢幕時是否隱藏、快捷鍵、開機自動啟動。所有設定存在 `%APPDATA%\Ovelo\config.toml`，也可以直接用文字編輯器改，存檔後立即套用。

設定視窗可以只用鍵盤：`Tab`／`Shift+Tab` 換控制項、方向鍵在同一組裡移動或調整數值、`Enter`／空白鍵等於點一下。在模組清單按 `Enter` 把模組加入或移出選取的模式，在模式的小膠囊上按 `Ctrl+←`／`→` 排序、`Delete` 移除。

### 連接 Claude Code

設定 → 模組選項 →「Claude 用量」卡片最下面按 **連接**。之後 Claude Code 完成工作或需要你回應時，膠囊會跳出提醒，並顯示用量。

Ovelo 會修改 `%USERPROFILE%\.claude\settings.json`，修改前先備份成 `settings.json.ovelo-backup`，你原本的 hook 與 status line 都會保留。按「中斷連接」只會拿掉 Ovelo 加的項目。手動設定方式見 [docs/claude-code.md](docs/claude-code.md)。

### 從指令列或腳本送通知

資料夾裡的 `ovelo-cli.exe` 可以讓任何腳本控制執行中的 Ovelo：

```powershell
ovelo-cli notify "建置完成"
ovelo-cli notify "測試失敗：3 個錯誤" --danger
ovelo-cli timer 25          # 倒數 25 分鐘
ovelo-cli memo "買牛奶"      # 加一項備忘
ovelo-cli widget build --text "通過" --sub "3 分 12 秒"
```

完整說明見 [docs/local-api.md](docs/local-api.md)。溝通只走本機的 named pipe，不開任何網路埠。

## 隱私

Ovelo 本身不連網、不蒐集任何資料，所有資料（設定、備忘錄、剪貼簿歷史）都留在你的電腦上。例外有兩個，都預設關閉：

- **歌詞模組**：把它加進面板後，展開面板時會把正在播放歌曲的歌手、歌名、專輯與長度送到 [LRCLIB](https://lrclib.net)（免費的公開歌詞資料庫）查同步歌詞。每首歌只查一次；沒加進面板就完全不連網。
- Claude 用量模組的「主動探測」選項：開啟後會在背景執行你電腦上的 `claude` 指令來讀取用量。

「回到剛才」模組只有放進模式時才會記錄看過的視窗：只記標題與時間，只放在記憶體，不寫檔也不上傳，結束 Ovelo 就消失。

剪貼簿歷史模組只有放進模式時才會監聽剪貼簿。密碼管理員等程式標示「不要記錄」的內容一律略過；歷史預設只放在記憶體，結束 Ovelo 就消失。在模組選項開啟「加密存到磁碟」後，才會用 Windows DPAPI 加密存在 `%APPDATA%\Ovelo\clipboard.dat`，關掉選項就刪除。

## 從原始碼編譯

需要 [Rust](https://rustup.rs/)（stable）與 Visual Studio Build Tools（含「使用 C++ 的桌面開發」）。

```powershell
git clone https://github.com/doraeyi/Ovelo.git
cd Ovelo
. ./scripts/dev-env.ps1     # 載入 MSVC 環境
cargo build --release       # 產出 target\release\ovelo.exe、ovelo-cli.exe、ovelo-settings.exe
```

| 文件 | 內容 |
|---|---|
| [CLAUDE.md](CLAUDE.md) | 開發規範與效能預算 |
| [docs/modules.md](docs/modules.md) | 寫一個新模組 |
| [docs/plugins.md](docs/plugins.md) | 外掛（獨立行程 + JSON） |
| [docs/local-api.md](docs/local-api.md) | 本機 API 與 `ovelo-cli` |
| [docs/decisions.md](docs/decisions.md) | 經過實測的技術決策 |
| [docs/perf-log.md](docs/perf-log.md) | 每次改動的效能紀錄 |
| [docs/roadmap.md](docs/roadmap.md) | 開發路線 |

**打包與發行**：`./scripts/package.ps1` 產出 `dist\Ovelo-v<版本>.zip`。推一個 `v*` tag（例如 `git tag v0.2.0; git push origin v0.2.0`），GitHub Actions 會自動編譯、打包並建立 Release。

## 授權

[MIT](LICENSE)

---

## English

**Ovelo** is a **Dynamic Island–style notch for Windows 10 and Windows 11**: a small capsule at the top of the screen that stays quiet, stretches out for live activities (song changes, Claude Code finished, meeting starting soon), and expands into a full panel on hover or with a global hotkey (`Ctrl+Alt+O`).

**Why Ovelo**

- **Tiny footprint** – about 10 MB of RAM and 0% CPU when idle (event-driven, no polling); the executable is about 2 MB.
- **Fast and smooth** – appears in about 0.1 s; expand/collapse animations run on the GPU through DirectComposition and DWM.
- **Stays out of the way** – hides automatically in full-screen apps, games and presentations, and summarizes notifications afterwards. No animations when Windows "Animation effects" is off.
- **Native** – Rust, Win32, Direct2D and DirectComposition. No Electron, no webview, no GUI framework.

**Modules**: clock · music / media controls for Spotify, YouTube Music and any SMTC player · synced lyrics from LRCLIB (opt-in, the only module that goes online) · Claude Code usage and completion alerts · notification center (Outlook, Teams, LINE, browsers) · Outlook meetings · to-do memo · clipboard history (text, pinning, skips password-manager content) · file shelf (drag files onto the capsule, drag them out later) · back to it (when a call window closes or you unlock, one click returns you to what you were working on) · countdown timer · alarms · Bluetooth battery levels including AirPods (left, right and case) · window switcher · input-method (IME) indicator · microphone / camera privacy indicator · custom widgets from your own scripts · second-screen dashboard.

**Install**: download `Ovelo-v<version>.zip` from [Releases](https://github.com/doraeyi/Ovelo/releases/latest), unzip it to a permanent folder (keep the three `.exe` files together) and run `ovelo.exe`. The binaries are not code-signed yet, so on first launch choose *More info → Run anyway* in the SmartScreen dialog.

**Scripting**: `ovelo-cli notify "Build finished"` shows a notification from any script; see [docs/local-api.md](docs/local-api.md). The UI and documentation are currently in Traditional Chinese.
