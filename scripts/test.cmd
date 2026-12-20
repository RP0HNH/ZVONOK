@echo off
setlocal
cd /d "%~dp0.."
set "PATH=%CD%\tools\cmake-3.31.6-windows-x86_64\bin;%PATH%"
cargo fmt --all -- --check || exit /b 1
cargo clippy --workspace --all-targets --locked -- -D warnings || exit /b 1
cargo test --workspace --locked || exit /b 1
