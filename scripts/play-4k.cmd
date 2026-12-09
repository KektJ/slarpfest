@echo off
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0bin\launch-slarpfest.ps1" -Resolution 3840x2160 %*
if errorlevel 1 pause
