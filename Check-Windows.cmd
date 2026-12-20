@echo off
setlocal
set "logs=%LOCALAPPDATA%\PengVIn\launch"
if not exist "%logs%\." mkdir "%logs%"
if not exist "%logs%\." (
  echo Could not create the log folder.
  pause
  exit /b 1
)
set "log=%logs%\WinCheck-%RANDOM%-%RANDOM%.log"
echo Checking Windows, Vulkan and presentation. A test window may briefly appear.
echo Log: "%log%"
"%~dp0pengvin.exe" win-check >"%log%" 2>&1
set "rc=%errorlevel%"
>>"%log%" echo Process exit code %rc%
type "%log%"
echo Log: "%log%"
pause
exit /b %rc%
