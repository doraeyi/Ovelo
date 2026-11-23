<#
.SYNOPSIS
  量測 Ovelo 的效能指標，並追加一筆紀錄到 docs/perf-log.md（CLAUDE.md 第 1 節）。

.DESCRIPTION
  1. 啟動 release 版 ovelo.exe，量測從啟動到視窗出現的時間
  2. 等待程式穩定後，量測閒置 N 秒內用掉的 CPU 時間
  3. 記錄 Private Working Set、執行緒數、Handle 數、執行檔大小
  4. 結束程式，把結果寫進 perf-log

.EXAMPLE
  cargo build --release; ./scripts/measure.ps1
  ./scripts/measure.ps1 -IdleSeconds 30 -Note "改用 WARP 測試"
#>
param(
    [int]$IdleSeconds = 60,
    [string]$Note = "",
    [switch]$NoLog
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $root 'target\release\ovelo.exe'
if (-not (Test-Path $exe)) { throw "找不到 $exe，請先執行 cargo build --release" }

# 已經有 Ovelo 在執行（通常是使用者的日常版，也可能是從開發資料夾直接開的）：
# 先暫停，量完從同一個位置開回來。Ovelo 只能開一個，不暫停的話測試版會直接結束。
$daily = $null
$restoreDaily = $false
foreach ($p in @(Get-Process ovelo -ErrorAction SilentlyContinue)) {
    $daily = $p.Path
    Stop-Process -Id $p.Id -Force
    $p.WaitForExit(3000) | Out-Null
    $restoreDaily = $true
}
# 如果暫停的是開發資料夾裡的那份，量測期間它的檔案就是測試對象，量完再開回來即可

# 行程結束後，系統要一點時間才會回收它的本機 API 管道；管道還在時新的 Ovelo 會以為已經有人在執行而直接結束。
# 等管道消失（最多 3 秒）再開始量測。
$pipeWait = [Diagnostics.Stopwatch]::StartNew()
while ($pipeWait.ElapsedMilliseconds -lt 3000 -and ([IO.Directory]::GetFiles('\\.\pipe\') | Where-Object { $_ -like '*\ovelo-*' })) {
    Start-Sleep -Milliseconds 20
}
function Restore-Daily {
    if ($script:restoreDaily) {
        Start-Process $daily
        $script:restoreDaily = $false
        Write-Host '已重新啟動日常版 Ovelo'
    }
}

Add-Type -Namespace Ovelo -Name Native -MemberDefinition @'
[DllImport("user32.dll", CharSet = CharSet.Unicode)]
public static extern IntPtr FindWindowW(string cls, string title);
[DllImport("user32.dll")]
public static extern bool IsWindowVisible(IntPtr hwnd);
'@

# ── 啟動時間：從啟動到視窗可見 ──
$sw = [Diagnostics.Stopwatch]::StartNew()
$proc = Start-Process $exe -PassThru
$startupMs = $null
while ($sw.ElapsedMilliseconds -lt 5000) {
    # 不能傳 $null：PowerShell 會把它轉成空字串，變成找「標題為空」的視窗
    $h = [Ovelo.Native]::FindWindowW('OveloCapsule', [NullString]::Value)
    if ($h -ne [IntPtr]::Zero -and [Ovelo.Native]::IsWindowVisible($h)) { $startupMs = $sw.ElapsedMilliseconds; break }
    Start-Sleep -Milliseconds 1
}
if ($null -eq $startupMs) {
    $exists = [Ovelo.Native]::FindWindowW('OveloCapsule', [NullString]::Value) -ne [IntPtr]::Zero
    Stop-Process $proc -Force
    Restore-Daily
    if ($exists) {
        # 有全螢幕程式（看影片、遊戲、瀏覽器 F11）時，膠囊會依設計隱藏
        throw '視窗已建立但被隱藏：目前有程式在全螢幕，膠囊依設計自動隱藏。請離開全螢幕後再量測。'
    }
    throw '5 秒內沒有偵測到視窗'
}

try {
    # 等程式穩定（DLL 載入、首次合成完成）後再開始量閒置
    Start-Sleep -Seconds 3
    $proc.Refresh()
    $cpuBefore = $proc.TotalProcessorTime
    Start-Sleep -Seconds $IdleSeconds
    $proc.Refresh()
    $idleCpuMs = [math]::Round(($proc.TotalProcessorTime - $cpuBefore).TotalMilliseconds, 1)

    $pws = (Get-CimInstance Win32_PerfFormattedData_PerfProc_Process -Filter "IDProcess = $($proc.Id)").WorkingSetPrivate
    $pwsMb = [math]::Round($pws / 1MB, 2)
    $threads = $proc.Threads.Count
    $handles = $proc.HandleCount
} finally {
    Stop-Process $proc -Force -ErrorAction SilentlyContinue
    $proc.WaitForExit(3000) | Out-Null
    Restore-Daily
}

$exeMb = [math]::Round((Get-Item $exe).Length / 1MB, 2)
# git 的 stderr 在 Windows PowerShell 5.1 + ErrorActionPreference=Stop 下會變成例外，這裡暫時放寬
$ErrorActionPreference = 'Continue'
$commit = (git -C $root rev-parse --short HEAD 2>$null)
if ($LASTEXITCODE -ne 0 -or -not $commit) { $commit = '(未 commit)' }
$dirty = if (git -C $root status --porcelain 2>$null) { '*' } else { '' }
$ErrorActionPreference = 'Stop'

# ── 對照預算 ──
function Judge($value, $target, $limit) {
    if ($value -le $target) { '✅' } elseif ($value -le $limit) { '⚠️' } else { '❌' }
}
$idleBudgetMs = 10 * $IdleSeconds / 60

Write-Host ''
Write-Host "啟動到可見      $startupMs ms   $(Judge $startupMs 150 300)（目標 ≤150，上限 300）"
Write-Host "閒置記憶體      $pwsMb MB   $(Judge $pwsMb 15 25)（目標 ≤15，上限 25）"
Write-Host "閒置 CPU        $idleCpuMs ms / $IdleSeconds 秒   $(Judge $idleCpuMs 0 $idleBudgetMs)（上限 $idleBudgetMs ms）"
Write-Host "執行檔大小      $exeMb MB   $(Judge $exeMb 3 5)（目標 ≤3，上限 5）"
Write-Host "執行緒 / Handle $threads / $handles"

if ($NoLog) { return }

$log = Join-Path $root 'docs\perf-log.md'
$date = Get-Date -Format 'yyyy-MM-dd HH:mm'
$row = "| $date | $commit$dirty | $startupMs | $pwsMb | $idleCpuMs / ${IdleSeconds}s | $exeMb | $threads / $handles | $Note |"
# 檔案可能被編輯器或防毒短暫鎖住，重試幾次
foreach ($try in 1..5) {
    try { [IO.File]::AppendAllText($log, "$row`r`n", [Text.UTF8Encoding]::new($false)); break }
    catch { if ($try -eq 5) { throw }; Start-Sleep -Milliseconds 200 }
}
Write-Host ''
Write-Host "已追加到 docs/perf-log.md"
