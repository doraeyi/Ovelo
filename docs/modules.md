# 模組開發指南

Ovelo 的每個功能（時鐘、音樂、Claude 用量、RustDesk…）都是一個獨立的 crate，實作 `ovelo_api::Module`。
這份文件說明怎麼寫一個模組。範例請直接看 [`crates/clock`](../crates/clock/src/lib.rs)，它示範了所有規則。

## 一、建立模組

1. 建立 `crates/<名稱>/`，`Cargo.toml` 參考 `crates/clock/Cargo.toml`：
   - 依賴 `ovelo-api = { path = "../api" }`
   - 需要 Windows API 時依賴 `windows = { workspace = true, features = [...] }`，只開實際用到的 features
   - 加上 `[lints] workspace = true`
2. 在 `app/Cargo.toml` 加入依賴，在 [`app/src/modules.rs`](../app/src/modules.rs) 的 `AVAILABLE` 與 `create` 各加一行。
3. 在 [`app/src/config.rs`](../app/src/config.rs) 的預設設定檔（`DEFAULT_CONFIG`）加上 `[module.<id>]` 區段與說明。
4. **不准依賴其他模組。** 需要共用的東西，回主 session 討論是否放進 `ovelo-api`。

## 二、生命週期

```text
建立 → configure(設定) → Hidden（第一個事件）─┬─ Shown ─→ (Timer / Wake / Click …) ─→ Hidden ─┐
                                              └──────────────────── 重複 ────────────────────┘
設定檔修改時 → configure 再呼叫一次（模組狀態保留，不會重建）
```

**每個模組建立後一定會先收到一個事件**：啟動時是 `Hidden`；從設定檔新加入時，面板收著是 `Hidden`、開著是 `Shown`。
需要背景監聽的模組（例如音樂模組要在收合時也偵測換歌），在這第一個事件裡用 `cx.waker()` 啟動背景工作即可，不必等使用者展開面板。

| 事件 | 什麼時候 | 通常要做什麼 |
|---|---|---|
| `Shown` | 面板開始展開、模組變成可見 | 更新資料、`request_redraw()`、啟動計時器 |
| `Hidden` | 啟動時（第一個事件）、面板開始收合、有程式進入全螢幕 | 核心已停掉你的計時器；需要背景監聽的話在這裡啟動 |
| `Timer(id)` | 你設定的計時器到期（一次性） | 更新、重繪、需要的話再設下一次 |
| `Wake` | 你的背景執行緒呼叫了 `Waker::wake()` | 從 channel 取結果、重繪 |
| `Click { x, y }` | 在模組範圍內按左鍵 | 座標是模組內的 DIP |
| `Wheel { x, y, notches }` | 面板展開時，滑鼠在模組上滾動滾輪 | `notches` 往上為正，觸控板會有小數，自己累積到整格再捲。範例見 `crates/notifications` |
| `ClipboardChanged` | 系統剪貼簿變了，收合時也會送 | 只送給 `watches_clipboard()` 回傳 `true` 的模組；到背景執行緒讀內容。範例見 `crates/clipboard` |
| `FilesHover(bool)`、`FilesDropped` | 使用者拖著檔案停在膠囊上／離開、放下 | 只送給 `accepts_files()` 回傳 `true` 的模組；放下時用 `cx.take_dropped_files()` 取路徑。範例見 `crates/shelf` |
| `ActivityClicked` | 使用者點了你用 `cx.show_action` 顯示的即時活動 | 做那件事（這時系統允許切換前景視窗）。範例見 `crates/resume` |

`match event` 最後請留一條 `_ => {}`：之後新增事件時，不用的模組不必跟著改。

**檔案拖放**：`accepts_files()` 為 `true` 時核心才註冊 OLE 拖放；拖到收合的膠囊會自動展開到有這個模組的模式，拖曳期間面板不收合。
實作 `drag_files(x, y)` 回傳路徑，使用者就能從那個位置把檔案拖到其他程式（只提供複製與連結，不提供搬移）。

