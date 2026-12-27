@echo off
setlocal
cd /d "%~dp0.."
if /i not "%~1"=="--built" call scripts\build.cmd || exit /b 1
set "PSModulePath=%SystemRoot%\System32\WindowsPowerShell\v1.0\Modules"
powershell.exe -NoProfile -NonInteractive -Command "& ([scriptblock]::Create([IO.File]::ReadAllText((Join-Path $PWD 'scripts\package.ps1'))))"
exit /b %errorlevel%
