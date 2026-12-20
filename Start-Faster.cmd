@echo off
setlocal
set "PENGVIN_WIN10_PARALLEL=1"
if /i "%~1"=="--cpu-only" goto check
"%~dp0pengvin.exe"
exit /b %errorlevel%
:check
"%~dp0Check-Windows.cmd" --cpu-only
