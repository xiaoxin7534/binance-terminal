# 币安看盘终端 · Rust 版

原 Python 版（`D:\WorkBuddy AI\2026-11-04-14-18-04\binance-terminal`）的完整 Rust 重写（路线 A）：
**Rust 后端 + 原 Web 前端（TradingView Lightweight Charts）+ WebView2 桌面窗口**。
接口契约与原版 `/api/*` 完全一致，前端一行未改（直接复用原项目的 `index.html` + `assets/`），
原项目保持原样未动。

## 目录

```
src/
  main.rs      入口：--server / 桌面模式；绑定端口（被占用自动 +1）
  config.rs    常量、数据目录、代理探测、split_symbol / price_dp
  http.rs      reqwest（直连 + socks5h）+ 缓存 + 同 key 去重 + 合约直连探测
  ws.rs        tokio-tungstenite + tokio-rustls + tokio-socks：
               现货流 / 合约流 / 合约盘口流（含自动重连、订阅对账、ping）
  hub.rs       tickers / dirty / SSE 客户端 / 涨速 / 订阅集合 / 快照落盘
  klines.rs    K 线内存+磁盘分片缓存、增量补、并发去重、预取、saver
  meta.rs      板块 / 股票市场 / 上架时间 / 已见品种 / 自动归类
  app.rs       全局 App、推送循环、资金费率、启动预热、外汇轮询、后台任务
  api.rs       axum 路由（/api/* + SSE + 内嵌静态资源）
  desktop.rs   wry(WebView2) + tao 窗口
web/           前端（复制自原项目，含 assets/data/*.json 与 fvg.pine）
dist/          发布产物：BinanceTerminal.exe + WebView2Loader.dll
```

## 运行

- 桌面版：双击 `dist/BinanceTerminal.exe`（同目录必须有 `WebView2Loader.dll`；Win10/11 自带 WebView2 运行时）。
- 服务模式：`BinanceTerminal.exe --server --port 8848 [--open]`，浏览器开 `http://127.0.0.1:8848/`。
- 代理：同原版 —— `BINANCE_PROXY=host:port` 环境变量 / exe 旁 `proxy.txt` / 自动探测 10808 等端口。
- 数据目录：默认 `%LOCALAPPDATA%\BinanceTerminalRS`（与原版分开，不污染原缓存）；
  可用 `BTERM_DATA_RS` 或 exe 旁 `data-dir.txt` 挪走。日志在 `<数据目录>/app.log`。

## 与原 Python 版的关系

