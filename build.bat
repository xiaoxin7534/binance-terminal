@echo off
rem 构建 Rust 版（Windows GNU 工具链 + 便携 MinGW）
set PATH=C:/Users/WUJUNCHAO/.rust-mingw/bin;C:/Users/WUJUNCHAO/.cargo/bin;%PATH%
set CC_x86_64_pc_windows_gnu=C:/Users/WUJUNCHAO/.rust-mingw/bin/gcc.exe
set AR_x86_64_pc_windows_gnu=C:/Users/WUJUNCHAO/.rust-mingw/bin/ar.exe
set CFLAGS_x86_64_pc_windows_gnu=--sysroot=C:/Users/WUJUNCHAO/.rust-mingw
set CXXFLAGS_x86_64_pc_windows_gnu=--sysroot=C:/Users/WUJUNCHAO/.rust-mingw
set RUSTFLAGS=-C link-arg=--sysroot=C:/Users/WUJUNCHAO/.rust-mingw
cargo build --release
if errorlevel 1 exit /b 1
if not exist dist mkdir dist
copy /Y target\release\BinanceTerminal.exe dist\ >nul
copy /Y "%USERPROFILE%\.cargo\registry\src\index.crates.io-1949cf8c6b5b557f\webview2-com-sys-0.39.1\x64\WebView2Loader.dll" dist\ >nul
echo dist\BinanceTerminal.exe ready
