<#
.SYNOPSIS
  Проверка проекта: форматирование, статический анализ (clippy, предупреждения
  считаются ошибками) и все тесты.

.EXAMPLE
  .\scripts\check.ps1
#>
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path -Parent $PSScriptRoot)

$failed = @()

function Invoke-Check([string]$Title, [scriptblock]$Action) {
    Write-Host ""
    Write-Host "==> $Title" -ForegroundColor Cyan
    & $Action
    if ($LASTEXITCODE -ne 0) { $script:failed += $Title }
}

Invoke-Check "Форматирование (cargo fmt)" { cargo fmt --all -- --check }
Invoke-Check "Статический анализ (cargo clippy)" { cargo clippy --workspace --all-targets -- -D warnings }
Invoke-Check "Тесты (cargo test)" { cargo test --workspace }

Write-Host ""
if ($failed.Count -gt 0) {
    Write-Host "Проверки не пройдены: $($failed -join ', ')" -ForegroundColor Red
    exit 1
}
Write-Host "Все проверки пройдены." -ForegroundColor Green
