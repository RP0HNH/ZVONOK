@echo off
setlocal
cd /d "%~dp0.."
call scripts\build.cmd || exit /b 1
chcp 65001 >nul
set "OUT=dist\ZVONOK-portable"
if not exist "%OUT%" mkdir "%OUT%"
copy /y "target\x86_64-pc-windows-msvc\release\zvonok.exe" "%OUT%\ZVONOK.exe" >nul || exit /b 1
copy /y "docs\БЫСТРЫЙ_СТАРТ.md" "%OUT%\README.txt" >nul || exit /b 1
copy /y "LICENSE" "%OUT%\LICENSE.txt" >nul || exit /b 1
copy /y "THIRD_PARTY_LICENSES.md" "%OUT%\THIRD_PARTY_LICENSES.txt" >nul || exit /b 1
rem Include only distribution files. Preserve the local Data folder.
tar.exe -a -cf dist\ZVONOK-portable.zip -C dist ZVONOK-portable/ZVONOK.exe ZVONOK-portable/README.txt ZVONOK-portable/LICENSE.txt ZVONOK-portable/THIRD_PARTY_LICENSES.txt || exit /b 1
echo Portable: dist\ZVONOK-portable.zip