**副螢幕儀表板**（`[dashboard]`）上的模組一直算看得到：開啟儀表板時收到 `Shown`，之後收合面板不會收到 `Hidden`、計時器也不會被停掉，
`request_redraw()` 後儀表板那一份會馬上重畫（面板那一份等展開才畫）。所以 `Shown` 可能連續收到兩次（儀表板與面板），要能重複處理；
`draw` 也可能用比較大的 DPI 呼叫，照原本的 DIP 排版即可，不要假設像素大小。

不想寫 Rust 的功能可以做成**外掛區塊**：任何語言的程式印 JSON 就能在面板上放一塊，見 [plugins.md](plugins.md)。

另外，外部程式透過本機 API 的 `send` 指令送資料給模組時，會呼叫 `Module::receive(&Table, cx)`（預設不做事）。
面板收起時也會呼叫；只讀自己認得的欄位。範例見 `crates/claude`（接收 Claude Code status line 的用量）。

## 三、效能規則（硬性）

1. **不准輪詢。** 只用 `cx.set_timer`，而且只在真的需要時設。
   - 面板收起時，`set_timer` 會回傳 `false` 且不生效；核心也會在收起時停掉你所有的計時器。
   - 計時器要對齊實際需要的時間點，例如時鐘是「下一個整分」，不是每秒。
   - **面板收起時也要在某個時刻做事**（倒數結束、鬧鐘）時，`set_timer` 不能用：開一條背景執行緒「一次等完」再 `waker.wake()`。
     相對時間（倒數）用 `recv_timeout`，見 `crates/timer`；牆上時間（鬧鐘）用 **waitable timer 的絕對時間**＋取消事件，
     改系統時間、睡眠醒來都照時鐘觸發，見 `crates/alarm`。沒有東西要等時不留執行緒。
   - `configure` 拿不到 `Context`：需要 waker 的模組在第一個事件時存下（`Waker` 可以複製），之後設定重載時直接用。
2. **面板收起時不會呼叫 `draw`。** `request_redraw` 會被記住，展開時一次畫好。資料在背景更新沒關係，不用擔心浪費繪製。
3. **`draw` 裡不准配置記憶體。** 不要 `format!`、`to_string()`、`Vec::new()`。字串請存在結構裡，用 `clear()` + `write!` 重複寫入。`Canvas::text` 內部也重用緩衝區。
4. **不准阻塞主執行緒。** 網路、檔案、WinRT 的非同步呼叫一律放背景執行緒：
   ```rust
   let waker = cx.waker();             // 在 event 裡取得
   let (tx, rx) = std::sync::mpsc::channel();
   std::thread::Builder::new()
       .stack_size(64 * 1024)          // 給小堆疊，省記憶體
       .spawn(move || { /* 做事 */ let _ = tx.send(結果); waker.wake(); });
   // 之後在 Event::Wake 裡用 rx.try_recv() 取結果
   ```
   背景執行緒也要是事件驅動（等系統通知、等 I/O），不准在裡面 `sleep` 迴圈輪詢。
5. **不准引入 GUI 框架、async runtime、圖片解碼 crate**（見 CLAUDE.md 第 5 節）。
6. **用 COM／WinRT 時**：背景執行緒可以自己 `CoInitializeEx(MTA)`／`CoUninitialize`；核心已在啟動時呼叫
   `CoIncrementMTAUsage`，MTA 不會因為你的執行緒結束而被拆除（否則 windows crate 全域快取的 WinRT 工廠物件會失效，
   導致之後存取違規，見 docs/decisions.md）。不要自己再做「讓 MTA 保持存在」的處理。

## 四、即時活動

有事要讓使用者知道、但不值得打開面板時，用即時活動：

```rust
cx.show_activity("Claude 任務完成", Color::Accent, 3000);
```

- 收合時膠囊會往兩側拉長顯示這行字，3 秒後自動收回；展開時顯示在面板上方。
- 面板收起時也能用，這正是它的用途。新的活動會取代正在顯示的活動。
- 一般訊息用 `Color::Accent`，警告用 `Color::Danger`。文字要短（大約 20 個中文字以內），太長會以「…」截斷。
- 不要濫用：只用在使用者真的會想知道的事件，例如任務完成、狀態改變，不要用在定期更新。

### 可以點的即時活動（`show_action`）

