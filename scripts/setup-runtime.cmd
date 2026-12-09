@echo off
echo Downloading official signed/SHA-256-verified runtimes (Agility SDK, SDL3, FSR, DLSS, Streamline)...
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0bin\get-runtime.ps1" -Target "%~dp0bin" -Dlss
pause
