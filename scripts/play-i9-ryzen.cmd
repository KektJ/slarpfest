@echo off
rem 16+ fast-thread CPUs (Core i9, dual-CCD Ryzen 9 X3D): game threads on the fast cores.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0bin\launch-slarpfest.ps1" -Cores fast %*
if errorlevel 1 pause
