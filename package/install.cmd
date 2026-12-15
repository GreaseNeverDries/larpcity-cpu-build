@echo off
title LarpCity DLSS 5 build - install
if not exist "%~dp0install.ps1" goto inzip
if not exist "%~dp0bin\larp.exe" goto inzip
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0install.ps1" %*
pause
exit /b

:inzip
echo.
echo   This was started from inside the zip file, so the other files are missing.
echo.
echo   1. Close this window.
echo   2. Right-click the zip file you downloaded and choose "Extract All...".
echo   3. Open the new folder and double-click install.cmd there.
echo.
pause
