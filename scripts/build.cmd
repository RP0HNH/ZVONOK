@echo off
setlocal
cd /d "%~dp0.."
set "PATH=%CD%\tools\cmake-3.31.6-windows-x86_64\bin;%PATH%"
echo === fmt ===
cargo fmt --all -- --check || exit /b 1
echo === clippy ===
cargo clippy --workspace --all-targets --locked -- -D warnings || exit /b 1
echo === test ===
cargo test --workspace --locked || exit /b 1
echo === release build ===
cargo build --workspace --release --locked --target x86_64-pc-windows-msvc || exit /b 1
echo Готово: target\x86_64-pc-windows-msvc\release\zvonok.exe
