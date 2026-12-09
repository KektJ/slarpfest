@echo off
rem Intel Core Ultra / hybrid CPUs: unbound game threads with P-core hints.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0bin\launch-slarpfest.ps1" -Cores hybrid %*
if errorlevel 1 pause
