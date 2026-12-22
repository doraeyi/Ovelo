<#
.SYNOPSIS
  把目前的程式碼編譯成 release 版，安裝成「日常使用版」並啟動。

.DESCRIPTION
  日常使用版預設放在 D:\Apps\Ovelo\，和開發用的 target\ 分開：
  - 開發時重新編譯不會因為檔案被鎖住而失敗
  - 開發測試（scripts/measure.ps1）會先暫停日常版、測完自動重新開回來

  為什麼不是 %LOCALAPPDATA%\Programs：開發機的防護軟體會擋下 AppData 底下被替換過的未簽章執行檔
  （見 docs/decisions.md）。換電腦時可以用 -InstallDir 指定其他位置。

  每次想更新成最新版本，再執行一次這個腳本就好。

.PARAMETER InstallDir
  安裝位置，預設 D:\Apps\Ovelo。

.PARAMETER AutoStart
  在「啟動」資料夾建立捷徑，登入 Windows 時自動執行。已經設定過的話，每次安裝會自動把捷徑更新到新位置。

.PARAMETER RemoveAutoStart
  移除開機自動執行的捷徑。

.EXAMPLE
  ./scripts/install-local.ps1
  ./scripts/install-local.ps1 -AutoStart
#>
param(
    [string]$InstallDir = 'D:\Apps\Ovelo',
    [switch]$AutoStart,
    [switch]$RemoveAutoStart
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$installDir = $InstallDir
$installed = Join-Path $installDir 'ovelo.exe'
$shortcut = Join-Path ([Environment]::GetFolderPath('Startup')) 'Ovelo.lnk'

# 從開發資料夾直接執行的 Ovelo 會鎖住 target\release\ovelo.exe，編譯前先關掉
Get-Process ovelo -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$root\*" } | ForEach-Object {
    Stop-Process -Id $_.Id -Force
    $_.WaitForExit(3000) | Out-Null
}

# ── 編譯 ──
. (Join-Path $PSScriptRoot 'dev-env.ps1')
Push-Location $root
# cargo 把進度寫到 stderr；Windows PowerShell 5.1 在 ErrorActionPreference=Stop 下會把它當成錯誤
$ErrorActionPreference = 'Continue'
try {
    cargo build --release 2>&1 | ForEach-Object { "$_" }
    if ($LASTEXITCODE -ne 0) { throw '編譯失敗，日常版維持不變' }
} finally {
    Pop-Location
    $ErrorActionPreference = 'Stop'
}

# ── 只關掉日常版（含它的設定視窗），不動開發中正在測試的那份 ──
Get-Process ovelo, ovelo-settings -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$installDir\*" } | ForEach-Object {
    Stop-Process -Id $_.Id -Force
    $_.WaitForExit(3000) | Out-Null
}

# ── 複製並啟動 ──
New-Item -ItemType Directory -Force -Path $installDir | Out-Null
Copy-Item (Join-Path $root 'target\release\ovelo.exe') $installed -Force
# 指令列工具：ovelo-cli notify "…"（Claude Code hooks 等腳本用）
Copy-Item (Join-Path $root 'target\release\ovelo-cli.exe') (Join-Path $installDir 'ovelo-cli.exe') -Force
# 設定視窗：系統匣「設定…」和面板齒輪會找 ovelo.exe 旁邊的這個檔案
Copy-Item (Join-Path $root 'target\release\ovelo-settings.exe') (Join-Path $installDir 'ovelo-settings.exe') -Force
$ErrorActionPreference = 'Continue'
$commit = (git -C $root rev-parse --short HEAD 2>$null)
$ErrorActionPreference = 'Stop'
Set-Content -Path (Join-Path $installDir 'version.txt') -Value "$commit  $(Get-Date -Format 'yyyy-MM-dd HH:mm')" -Encoding utf8
Start-Process $installed

# ── 開機自動執行 ──
# 已經設定過開機執行、但捷徑指向別的位置（例如舊的安裝位置）時，自動更新
if (-not $AutoStart -and -not $RemoveAutoStart -and (Test-Path $shortcut)) {
    $current = (New-Object -ComObject WScript.Shell).CreateShortcut($shortcut).TargetPath
    if ($current -ne $installed) { $AutoStart = $true }
}
if ($AutoStart) {
    $ws = New-Object -ComObject WScript.Shell
    $lnk = $ws.CreateShortcut($shortcut)
    $lnk.TargetPath = $installed
    $lnk.WorkingDirectory = $installDir
    $lnk.Description = 'Ovelo 頂端動態膠囊'
    $lnk.Save()
    Write-Host "已設定開機自動執行：$shortcut"
} elseif ($RemoveAutoStart -and (Test-Path $shortcut)) {
    Remove-Item $shortcut
    Write-Host '已移除開機自動執行'
}

Write-Host ''
Write-Host "已安裝並啟動日常版：$installed（版本 $commit）"
Write-Host '在系統匣的 Ovelo 圖示按右鍵可以結束；要再開啟，執行上面那個檔案，或再跑一次這個腳本。'
Write-Host "指令列工具：$(Join-Path $installDir 'ovelo-cli.exe') notify `"訊息`""