點一下就能完成的事（例如回到某個視窗）用 `cx.show_action(文字, 顏色, 毫秒)`，被點時會收到 `Event::ActivityClicked`。

- 顯示期間滑鼠移到膠囊上**不會展開面板**，否則還沒點到就展開了；所以只給幾秒，不要用停留型（0）。
- 文字用動詞開頭，讓人看得出可以點。面板展開時只顯示文字、不能點，面板上要有同樣的入口。
- 全螢幕期間的會延後成一般文字，不能點。

### 大型即時活動（卡片，`show_rich_activity`）

一行字放不下、需要圖形的事件（例如 AirPods 連線時的左耳、右耳、充電盒電量），用卡片：

```rust
// 事件裡：先把要畫的內容寫好（字串事先寫入，draw_activity 不配置記憶體），再要求顯示
self.card.set(&name, &pods);
cx.show_rich_activity(5000, Placement::Capsule);   // 或 Placement::BottomRight

// 核心呼叫：Canvas 大小為 ovelo_api::RICH_ACTIVITY（340 × 176 DIP），已填好背景色
fn draw_activity(&mut self, c: &mut Canvas) {
    c.text(&self.card.title, Rect::new(16.0, 0.0, 308.0, 34.0), TextStyle::Label, Color::Text, Align::Center);
    c.ring((57.0, 68.0), 20.0, 4.0, 0.8, Color::Accent, Color::Surface);   // 電量環：80%
}
```

- 膠囊用同一套彈簧動畫往下展開成卡片（寬度先動、高度再跟上），時間到自動收回；視窗大小不變。
- 上方約 34 DIP 是收合膠囊原本的位置，建議放標題。
- 只在顯示當下畫一次；資料變了（例如電量更新）就再呼叫一次 `show_rich_activity`，核心會重畫並重新計時。
- **面板展開時不顯示**（模組自己的內容就看得到）、**全螢幕期間直接丟棄**（內容是當下的狀態，事後補看沒有意義）。
  使用者展開面板或任何模組送出新的即時活動時，卡片會被取代。需要「一定要讓使用者知道」時，請改用 `show_activity`。
- 收回後核心釋放卡片的 surface，閒置時不佔記憶體。範例見 [`crates/bluetooth`](../crates/bluetooth/src/lib.rs)。

#### 顯示位置（`Placement`）

- `Capsule`：膠囊往下展開成卡片（上面的規則）。
- `BottomRight`：主工作列所在螢幕的右下角（工作區域內，避開工作列；工作列在左、上、右或自動隱藏都會處理），
  核心另外建一個小視窗，**需要時才建立、收回後銷毀**。面板展開中也會顯示、不被新的即時活動取代、點一下就收回；全螢幕期間同樣丟棄。
- 模組只選位置，視窗、動畫、定位都由核心負責。藍牙模組固定用 `Placement::BottomRight`。

#### 會動的零件（`activity_layers` + `Intro`）

卡片要有動畫時，把會動的部分拆成零件：每個零件一個 `Layer { rect, intro }`，核心各畫一次（`draw_activity_layer`），
再交給 DirectComposition 播進場動畫，**不逐幀重畫，不佔我們的 CPU**。底圖（`draw_activity`）不要畫這些零件。

| `Intro` | 效果 |
|---|---|
| `Still` | 不動 |
| `Rise { dy, delay }` | 從下方 `dy` 處浮上來並淡入 |
| `Grow { delay }` | 從左往右長出來（電量填色） |
| `Lift { dy, angle, delay }` | 以左下角為軸往上掀並抬高（盒蓋），停在打開的樣子 |
| `Frames { count, cols, fps, delay, looping }` | 逐格動畫：`count` 格、每列 `cols` 格的 sprite sheet，Canvas 是整張 sheet，畫滿即可；換格由 DComp 的步進位移動畫完成。`looping` 為 true 時一直循環（旋轉），否則停在最後一格 |

- 只有第一次顯示播動畫；之後資料更新重畫時，零件直接停在結束的樣子。
- sprite sheet 用 WIC 解碼（`Image::from_bgra`），**畫完就丟**，不要常駐像素（例如 96 格 104×90 約 3.6 MB）。
- 單一 surface 寬高不要超過約 16384 像素（高 DPI 時會放大），格子多就排成多列。

