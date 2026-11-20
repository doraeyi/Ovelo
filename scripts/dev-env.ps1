<#
.SYNOPSIS
  在目前的 PowerShell 載入可用的 MSVC 編譯環境。

.DESCRIPTION
  電腦上有多套 Visual Studio 時，Rust 會自動挑最新的那套；如果那套沒裝 C++ 元件，
  連結時會出現「無法開啟檔案 'msvcrt.lib'」。這個腳本會找出真的有 C++ 工具的那一套，
  把它的環境變數（PATH、LIB、INCLUDE…）載入目前的 PowerShell。

.EXAMPLE
  . ./scripts/dev-env.ps1
  cargo build --release
#>

$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
if (-not (Test-Path $vswhere)) { throw '找不到 vswhere.exe，請先安裝 Visual Studio Build Tools（含 C++ 工具）' }

$found = $null
foreach ($path in & $vswhere -all -products * -property installationPath) {
    $vcvars = Join-Path $path 'VC\Auxiliary\Build\vcvars64.bat'
    $crt = Get-ChildItem (Join-Path $path 'VC\Tools\MSVC\*\lib\x64\msvcrt.lib') -ErrorAction SilentlyContinue
    if ((Test-Path $vcvars) -and $crt) { $found = $vcvars; break }
}
if (-not $found) { throw '沒有任何一套 Visual Studio 裝了完整的 C++ 工具（缺 msvcrt.lib）' }

cmd /c "`"$found`" >nul 2>&1 && set" | ForEach-Object {
    if ($_ -match '^([^=]+)=(.*)$') { Set-Item -Path "env:$($Matches[1])" -Value $Matches[2] }
}
$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
if ($env:Path -notlike "*$cargoBin*") { $env:Path = "$cargoBin;$env:Path" }
Write-Host "已載入 MSVC 環境：$found"
