@echo off
setlocal
if exist "%~dp0release\DNFVision-0.1.0-win-x64-20261202-224526-9feca8\DNFVision.exe" (
  start "" "%~dp0release\DNFVision-0.1.0-win-x64-20261202-224526-9feca8\DNFVision.exe"
  exit /b
)
set "DNF_VISION_HOME=%~dp0"
if exist "%~dp0target\release\dnf-vision.exe" (
  start "" "%~dp0target\release\dnf-vision.exe"
) else if exist "%~dp0target\debug\dnf-vision.exe" (
  start "" "%~dp0target\debug\dnf-vision.exe"
) else (
  powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\start-desktop.ps1"
)
endlocal