### 圓環（`Canvas::ring`）

`c.ring(圓心, 半徑, 線寬, 比例 0–1, 顏色, 底環顏色)`：先畫一整圈底環，再從 12 點鐘方向順時針畫比例的弧線。
用固定段數（`RING_SEGMENTS` = 64）的圓頭短線組成，不建立 path geometry，繪製時不配置記憶體。

### 膠囊標記（`set_badge`）

需要在**收合的膠囊上**一直看得到的短狀態（例如輸入法的「中」「英」），用標記：

```rust
cx.set_badge("中");   // 空字串 = 不顯示
```

- 顯示在收合膠囊右側（與左邊的綠點對稱），最多 `BADGE_MAX`（12）位元組、4 個中文字。超過 2 個中文字寬時標記會加寬、膠囊的名稱讓位，所以越短越好看。
- 值跟目前一樣時核心直接略過；不同時只重畫標記那一小塊 surface，不動視窗大小與點擊範圍。
- 面板收起時也能用（這正是它的用途）；全螢幕期間只記住，恢復時畫一次。
- 整個膠囊只有一個標記，多個模組都設定時以最後一次為準；設定標記的模組被移除時，核心會清掉它。
- 即時活動顯示時，標記移到它的最右邊，活動的文字會讓出位置；面板展開時標記留在品牌列上。
- 範例見 [`crates/ime`](../crates/ime/src/lib.rs)。

## 五、繪圖

`draw` 拿到的 `Canvas` 已經填好背景色，原點是模組左上角，單位 DIP（核心處理 DPI 縮放）。

```rust
fn draw(&mut self, c: &mut Canvas) {
    let Size { w, h } = c.size();
    c.fill(Rect::new(0.0, 0.0, w, h), Color::Surface, 14.0);              // 卡片底
    c.text(&self.title, Rect::new(12.0, 8.0, w - 24.0, 20.0),
           TextStyle::Label, Color::Text, Align::Leading);              // 一行文字，超出會以「…」結尾
}
```

- **顏色只用語意色**（`Color::Text`、`Accent`、`Surface`…），不要寫死 RGB，使用者換主題時才會跟著變。
- **文字樣式只用 `TextStyle`**：`Display`（40）、`Title`（16 粗）、`Body`（13）、`Label`（13 粗）、`Small`（11.5）、`Icon`（Segoe Fluent Icons）。
- 卡片底一定要用 `Color::Surface`、圓角 14、填滿整個 `c.size()`：核心會在底下畫一張同色、和同列最高模組等高的卡片，兩者要接得起來（背景是透明的，不要填其他底色）。按鈕圓角 8；間距用 4 的倍數。
- 需要 Canvas 沒提供的繪圖時，用 `c.d2d()` 直接呼叫 Direct2D，座標要加上 `c.origin()`。
  需要其他預先建立的 Direct2D 資源時，回主 session 討論加進 `ovelo-api`。

### 點陣圖（`Image`）

專輯封面這類圖片用 `ovelo_api::Image`，範例見 [`crates/media`](../crates/media/src/lib.rs)：

```rust
// 背景執行緒：用 WIC 解碼、縮到顯示需要的像素大小，轉成 GUID_WICPixelFormat32bppPBGRA，只傳像素
let _ = tx.send((w, h, pixels));                 // Vec<u8>，premultiplied BGRA
// 主執行緒（Event::Wake）
self.art = Image::from_bgra(w, h, pixels);       // 長度不符時回傳 None
// draw
c.image(img, Rect::new(14.0, 14.0, 68.0, 68.0), 10.0);   // 縮放填滿矩形，radius > 0 時裁成圓角
```

- **不用處理裝置遺失。** `Image` 保留 CPU 端的像素；第一次畫時才上傳成 D2D 點陣圖並快取，
  核心重建繪圖裝置後，下次 `draw` 會自動重新上傳。
