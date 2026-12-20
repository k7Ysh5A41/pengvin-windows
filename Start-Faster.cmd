@echo off
setlocal EnableExtensions
set "PENGVIN_WIN10_PARALLEL=auto"
if "%~1"=="2" (
  set "PENGVIN_WIN10_PARALLEL=2"
  shift /1
)
if /i "%~1"=="--cpu-only" goto check
"%~dp0pengvin.exe"
exit /b %errorlevel%
:check
"%~dp0Check-Windows.cmd" --cpu-only
