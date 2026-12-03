<#
.SYNOPSIS
  Полная сборка Wireless Device Battery Monitor одной командой:
  тесты → релизный EXE → установщик → контрольные суммы.

.DESCRIPTION
  Результат складывается в папку dist\:
    WDBM-Setup-<версия>-x64.exe                         — установщик
    WirelessDeviceBatteryMonitor-<версия>-x64-portable.exe — портативная версия
    SHA256SUMS.txt                                      — контрольные суммы

  Требуется: Rust (https://rustup.rs) и Inno Setup 6 для установщика
  (winget install JRSoftware.InnoSetup). Без Inno Setup собирается только EXE.

.EXAMPLE
  .\scripts\build.ps1
  .\scripts\build.ps1 -SkipTests
  .\scripts\build.ps1 -SkipInstaller
#>
param(
    [switch]$SkipTests,
    [switch]$SkipInstaller
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

function Invoke-Step([string]$Title, [scriptblock]$Action) {
    Write-Host ""
    Write-Host "==> $Title" -ForegroundColor Cyan
    & $Action
    if ($LASTEXITCODE -and $LASTEXITCODE -ne 0) {
        throw "Шаг «$Title» завершился с кодом $LASTEXITCODE"
    }
}

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw "Не найден cargo. Установите Rust: https://rustup.rs"
}

# Rust для Windows (MSVC) использует компоновщик link.exe из Visual Studio
# Build Tools. Проверяем заранее, чтобы дать понятную подсказку.
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$hasMsvc = $false
if (Test-Path $vswhere) {
    $vc = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    $hasMsvc = [bool]$vc
}
if (-not $hasMsvc -and -not (Get-Command link.exe -ErrorAction SilentlyContinue)) {
    Write-Host ""
    Write-Host "Не найдены Visual Studio Build Tools с компонентом C++ (нужен link.exe)." -ForegroundColor Red
    Write-Host "Установите их одной командой (около 3-6 ГБ, 10-20 минут):" -ForegroundColor Yellow
    Write-Host '  winget install Microsoft.VisualStudio.2022.BuildTools --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"'
    Write-Host "После установки закройте и снова откройте окно PowerShell и повторите сборку."
    exit 1
}

if (-not $SkipTests) {
    Invoke-Step "Тесты" { cargo test --workspace }
}

Invoke-Step "Сборка релизного EXE" { cargo build --release -p wdbm-app }

$meta = cargo metadata --no-deps --format-version 1 | ConvertFrom-Json
$version = ($meta.packages | Where-Object { $_.name -eq 'wdbm-app' }).version
if (-not $version) { throw "Не удалось определить версию приложения" }
Write-Host "Версия: $version"

$dist = Join-Path $root 'dist'
New-Item -ItemType Directory -Force -Path $dist | Out-Null
Get-ChildItem $dist -File | Remove-Item -Force

$exe = Join-Path $root 'target\release\WirelessDeviceBatteryMonitor.exe'
if (-not (Test-Path $exe)) { throw "Не найден $exe" }
Copy-Item $exe (Join-Path $dist "WirelessDeviceBatteryMonitor-$version-x64-portable.exe")

if (-not $SkipInstaller) {
    $iscc = @(
        (Get-Command iscc -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source),
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
        "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
        "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
    ) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1

    if ($iscc) {
        Invoke-Step "Сборка установщика" { & $iscc /Qp "/DAppVersion=$version" (Join-Path $root 'installer\wdbm.iss') }
    } else {
        Write-Warning "Inno Setup 6 не найден — установщик не собран. Установите: winget install JRSoftware.InnoSetup"
    }
}

Invoke-Step "Контрольные суммы SHA-256" {
    Get-ChildItem $dist -Filter *.exe | ForEach-Object {
        $hash = (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower()
        "$hash  $($_.Name)"
    } | Set-Content (Join-Path $dist 'SHA256SUMS.txt') -Encoding ascii
}

Write-Host ""
Write-Host "Готово. Файлы в $dist" -ForegroundColor Green
Get-ChildItem $dist | Format-Table Name, Length -AutoSize
