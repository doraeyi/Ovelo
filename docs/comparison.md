# 和其他 Windows 動態島比較

Ovelo 要的是簡單、耐看、不佔資源，功能沒有別人多。這頁幫你判斷哪一個適合你。

別人的數字都來自他們自己公開的文件，附上連結，查閱日期 2026-12-22。我們沒有在同一台電腦上實測其他程式，各家的量法也不同，所以只看得出數量級，不能當成精確的比較。

| | Ovelo | [Fuyu（浮屿）](https://github.com/TixXin/Fuyu) | [Atoll](https://github.com/Fuwni/dynamic-island-windows) | [岛仔](https://github.com/Renly1994/xiaotang-daozai) |
|---|---|---|---|---|
| 技術 | Rust + Direct2D | Tauri + WebView2 | C# / .NET | Rust + egui |
| 閒置記憶體 | 約 6–17 MB，看放了哪些模組 ¹ | 330 MB，含 WebView2 ² | 通常 250–400 MB ³ | 沒找到官方數字 |
| 閒置 CPU（單核） | 多數紀錄是 60 秒 0 ms ¹ | 10% ² | 沒找到官方數字 | 沒找到官方數字 |
| 下載大小 ⁴ | 2.5 MB（zip） | 21.3 MB（安裝檔） | 57.6 MB（安裝檔） | 44.2 MB（安裝檔） |

1. [`docs/perf-log.md`](perf-log.md)，用 [`scripts/measure.ps1`](../scripts/measure.ps1) 量的 Private Working Set，面板沒有展開過。不是每次都是 0：WARP 繪製之後的紀錄裡，最高一筆是 60 秒 125 ms（約單核 0.2%）。
2. [Fuyu 的閒置量測](https://github.com/TixXin/Fuyu/blob/HEAD/docs/investigations/performance/idle-usage.md)（2026-11-06）：不放音樂，包含所有子行程的私有記憶體，用開了最佳化的測試版量的。那份文件也列了還能再改善的地方，之後的版本可能更低。
3. Atoll 的 README 常見問題；它另有給較慢電腦用的輕量繪圖選項。
4. GitHub Releases 上的檔案大小：Ovelo v0.1.3、Fuyu v0.3.19、Atoll v2.5.0、岛仔 v0.6.79。

## 什麼時候選 Ovelo

- 想整天開著，又不想多一個吃記憶體的常駐程式。
- 只要時間、音樂、通知、會議、計時器這類每天會用到的東西。
- 希望玩遊戲、看影片、簡報時它自己消失，結束後再告訴你漏了什麼。
- 在意隱私：不用帳號、不蒐集資料；除了預設關閉的歌詞模組，不連網。

## 什麼時候選別的

- **岛仔**：想要天氣、郵件驗證碼、行事曆、多家 AI 的用量和外觀主題。
- **Atoll**：想要多國語言介面，或在遊戲裡看 FPS、CPU、GPU。
- **Fuyu**：想要外掛與主題市場，或在手機上看電腦裡 AI 代理的進度並回覆。

Ovelo 目前只有繁體中文介面。

## 數字有錯？

這些專案都還在更新。數字過期或寫錯了，歡迎開 issue 附上來源。
