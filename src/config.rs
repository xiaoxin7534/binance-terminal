//! 常量、路径与代理探测（对照原版 server.py / app_paths.py）

use std::collections::HashSet;
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

pub const REST_HOST_DEFAULT: &str = "data-api.binance.vision";
pub const REST_HOST_ALT: &str = "api.binance.me";
pub const WS_HOST: &str = "data-stream.binance.vision";
pub const FAPI_HOST: &str = "www.binance.com";
pub const FWS_HOST: &str = "fstream.binance.com";
pub const FWS_PATH: &str = "/market/stream";
pub const FWS_DEPTH_PATH: &str = "/stream";
pub const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) BinanceTerminalRS/1.0";

pub const TOP_TICKER_STREAMS: usize = 260;
pub const MAX_TICKER_STREAMS: usize = 950;
pub const QUOTE_ASSETS: [&str; 2] = ["USDT", "USDC"];
pub const TICK_PUSH_INTERVAL: f64 = 0.7;
pub const FAST_TICK_INTERVAL: f64 = 0.15;
pub const TICKER_SAVE_INTERVAL: f64 = 25.0;

pub const SEED_SYMBOLS: &[&str] = &[
    "BTCUSDT", "ETHUSDT", "SOLUSDT", "BNBUSDT", "XRPUSDT", "DOGEUSDT",
    "ADAUSDT", "AVAXUSDT", "LINKUSDT", "TONUSDT", "SUIUSDT", "APTUSDT",
    "ARBUSDT", "OPUSDT", "NEARUSDT", "LTCUSDT", "DOTUSDT", "TRXUSDT",
    "1000PEPEUSDT", "WIFUSDT", "ORDIUSDT", "INJUSDT", "TIAUSDT", "SEIUSDT",
];

/// 稳定币/法币交易对：成交额虚高但没有看盘价值，从列表里剔除
pub const STABLE_BASES: &[&str] = &[
    "USDC", "FDUSD", "TUSD", "BUSD", "DAI", "USDP", "EUR", "AEUR", "GBP",
    "USDT", "USD1", "XUSD", "PYUSD", "EURI", "BRL", "TRY", "ARS", "JPY",
    "RLUSD", "USDE", "SUSDE", "USDS", "EURC", "BFUSD", "USDF", "USDG",
    "GUSD", "LUSD", "FRAX", "CRVUSD", "MIM", "USTC", "UST", "SUSD",
];

pub const NEW_GRACE: f64 = 90.0;
pub const NEW_KEEP: usize = 20;

pub fn is_stable(base: &str) -> bool {
    STABLE_BASES.contains(&base)
}

/// 数据目录：BTERM_DATA_RS / exe 旁 data-dir.txt / %LOCALAPPDATA%\BinanceTerminalRS
pub struct Paths {
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub ticker_cache: PathBuf,
    pub listing_cache: PathBuf,
    pub klines_file: PathBuf,
    pub klines_dir: PathBuf,
    pub sectors_local: PathBuf,
    pub seen_file: PathBuf,
    pub front_log: PathBuf,
    pub sectors_file: PathBuf,
    pub regions_file: PathBuf,
    pub stock_names_file: PathBuf,
    pub exe_dir: PathBuf,
}

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|x| x.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn read_data_dir_conf() -> String {
    let exe = exe_dir();
    let mut cands = vec![exe.join("data-dir.txt")];
    if let Some(parent) = exe.parent() {
        cands.push(parent.join("data-dir.txt"));
    }
    for p in cands {
        if let Ok(text) = std::fs::read_to_string(&p) {
            for line in text.lines() {
                let line = line.trim().trim_matches('"').trim_matches('\'');
                if !line.is_empty() && !line.starts_with('#') {
                    return line.to_string();
                }
            }
        }
    }
    String::new()
}

pub fn data_dir() -> PathBuf {
    let mut raw = std::env::var("BTERM_DATA_RS").unwrap_or_default().trim().to_string();
    if raw.is_empty() {
        raw = read_data_dir_conf();
    }
    if raw.is_empty() {
        let base = std::env::var("LOCALAPPDATA")
            .unwrap_or_else(|_| std::env::var("HOME").unwrap_or_else(|_| ".".into()));
        return PathBuf::from(base).join("BinanceTerminalRS");
    }
    let p = PathBuf::from(&raw);
    if p.is_absolute() { p } else { exe_dir().join(p) }
}

impl Paths {
    pub fn new() -> Self {
        let data = data_dir();
        let cache = data.join("cache");
        // 静态资源（sectors.json 等）在 web/assets/data 下；exe 同级也有个 web 目录兜底
        let web_data = if PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").exists() {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web")
        } else {
            exe_dir().join("web")
        };
        Paths {
            ticker_cache: cache.join("tickers.json"),
            listing_cache: cache.join("listing.json"),
            klines_file: cache.join("klines.json"),
            klines_dir: cache.join("klines"),
            sectors_local: cache.join("sectors.local.json"),
            seen_file: cache.join("seen.json"),
            front_log: cache.join("frontend-errors.log"),
            sectors_file: web_data.join("assets/data/sectors.json"),
            regions_file: web_data.join("assets/data/regions.json"),
            stock_names_file: web_data.join("assets/data/stock_names.json"),
            cache_dir: cache,
            data_dir: data,
            exe_dir: exe_dir(),
        }
    }
}

