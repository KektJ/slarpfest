@echo off
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0bin\launch-slarpfest.ps1" -SeriesS %*
if errorlevel 1 pause
