<#
.SYNOPSIS
  編譯 release 版，把 ovelo.exe、ovelo-cli.exe、ovelo-settings.exe 和使用說明打包成給使用者下載的 zip。

.DESCRIPTION
  產出 dist\Ovelo-v<版本>.zip 與 .sha256。zip 裡是一個 Ovelo-v<版本> 資料夾，解壓縮後執行 ovelo.exe 就能用，不需要安裝。
  三個執行檔一定要放在同一個資料夾：系統匣「設定…」找旁邊的 ovelo-settings.exe，
  設定視窗的「連接 Claude Code」找旁邊的 ovelo-cli.exe。

  GitHub Actions（.github/workflows/release.yml）推 v* tag 時也是跑這個腳本。

.PARAMETER Version
  版本號，例如 0.2.0（前面的 v 可有可無）。省略時讀 Cargo.toml 的 [workspace.package] version。

.PARAMETER NoBuild
  不重新編譯，直接打包 target\release 裡現有的執行檔。

.PARAMETER OutDir
  輸出資料夾，預設 dist（已列入 .gitignore）。

.EXAMPLE
  ./scripts/package.ps1
  ./scripts/package.ps1 -Version 0.2.0
#>
param(
    [string]$Version,
    [switch]$NoBuild,
    [string]$OutDir
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if (-not $OutDir) { $OutDir = Join-Path $root 'dist' }

# ── 版本號 ──
if (-not $Version) {
    $cargo = Get-Content (Join-Path $root 'Cargo.toml') -Raw
    if ($cargo -notmatch '(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"') { throw 'Cargo.toml 裡找不到 [workspace.package] version' }
    $Version = $Matches[1]
}
$Version = $Version.TrimStart('v')
if ($Version -notmatch '^\d+\.\d+\.\d+([-+][0-9A-Za-z.-]+)?$') { throw "版本號格式不對：$Version（要像 0.2.0）" }

$exes = 'ovelo.exe', 'ovelo-cli.exe', 'ovelo-settings.exe'
$release = Join-Path $root 'target\release'

# ── 編譯 ──
if (-not $NoBuild) {
    # 執行中的 Ovelo／設定視窗會鎖住 target\release 裡的執行檔
    $running = Get-Process ovelo, ovelo-settings -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$release\*" }
    if ($running) { throw "請先關掉從 $release 執行的 Ovelo 和設定視窗再打包" }

    . (Join-Path $PSScriptRoot 'dev-env.ps1')
    Push-Location $root
    # cargo 把進度寫到 stderr；Windows PowerShell 5.1 在 ErrorActionPreference=Stop 下會把它當成錯誤
    $ErrorActionPreference = 'Continue'
    try {
        cargo build --release --locked -p ovelo 2>&1 | ForEach-Object { "$_" }
        if ($LASTEXITCODE -ne 0) { throw '編譯失敗' }
    } finally {
        Pop-Location
        $ErrorActionPreference = 'Stop'
    }
}
foreach ($exe in $exes) {
    if (-not (Test-Path (Join-Path $release $exe))) { throw "找不到 $release\$exe，請先編譯（或拿掉 -NoBuild）" }
    # 沒裝過 Visual C++ 可轉散發套件的電腦沒有這個 DLL，ovelo.exe 會打不開（見 .cargo/config.toml）
    $text = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes((Join-Path $release $exe)))
    if ($text -match 'vcruntime140') { throw "$exe 需要 vcruntime140.dll。請確認 .cargo\config.toml 的 crt-static 有生效（環境變數 RUSTFLAGS 會蓋掉它），再重新編譯" }
}

# ── 組出資料夾 ──
$name = "Ovelo-v$Version"
$stage = Join-Path $OutDir $name
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force -Path $stage | Out-Null
foreach ($exe in $exes) { Copy-Item (Join-Path $release $exe) $stage }
# MIT 授權要求散布時附上授權聲明
Copy-Item (Join-Path $root 'LICENSE') (Join-Path $stage 'LICENSE.txt')

$readme = @"
Ovelo v$Version
Windows 10/11 的頂端動態膠囊。

【開始使用】
1. 把整個資料夾放到固定的位置，例如 D:\Apps\Ovelo（三個 .exe 要放在一起，不要拆開）。
2. 執行 ovelo.exe，螢幕上方會出現膠囊。滑鼠移上去或按 Ctrl+Alt+O 展開。
3. 在系統匣的 Ovelo 圖示按右鍵 →「設定…」，可以調整模式、模組、開機自動啟動。

【第一次執行出現「Windows 已保護您的電腦」】
Ovelo 目前沒有程式碼簽章，所以 Windows 會先擋下來。
按「其他資訊」→「仍要執行」即可，之後就不會再問。

【連接 Claude Code（完成提醒、用量）】
設定 → 模組選項 →「Claude 用量」卡片最下面按「連接」。
會修改 %USERPROFILE%\.claude\settings.json，修改前先備份成 settings.json.ovelo-backup；
你原本的 hook 和 status line 都會保留。按「中斷連接」就會拿掉 Ovelo 加的項目。
如果之後搬動 Ovelo 資料夾，再按一次「連接」更新路徑。

【更新】
在系統匣的 Ovelo 圖示按右鍵結束，用新版的檔案覆蓋舊的，再執行 ovelo.exe。設定會保留。

【移除】
1. 設定 → 關掉開機自動啟動；用過 Claude Code 連接的話，先按「中斷連接」。
2. 結束 Ovelo，刪掉這個資料夾。
3. 設定檔在 %APPDATA%\Ovelo，也可以一起刪掉。
"@
# 用 UTF-8 with BOM，舊版記事本才不會亂碼
[IO.File]::WriteAllText((Join-Path $stage '使用說明.txt'), ($readme -replace "`r?`n", "`r`n"), (New-Object Text.UTF8Encoding $true))

# ── 壓縮與雜湊 ──
$zip = Join-Path $OutDir "$name.zip"
if (Test-Path $zip) { Remove-Item $zip -Force }
Compress-Archive -Path $stage -DestinationPath $zip -CompressionLevel Optimal
$hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant()
[IO.File]::WriteAllText("$zip.sha256", "$hash  $name.zip`n", (New-Object Text.UTF8Encoding $false))

$size = [math]::Round((Get-Item $zip).Length / 1MB, 2)
Write-Host ''
Write-Host "已打包：$zip（$size MB）"
Write-Host "SHA256：$hash"