pub fn paths() -> &'static Paths {
    static P: OnceLock<Paths> = OnceLock::new();
    P.get_or_init(Paths::new)
}

/// SOCKS5 代理：(host, port)
pub type Proxy = (String, u16);

pub fn detect_proxy() -> Option<Proxy> {
    let mut env = std::env::var("BINANCE_PROXY").unwrap_or_default().trim().to_string();
    let mut src = "环境变量 BINANCE_PROXY".to_string();
    if env.is_empty() {
        // proxy.txt：exe 目录 → 数据目录
        let mut cands = vec![paths().exe_dir.join("proxy.txt"), paths().data_dir.join("proxy.txt")];
        // 开发时（cargo run）也看当前目录
        if let Ok(cwd) = std::env::current_dir() {
            cands.insert(0, cwd.join("proxy.txt"));
        }
        'outer: for p in cands {
            if let Ok(text) = std::fs::read_to_string(&p) {
                for line in text.lines() {
                    let line = line.trim();
                    if !line.is_empty() && !line.starts_with('#') {
                        env = line.to_string();
                        src = format!("配置文件 {}", p.display());
                        break 'outer;
                    }
                }
            }
        }
    }
    if !env.is_empty() {
        let raw = env.split("://").last().unwrap_or(&env).to_string();
        if let Some((h, p)) = raw.rsplit_once(':') {
            if let Ok(port) = p.parse::<u16>() {
                if !h.is_empty() {
                    log(&format!("使用{} 指定的代理 {}:{}", src, h, port));
                    return Some((h.to_string(), port));
                }
            }
        }
        log("BINANCE_PROXY 格式不对（要 host:port），忽略");
    }
    for port in [10808u16, 1080, 7890, 7891, 10809, 2080, 20171] {
        let addr: SocketAddr = ([127, 0, 0, 1], port).into();
        if TcpStream::connect_timeout(&addr, Duration::from_millis(350)).is_ok() {
            log(&format!("检测到本机代理 127.0.0.1:{}", port));
            return Some(("127.0.0.1".to_string(), port));
        }
    }
    None
}

/// 全局代理（启动时探测一次）
pub fn proxy() -> Option<&'static Proxy> {
    static P: OnceLock<Option<Proxy>> = OnceLock::new();
    P.get_or_init(detect_proxy).as_ref()
}

pub fn log(msg: &str) {
    use std::io::Write;
    let now = time_hms();
    let line = format!("[{}] {}\n", now, msg);
    let _ = std::io::stdout().write_all(line.as_bytes());
    let _ = std::io::stdout().flush();
    // 同时写文件（打包成无控制台窗口后只能看这里）
    if let Some(p) = LOG_FILE.get() {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

pub static LOG_FILE: OnceLock<PathBuf> = OnceLock::new();

pub fn time_hms() -> String {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = d.as_secs();
    let h = (secs / 3600) % 24;
    let m = (secs / 60) % 60;
    let s = secs % 60;
    // 本地时区（中国 +8；其他时区不关键，日志用）
    let off = 8 * 3600;
    let ls = secs + off;
    format!("{:02}:{:02}:{:02}", (ls / 3600) % 24, (ls / 60) % 60, ls % 60)
}

pub fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

pub fn now_ms() -> i64 {
    (now_secs() * 1000.0) as i64
}

/// BTCUSDC -> ("BTC","USDC")；BTCUSDT@f -> ("BTC","USDT")
pub fn split_symbol(sym: &str) -> (Option<String>, Option<String>) {
    if let Some(s) = sym.strip_suffix("@f") {
        return split_symbol(s);
    }
    for q in QUOTE_ASSETS {
        if sym.len() > q.len() && sym.ends_with(q) {
            return (Some(sym[..sym.len() - q.len()].to_string()), Some(q.to_string()));
        }
    }
    (None, None)
}

/// 从价格字符串推断显示精度：'77862.15000000' -> 2
pub fn price_dp(s: &str) -> u32 {
    match s.split_once('.') {
        None => 0,
        Some((_, frac)) => frac.trim_end_matches('0').len() as u32,
    }
}

/// 本地当天 00:00 的毫秒时间戳（东八区）
pub fn local_midnight_ms() -> i64 {
    let now = now_secs() + 8.0 * 3600.0;
    let day = (now / 86400.0).floor() * 86400.0;
    ((day - 8.0 * 3600.0) * 1000.0) as i64
}

pub fn local_day_str() -> String {
    let now = now_secs() + 8.0 * 3600.0;
    let days = (now / 86400.0).floor() as i64;
    // civil from days (Howard Hinnant)
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{:04}{:02}{:02}", y, m, d)
}

/// 一组币种（SEED_SYMBOLS）
pub fn seed_set() -> HashSet<String> {
    SEED_SYMBOLS.iter().map(|s| s.to_string()).collect()
}
