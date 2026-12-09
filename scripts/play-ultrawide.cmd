@echo off
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0bin\launch-slarpfest.ps1" -Resolution 3440x1440 %*
if errorlevel 1 pause
