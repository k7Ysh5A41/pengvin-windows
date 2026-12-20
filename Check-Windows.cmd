@echo off
setlocal
set "logs=%~dp0logs\launch"
if not exist "%logs%\." mkdir "%logs%"
if not exist "%logs%\." (
  echo Could not create the log folder.
  pause
  exit /b 1
)
set "log=%logs%\WinCheck-%RANDOM%-%RANDOM%.log"
set "mode="
if /i "%~1"=="--cpu-only" set "mode=--cpu-only"
echo Checking PengVIn. A test window may briefly appear.
echo Log: "%log%"
"%~dp0pengvin.exe" win-check %mode% >"%log%" 2>&1
set "rc=%errorlevel%"
>>"%log%" echo Process exit code %rc%
type "%log%"
echo Log: "%log%"
if not defined mode pause
exit /b %rc%