| 项 | Python 版 | Rust 版 |
|---|---|---|
| 后端 | server.py 3041 行 | src/*.rs（axum + tokio + reqwest + tokio-tungstenite） |
| 桌面壳 | PyInstaller + 本机 Chrome `--app` | 进程内服务 + WebView2（wry/tao），不依赖 Chrome |
| 前端 | index.html + assets/ | **完全相同**（原样复制） |
| 冷启动到 HTTP 就绪 | ~2.3s | **~0.23s** |
| 内存（服务） | ~150MB+ | ~35-45MB |
| 打包 | 8.7MB exe | 11.5MB exe + 160KB WebView2Loader.dll |

功能对齐：行情流三路（现货/合约/盘口）、K 线缓存与预取、全量/合约 REST 补录、外汇轮询、
资金费率、板块/股票市场/上架时间/新币通知、自动归类、SSE 推送、全部 /api 接口。
原版 e2e 套件（55 条，含新增 FVG 警报 2 条）在 Rust 服务端上 **55/55 通过**。

## 构建（Windows GNU 工具链）

本机没有 MSVC，使用 rustup 的 `x86_64-pc-windows-gnu` + 便携 MinGW（gcc / binutils / libgcc，
解压在 `C:\Users\WUJUNCHAO\.rust-mingw`）。构建前设置：

```bat
set PATH=C:\Users\WUJUNCHAO\.rust-mingw\bin;C:\Users\WUJUNCHAO\.cargo\bin;%PATH%
set CC_x86_64_pc_windows_gnu=C:/Users/WUJUNCHAO/.rust-mingw/bin/gcc.exe
set AR_x86_64_pc_windows_gnu=C:/Users/WUJUNCHAO/.rust-mingw/bin/ar.exe
set CFLAGS_x86_64_pc_windows_gnu=--sysroot=C:/Users/WUJUNCHAO/.rust-mingw
set CXXFLAGS_x86_64_pc_windows_gnu=--sysroot=C:/Users/WUJUNCHAO/.rust-mingw
set RUSTFLAGS=-C link-arg=--sysroot=C:/Users/WUJUNCHAO/.rust-mingw
cargo build --release
```

打包时把 `webview2-com-sys` 里的 `x64/WebView2Loader.dll` 复制到 exe 同目录（见 `build.bat`）。

## 已知说明

- 图标：`app.ico`（由原版 256 图标生成的 16~256 多尺寸）通过 `build.rs` + winresource 嵌进 exe 资源，
  同时用 tao `with_window_icon` 设为窗口/任务栏图标。
- 桌面窗口在本沙箱里只验证到「窗口创建 + WebView2 请求首页」，WebView2 渲染进程在沙箱内无法常驻，
  页面完整加载需在真实桌面双击验证；服务模式 + 浏览器已用 e2e 全面验证。
- 前端仍用 Lightweight Charts；FVG 指标与 Pine 脚本编辑器与原版一致。
- 首次启动没有行情快照时会等行情流/合约 REST 补录（几秒），之后启动直接命中本地快照。

## FVG 0.618 二次回踩警报（Rust 版新增）

顶栏「FVG 警报」：服务端在后台扫描**全部永续合约**（约 825 个交易对，不含现货），
识别「价格两次回踩 / 反弹到 FVG 的 0.618 位」的形态，多头（看涨 FVG → 做多）与空头（看跌 FVG → 做空）都覆盖。

- 算法（`src/fvgscan.rs`，与前端 `fvg-ind.js` 同规则）：FVG 识别 + Full Fill 失效；镜像 0.618 位
  （看涨 `top - 0.618*(top-bot)`，看跌 `bot + 0.618*(top-bot)`）；回踩进入 0.618 容差带计一次，
  必须回到回踩一侧后才允许下一次计数；命中条件 = FVG 仍存活 + 回踩 ≥ 2 次 + 最近回踩在 3 根内 + 现价未跌破 0.618。
  质量过滤：缺口高度 ≥ 0.8×ATR，容差带为缺口高度的 6%~15%；同一品种同方向只保留**最大的那个 FVG 缺口**；同一 base 同方向只保留成交额最大的市场（不重复提醒）。
- 高效扫描：复用 `klines` 内存/磁盘缓存，扫描缓存按周期刷新（15m 约 13.5 分钟才回源一次），
  当前未收盘 K 线用 `hub.tickers` 实时价修补/补一根，无需逐币高频打 REST；
  真正回源时走全局节拍（约 10 次/秒，首次拉 500 根），轮次约 7 秒一轮、扫描过程滚动发布结果。
- 周期：只保留 **1h / 4h / 1d** 三档（默认 4h），配置与已提醒缺口持久化在 `cache/fvgscan.json`。
- 接口：`GET /api/fvgscan` 返回 `{on, iv, ts, scanning, done, total, hits}`；`POST /api/fvgscan {on?, interval?}` 改配置。
  新触发通过 SSE `{t:"fvg", d:{..., fresh:[...]}}` 推送，扫描进度 `{t:"fvgp", ...}`。
- 界面：`views/fvgalert.js` 面板（活跃列表、方向/0.618 位/回踩次数/周期/现价/成交额/最近回踩）；列表带「缺口」「距0.618」列；排序支持 **成交额 / 最近回踩 / 距0.618 / 缺口** 四档，**每档再点一次当前排序按钮即可切换升序/降序**（默认：成交额↓、最近回踩↓、距0.618↑、缺口↓），排序与方向持久化；
  顶栏角标显示活跃数；新触发 = 页面提示（带「看大图」）+ 蜂鸣 + 可选系统通知；同一缺口只在首次达成二次回踩时提醒。
  点任意一行 → 大图切到警报周期并画出该缺口的 0.618 虚线与高亮框（`cell.setFvgFocus` / overlay `fvg618`+`fvgzone`）。
