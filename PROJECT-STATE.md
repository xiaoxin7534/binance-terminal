# PROJECT-STATE · Rust 版

## 2026-12-23 · 路线 A 全量重写完成（第 1 轮）

用户要求：把看盘终端用 Rust 重写（路线 A：Rust 后端 + 保留 Web 前端），全量，原版保留，新开一个版本。

- 位置：`D:/WorkBuddy AI/2026-11-06-18-03-44/binance-terminal-rs`（原版在 2026-11-04-14-18-04/binance-terminal，未改动）
- 后端：axum 0.8 + tokio + reqwest(socks5h, rustls) + tokio-tungstenite + tokio-rustls + tokio-socks，模块见 README
- 前端：原样复制 web/（index.html + assets/，含 FVG 指标与 Pine 编辑器），include_dir 内嵌进 exe
- 桌面壳：wry 0.58 (WebView2) + tao 0.38，取代 desktop.py + Chrome
- 验收：原版 e2e 53 条在 Rust 服务端上 **53/53 通过**（期间修了两处：多日分时第二段起点 1000*step；/api/sub 传空要清 depth/trades）
- 性能：冷启动 HTTP 就绪 ~0.23s（Python exe ~2.3s）；热启动 1777 行行情立刻可用；服务内存 ~35-45MB
- 产物：dist/BinanceTerminal.exe (11.5MB) + WebView2Loader.dll + dist/币安看盘终端Rust版.zip
- 构建环境：rustup gnu 工具链 + 便携 MinGW 解压到 ~/.rust-mingw（从清华 MSYS2 镜像下 gcc/binutils/libgcc 等包），
  dlltool 缺失→补 binutils；default-manifest.o→补 windows-default-manifest；stddef.h→需 `--sysroot=...`；
  rustls 需 `ring::default_provider().install_default()`；WebView2Loader.dll 必须放 exe 旁。
- 已知：WebView2 渲染进程在本沙箱里无法常驻（只验证到窗口创建 + 请求首页），需在真实桌面双击确认页面加载。

## 2026-12-23 21:30 · 补程序图标

- `app.ico`：由原版 256 图标（黄底四个菱形）用 Pillow 生成 16/24/32/48/64/128/256 多尺寸。
- `build.rs`：`winresource::WindowsResource::set_icon("app.ico").compile()` 嵌进 exe 的 `.rsrc`（已验证 7 张图都在）。
- `desktop.rs`：`ico` crate 解码 + `tao::window::Icon::from_rgba` → `with_window_icon`，日志「窗口图标已设置」。
- dist 与 zip 已重打。

## 2026-12-23 21:30 · 补程序图标

- `app.ico`：由原版 256 图标（黄底四个菱形）用 Pillow 生成 16/24/32/48/64/128/256 多尺寸。
- `build.rs`：`winresource::WindowsResource::set_icon("app.ico").compile()` 嵌进 exe 的 `.rsrc`（已验证 7 张图都在）。
- `desktop.rs`：`ico` crate 解码 + `tao::window::Icon::from_rgba` → `with_window_icon`，日志「窗口图标已设置」。
- dist 与 zip 已重打。
