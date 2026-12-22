@echo off
rem Builds Lumipane: loads the VS Build Tools environment, closes a running
rem Lumipane (it locks the exe) and builds the release version.
rem "build run" opens it afterwards.
setlocal
cd /d "%~dp0"
call "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat" >nul || exit /b 1
taskkill /im Lumipane.exe /f >nul 2>&1
cargo build --release || exit /b 1
if /i "%~1"=="run" start "" "%~dp0target\release\Lumipane.exe"
