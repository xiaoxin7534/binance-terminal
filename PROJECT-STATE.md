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

## 2026-12-31 · 新增 FVG 0.618 二次回踩警报（全市场扫描）

需求：行情图里价格两次触摸 FVG 的 0.618 位 → 给所有品种做双向警报，100% 高效率扫描并提醒。

- 后端新增 `src/fvgscan.rs`：全市场（现货 + 永续，约 1785 个交易对）后台扫描。
  - FVG 规则与 `fvg-ind.js` 一致（Full Fill 失效）；镜像 0.618：看涨 `top-0.618*(top-bot)`，看跌 `bot+0.618*(top-bot)`。
  - 触碰 = K 线区间进入 0.618±tol 带；离开带回回踩一侧才允许下一次计数；命中要求 touches≥2、bars_since≤3、现价未破 0.618。
  - 质量过滤：缺口高度 ≥0.5×ATR；tol = max(6%H, min(10%ATR, 15%H))；同 base 同方向按成交额去重。
  - 高效：复用 K 线缓存；`klines.rs` 加 `get_scan`（首次只拉 500 根 + 全局 10 次/秒节拍 + 扫描 TTL=0.9×周期）；
    实时价修补当前 K 线（新 K 线补一根）；每轮约 7 秒，扫描中每 1 秒滚动发布；首次建基线不提醒，新缺口才推 SSE。
  - 配置/已见缺口持久化 `cache/fvgscan.json`；周期 5m/15m/1h/4h（默认 15m）。
  - 接口：`GET/POST /api/fvgscan`；SSE `fvg`（新触发含 fresh）、`fvgp`（进度）；`/api/status` 带 fvg 摘要。
- 前端：`core/beep.js`（抽共用蜂鸣）、`views/fvgalert.js`（面板 + 角标 + toast/蜂鸣/系统通知 + 点击跳大图）、
  `core/fvg-overlay.js`（fvg618 虚线 + fvgzone 高亮框 + 标签）、`cell.js`（fvgFocus 随品种/周期清除）、
  `store.js`（fvgAlert 默认开/15m/提示音开）、`api.js`、`app.js`（SSE 接入、openFvgAlert、Esc）、`index.html`/`app.css`。
- 验证：原版 e2e 增加 2 条 FVG 警报用例（旧服务端无接口自动跳过），Rust 服务端 **55/55 通过**；
  实测 15m 全市场活跃命中约 60~70 个，过滤后新触发约 1~3 次/分钟。
- dist/BinanceTerminal.exe 与 zip 已更新。

## 2026-12-31 · FVG 警报补充：成交额排序 + 日线 1d

- 面板列表默认按 24h 成交额（流动性）从大到小排序；头部新增 `#fa-sort` 切换「成交额 ↓ / 最近回踩」，选择写入 `state.fvgAlert.sort` 并持久化。
- 扫描周期增加 `1d`（日线）：后端 `SCAN_IVS = ["5m","15m","1h","4h","1d"]`，前端 `IV_OPTS` 与面板按钮同步加 `1d`；1d 缓存 TTL≈21.6 小时（按周期刷新），当前日线用实时价修补。
- e2e 补充排序与 1d 选项断言。
- 性能修正：扫描用的过期缓存改为后台异步刷新（`klines.scan_inflight` 去重），扫描轮次始终秒级完成，不再被 3 分钟的集中回源拖成「扫描中」；
  面板在扫描期间仍显示「N 个活跃 · 周期 · 刷新中」；启动时先读服务端 `fvgscan.json` 的周期/开关再同步，避免升级后覆盖用户已选周期。

## 2027-01-01 · FVG 警报增加「距 0.618」远近排序

- 面板排序新增第三档 `dist`（`state.fvgAlert.sort` 可为 `qv | recent | dist`）：按 `|现价 - 0.618位| / 0.618位` 的百分比由近到远，距离相同再看成交额。
- 列表新增「距0.618」列（带正负号与颜色：现价在 0.618 上方 +，下方 -），面板宽度 940→1040px，9 列布局；排序按钮显示 `距0.618 ↑`。
- e2e 排序用例补充 dist 档与距离列断言；Rust 服务端 55/55 通过。dist/zip 已更新。

## 2027-01-01 · FVG 警报收敛：仅永续、只扫 1h/4h/1d、最大缺口、双向排序

- 扫描范围去掉现货：`collect_symbols` 只取 `@f` 永续合约（约 825 个），面板列表全部是永续。
- 周期收敛为 `1h / 4h / 1d`（默认 4h；旧的 5m/15m 配置自动回落到 4h，已选 1d/4h 保持）。
- 质量筛选加严：缺口高度 ≥ 0.8×ATR；同一品种同一方向只保留缺口高度最大的那个 FVG（避免小缺口刷屏）。
- 排序改为四档：成交额 / 最近回踩 / 距0.618 / 缺口；每档再点一次当前排序按钮切换升序/降序（`state.fvgAlert.dir` ±1 持久化，旧 dist 配置自动迁移为升序）。
- 列表新增「缺口」列（缺口高度占 0.618 位百分比），面板加宽到 1160px、10 列布局。
- 验证：e2e 55/55 通过（含仅永续、周期恰为 1h/4h/1d、四档双向排序、缺口列断言）；dist/zip 已更新。