- 上傳只發生在「新圖片第一次畫」與「裝置重建後第一次畫」，之後每次畫都不建立物件。
- `Image` 不能跨執行緒傳（裡面快取了 D2D 物件），背景執行緒請傳像素。
- 先縮到顯示大小再交給 `Image`（例如 68 DIP 的封面縮到 136 px，200% 縮放仍清晰），不要把原圖整張留在記憶體。
- 不准引入圖片解碼 crate，解碼一律用 WIC。

## 按鈕提示

模組裡每個可以點的東西都要有提示（CLAUDE.md 第 7 節）。實作 `Module::tooltip(x, y)`，回傳滑鼠停在模組內 `(x, y)` 時要顯示的文字：

```rust
fn tooltip(&self, x: f32, y: f32) -> Option<&str> {
    PLAY_BUTTON.contains(x, y).then_some("播放／暫停")
}
```

- 核心只在面板展開、滑鼠移動時呼叫，停留約半秒才顯示；這裡只做判斷，不要做重的事。
- 可以回傳存在結構裡的字串（例如被截斷的標題全文），不用另外配置。
- 點擊判定和提示最好共用同一個 `hit` 函式，範例見 `crates/memo` 和 `crates/notifications`。

## 收合膠囊上的一行字

`cx.set_caption("♪ 曲名 – 歌手")`：使用者開了 `[capsule] now_playing` 時，收合膠囊中間顯示這行字（取代膠囊文字），空字串就回到膠囊文字。
核心每次改變都會重畫膠囊背景，所以**只在內容真的改變時呼叫**（例如換歌），不要逐秒更新。範例見 `crates/media`。

## 六、大小

`size()` 回傳模組在面板中的大小（DIP）。核心把所有模組排成一列、置中，面板寬度會自動撐開。
同一列的卡片等高（取最高的模組），比較矮的模組在卡片裡垂直置中；有標題列、內容往下排的模組
（Claude 用量、Outlook、回到剛才）讓 `anchor_top()` 回傳 `true`，改成貼齊卡片上緣，標題才會和隔壁對齊。
有滿版背景的模組（歌詞開著影片背景時）讓 `fill_card()` 回傳 `true`，區塊會撐滿整張卡片；實際大小看 `c.size()`，可能比 `size()` 高。

可以捲動的清單（通知列、備忘錄、剪貼簿、置物架、回到剛才、Outlook 會議）也用 `fill_card()`，隔壁比較高時多顯示幾列，不會下面空著又要捲動：

- 用 `ovelo_api::ListView` 存列數與捲動位置，`size()` 用 `view.rows()`（設定檔的列數）算高度。
- 在 `set_height(height)` 裡呼叫 `view.fit(扣掉標題與下緣的高度, 一列的高度)`。核心在畫、點擊、滾輪、提示與拖曳之前都會呼叫它，
  因為同一個模組可能同時在面板和副螢幕儀表板上，兩邊高度不同。
- 畫幾列、點到第幾列都用 `view.visible(len)` 和 `view.first(len)`，不要自己另外存。範例見 `crates/memo`。
目前只在設定檔重新載入時重新排版；大小要跟著設定變（例如時鐘的 12 小時制要比較寬）是可以的，
但不要在執行中因為資料改變而改大小。

## 七、設定

`configure(&Table)` 收到的是 `[module.<id>]` 區段（不存在時是空表）。

- 用 `table.bool("key")?`、`int`、`float`、`str`、`str_array` 讀值。型別錯誤時，`?` 會直接回傳一句可以給使用者看的繁體中文錯誤。
- **先全部驗證、再一次套用。** 有任何錯誤就回傳 `Err`，保留原本的設定，不要只套用一半。
- 每個選項都要在預設設定檔裡附一行說明。

## 八、測試

- 純邏輯（格式化、解析、狀態轉換）抽成函式寫單元測試，不需要視窗。參考 `crates/clock` 的測試。
- `configure` 至少測一個正確和一個型別錯誤的情況。
- 完成後跑 `cargo test --workspace`、`cargo clippy --workspace --all-targets`（零警告），
  再用 `scripts/measure.ps1` 確認閒置 CPU 仍為 0、記憶體沒有明顯增加，結果記到 `docs/perf-log.md`。
