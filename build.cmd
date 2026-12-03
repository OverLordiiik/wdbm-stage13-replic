@echo off
chcp 65001 >nul
rem Сборка одной командой (двойной щелчок или запуск из консоли).
rem Параметры передаются в scripts\build.ps1, например: build.cmd -SkipTests
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\build.ps1" %*
if errorlevel 1 (
  echo.
  echo Сборка завершилась с ошибкой.
  pause
  exit /b 1
)
