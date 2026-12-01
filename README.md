# Ovelo

Windows 10/11 的頂端動態膠囊。極輕量、事件驅動、為重度使用者與 AI 工作流程而生。

## 下載與使用

1. 到 [Releases](../../releases) 下載最新的 `Ovelo-v<版本>.zip`。
2. 解壓縮到固定的位置（例如 `D:\Apps\Ovelo`），三個 `.exe` 要放在一起。
3. 執行 `ovelo.exe`。第一次若出現「Windows 已保護您的電腦」，按「其他資訊」→「仍要執行」（目前沒有程式碼簽章）。
4. 系統匣圖示按右鍵 →「設定…」可以調整模組、開機自動啟動、連接 Claude Code。

## 開發

- 開發規範與效能預算：[CLAUDE.md](CLAUDE.md)
- 開發路線：[docs/roadmap.md](docs/roadmap.md)
- 本機 API 與 `ovelo-cli`：[docs/local-api.md](docs/local-api.md)
- 日常使用版安裝：`./scripts/install-local.ps1`（加 `-AutoStart` 開機執行）
- Claude Code 整合（完成提醒、用量）：[docs/claude-code.md](docs/claude-code.md)
- 打包下載檔：`./scripts/package.ps1`（產出 `dist\Ovelo-v<版本>.zip`）
- 發行版本：`git tag v0.2.0; git push origin v0.2.0`，GitHub Actions 會自動編譯、打包並建立 Release（`.github/workflows/release.yml`）

## 授權

[MIT](LICENSE)
