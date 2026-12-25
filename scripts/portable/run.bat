@echo off
REM ShareSticky portable launcher.
REM Points the app at the bundled network sidecar, starts it with its log going
REM to sharesticky.log, and shows that log live in this window. Look for
REM "Sharing ready; endpoint id ...".
set "SHARESTICKY_SIDECAR=%~dp0sharesticky-net.exe"
set "LOG=%~dp0sharesticky.log"
type nul > "%LOG%"
echo Starting ShareSticky...
echo Sidecar: %SHARESTICKY_SIDECAR%
echo Log:     %LOG%
echo (Close this window any time - the app keeps running in the tray.)
echo.
start "" /b cmd /c ""%~dp0sharesticky.exe" 2>>"%LOG%""
powershell -NoProfile -Command "Get-Content -LiteralPath $env:LOG -Wait"
