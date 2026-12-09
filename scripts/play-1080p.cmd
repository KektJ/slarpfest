@echo off
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0bin\launch-slarpfest.ps1" -Resolution 1920x1080 %*
if errorlevel 1 pause
