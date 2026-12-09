@echo off
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0bin\launch-slarpfest.ps1" -Resolution 2560x1440 %*
if errorlevel 1 pause
