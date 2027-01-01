//! 全市场 FVG 0.618 二次回踩扫描
//!
//! 思路：复用 K 线缓存（内存 + 磁盘），用实时行情（hub.tickers）修补当前未收盘的那根，
//! 在服务端对全部永续合约按周期扫描：
//!   1. 按与前端 fvg-ind.js 完全一致的规则识别 FVG（看涨 / 看跌，Full Fill 失效）
//!   2. 取镜像斐波那契 0.618 位：看涨 top - 0.618*(top-bot)，看跌 bot + 0.618*(top-bot)
//!   3. 统计价格「回踩进入 0.618 容差带」的独立次数（必须离开带子到回踩一侧后才算下一次）
//!   4. 命中条件：FVG 仍存活、回踩次数 ≥ 2、最近一次回踩在最近 3 根内、现价没有跌破 0.618
//! 首次扫描只建立基线（不弹提醒），之后出现新的「二次回踩」才通过 SSE 推给界面。

use crate::app::app;
use crate::config::{log, now_ms, now_secs, split_symbol, QUOTE_ASSETS};
use crate::klines::{iv_ms, Bar};
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub const SCAN_IVS: [&str; 3] = ["1h", "4h", "1d"];
const LOOKBACK: usize = 500;
const FIB: f64 = 0.618;
const RECENT_BARS: usize = 3;
const ATR_LEN: usize = 14;
const PASS_GAP: f64 = 7.0;
const PROGRESS_EVERY: usize = 100;
const CONCURRENCY: usize = 8;
const SEEN_KEEP_MS: i64 = 14 * 24 * 3600 * 1000;

/// 纯稳定币 / 法币锚定币作为 base 的交易对不扫（USDCUSDT 之类没有看盘价值）；
/// 法币（EUR/GBP/JPY 等）保留，因为汇率合约也是可交易的品种。
const STABLE_COIN_BASES: &[&str] = &[
    "USDC", "FDUSD", "TUSD", "BUSD", "DAI", "USDP", "USDT", "USD1", "XUSD", "PYUSD",
    "EURI", "RLUSD", "USDE", "SUSDE", "USDS", "EURC", "BFUSD", "USDF", "USDG", "GUSD",
    "LUSD", "FRAX", "CRVUSD", "MIM", "USTC", "UST", "SUSD",
];

#[derive(Clone)]
pub struct FvgConfig {
    pub on: bool,
    pub iv: String,
}

impl Default for FvgConfig {
    fn default() -> Self {
        FvgConfig { on: true, iv: "4h".to_string() }
    }
}

pub struct FvgState {
    pub cfg: FvgConfig,
    pub hits: Vec<Value>,
    pub ts: f64,
    pub done: usize,
    pub total: usize,
    pub scanning: bool,
    pub baseline: bool,
    pub seen: HashMap<String, i64>,
    pub last_pass: f64,
    pub gen: u64,
    /// 每个品种最近一次扫描到的命中；一轮扫描过程中按品种滚动更新，便于边扫边推
    pub per_sym: HashMap<String, Vec<Hit>>,
}

fn state_file() -> std::path::PathBuf {
    crate::config::paths().cache_dir.join("fvgscan.json")
}

fn valid_iv(iv: &str) -> bool {
    SCAN_IVS.contains(&iv)
}

impl FvgState {
    pub fn load() -> Self {
        let mut cfg = FvgConfig::default();
        let mut seen: HashMap<String, i64> = HashMap::new();
        if let Ok(text) = std::fs::read_to_string(state_file()) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if let Some(on) = v.get("on").and_then(|x| x.as_bool()) {
                    cfg.on = on;
                }
                if let Some(iv) = v.get("iv").and_then(|x| x.as_str()) {
                    if valid_iv(iv) {
                        cfg.iv = iv.to_string();
                    }
                }
                if let Some(m) = v.get("seen").and_then(|x| x.as_object()) {
                    for (k, t) in m {
                        if let Some(ts) = t.as_i64() {
                            seen.insert(k.clone(), ts);
                        }
                    }
                }
            }
        }
        FvgState {
            cfg,
            hits: Vec::new(),
            ts: 0.0,
            done: 0,
            total: 0,
            scanning: false,
            baseline: true,
            seen,
            last_pass: 0.0,
            gen: 0,
            per_sym: HashMap::new(),
        }
    }

    fn payload(&self) -> Value {
        json!({
            "on": self.cfg.on,
            "iv": self.cfg.iv,
            "ivs": SCAN_IVS,
            "ts": self.ts,
            "scanning": self.scanning,
            "done": self.done,
            "total": self.total,
            "hits": self.hits,
        })
    }

    fn save(&mut self) {
        let cutoff = now_ms() - SEEN_KEEP_MS;
        self.seen.retain(|_, t| *t >= cutoff);
        if self.seen.len() > 12000 {
            let mut items: Vec<(String, i64)> = self.seen.drain().collect();
            items.sort_by(|a, b| b.1.cmp(&a.1));
            items.truncate(8000);
            for (k, t) in items {
                self.seen.insert(k, t);
            }
        }
        let body = json!({
            "on": self.cfg.on,
            "iv": self.cfg.iv,
            "seen": self.seen,
        });
        let p = state_file();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = p.with_extension("json.tmp");
        if std::fs::write(&tmp, body.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

/// GET /api/fvgscan
pub fn state_json() -> Value {
    app().fvg.lock().unwrap().payload()
}

/// POST /api/fvgscan {on?, interval?}
pub fn set_config(on: Option<bool>, iv: Option<String>) -> Value {
    let mut st = app().fvg.lock().unwrap();
    let mut changed = false;
    if let Some(v) = on {
        if st.cfg.on != v {
            st.cfg.on = v;
            st.gen += 1;
            st.hits.clear();
            st.ts = 0.0;
            st.done = 0;
            st.total = 0;
            st.scanning = false;
            st.baseline = true;
            st.last_pass = 0.0;
            st.per_sym.clear();
            changed = true;
        }
    }
    if let Some(v) = iv {
        if valid_iv(&v) && st.cfg.iv != v {
            st.cfg.iv = v;
            st.gen += 1;
            st.hits.clear();
            st.ts = 0.0;
            st.done = 0;
            st.total = 0;
            st.scanning = false;
            st.baseline = true;
            st.last_pass = 0.0;
            st.per_sym.clear();
            changed = true;
        }
    }
    if changed {
        st.save();
        log(&format!("FVG 扫描配置：on={} iv={}", st.cfg.on, st.cfg.iv));
    }
    st.payload()
}

#[derive(Clone)]
struct SymInfo {
    perp: bool,
    sym: String,
    base: String,
    qv: f64,
}

#[derive(Clone, Serialize)]
pub struct Hit {
    pub s: String,
    pub b: String,
    pub mkt: &'static str,
    pub iv: String,
    pub dir: &'static str,
    pub level: f64,
    pub top: f64,
    pub bot: f64,
    pub start: i64,
    pub end: i64,
    pub touches: u32,
    pub last_touch: i64,
    pub bars_since: i64,
    pub price: f64,
    pub qv: f64,
    pub tol: f64,
    pub gap_pct: f64,
    pub at: i64,
}

impl Hit {
    fn key(&self) -> String {
        format!("{}|{}|{}|{}", self.s, self.iv, self.dir, self.start)
    }
}

struct Fvg {
    start: usize,
    end: usize,
    top: f64,
    bot: f64,
    bull: bool,
}

fn atr_last(bars: &[Bar], len: usize) -> f64 {
    let n = bars.len();
    if n == 0 {
        return 0.0;
    }
    let mut tr = vec![0.0f64; n];
    for i in 0..n {
        if i == 0 {
            tr[i] = bars[i][2] - bars[i][3];
        } else {
            let pc = bars[i - 1][4];
            tr[i] = (bars[i][2] - bars[i][3])
                .max((bars[i][2] - pc).abs())
                .max((bars[i][3] - pc).abs());
        }
    }
    let lf = len as f64;
    let mut prev: Option<f64> = None;
    let mut out = 0.0;
    for i in 0..n {
        if i + 1 < len {
            continue;
        }
        if prev.is_none() {
            let s: f64 = tr[i + 1 - len..=i].iter().sum();
            prev = Some(s / lf);
        } else {
            prev = Some((prev.unwrap() * (lf - 1.0) + tr[i]) / lf);
        }
        out = prev.unwrap();
    }
    out
}

/// 与前端 fvg-ind.js 的 IND.detectFVG 一致：minAtrMult=0，Full Fill 失效
fn detect_fvg(bars: &[Bar]) -> Vec<Fvg> {
    let n = bars.len();
    let mut out: Vec<Fvg> = Vec::new();
    for i in 2..n {
        let c = &bars[i];
        let p2 = &bars[i - 2];
        let bull_gap = c[3] - p2[2];
        if bull_gap > 0.0 {
            out.push(Fvg { start: i - 2, end: i, top: c[3], bot: p2[2], bull: true });
        }
        let bear_gap = p2[3] - c[2];
        if bear_gap > 0.0 {
            out.push(Fvg { start: i - 2, end: i, top: p2[3], bot: c[2], bull: false });
        }
    }
    out
}

fn check_fvg(f: &Fvg, bars: &[Bar], atr_last: f64, iv: &str, sym: &str, base: &str, mkt: &'static str, qv: f64) -> Option<Hit> {
    let n = bars.len();
    let last = n - 1;
    let h = f.top - f.bot;
    if !(h > 0.0) {
        return None;
    }
    // 只保留足够大的缺口：高度至少 0.8 倍 ATR，过滤掉贴着价格噪声的微小缺口
    if atr_last > 0.0 && h < atr_last * 0.8 {
        return None;
    }
    let level = if f.bull { f.top - FIB * h } else { f.bot + FIB * h };
    // 容差带：缺口高度的 6%~15%，ATR 只用来放大但不允许超过缺口的 15%
    let tol = (h * 0.06).max((atr_last * 0.10).min(h * 0.15));
    if !(tol > 0.0) {
        return None;
    }

    let mut armed = true;
    let mut touches: u32 = 0;
    let mut last_touch: Option<usize> = None;
    for j in (f.end + 1)..n {
        let c = &bars[j];
        // 完全回补缺口即失效，之后不再统计
        if (f.bull && c[3] <= f.bot) || (!f.bull && c[2] >= f.top) {
            break;
        }
        let in_band = c[2] >= level - tol && c[3] <= level + tol;
        if in_band {
            if armed {
                touches += 1;
                last_touch = Some(j);
                armed = false;
            }
        } else if f.bull {
            // 回到带子上方才算「离开」，才允许下一次回踩计数；跌破带子则等待重新站回上方
            if c[3] > level + tol {
                armed = true;
            } else if c[2] < level - tol {
                armed = false;
            }
        } else {
            // 看跌缺口：回到带子下方才算离开
            if c[2] < level - tol {
                armed = true;
            } else if c[3] > level + tol {
                armed = false;
            }
        }
    }

    if touches < 2 {
        return None;
    }
    let lt = last_touch?;
    let bars_since = (last - lt) as i64;
    if bars_since > RECENT_BARS as i64 {
        return None;
    }
    let cl = bars[last][4];
    if f.bull && cl < level - tol {
        return None;
    }
    if !f.bull && cl > level + tol {
        return None;
    }

    Some(Hit {
        s: if mkt == "perp" { format!("{}@f", sym) } else { sym.to_string() },
        b: base.to_string(),
        mkt,
        iv: iv.to_string(),
        dir: if f.bull { "bull" } else { "bear" },
        level,
        top: f.top,
        bot: f.bot,
        start: bars[f.start][0] as i64,
        end: bars[f.end][0] as i64,
        touches,
        last_touch: bars[lt][0] as i64,
        bars_since,
        price: cl,
        qv,
        tol,
        gap_pct: if level > 0.0 { h / level * 100.0 } else { 0.0 },
        at: now_ms(),
    })
}

async fn scan_one(info: &SymInfo, iv: &str) -> Vec<Hit> {
    let a = app();
    let mut bars = match a.klines.get_scan(&a.http, info.perp, &info.sym, iv, LOOKBACK).await {
        Ok(b) => b,
        Err(_) => return Vec::new(),
    };
    if bars.len() < 30 {
        return Vec::new();
    }

    // 用实时价修补当前未收盘的 K 线：新 K 线还没出现在缓存里就补一根，否则更新高开低收
    let key = if info.perp { format!("{}@f", info.sym) } else { info.sym.clone() };
    let live = {
        let t = a.hub.tickers.read().unwrap();
        t.get(&key).map(|x| (x.l, x.ts, x.qv))
    };
    let mut qv = info.qv;
    if let Some((l, ts, tqv)) = live {
        if tqv > 0.0 {
            qv = tqv;
        }
        if l > 0.0 && now_secs() - ts < 30.0 {
            let step = iv_ms(iv) as i64;
            if step > 0 {
                let cur_open = (now_ms() / step) * step;
                let last_t = bars[bars.len() - 1][0] as i64;
                if cur_open > last_t {
                    bars.push([cur_open as f64, l, l, l, l, 0.0, 0.0, 0.0]);
                } else if cur_open == last_t {
                    let b = bars.last_mut().unwrap();
                    b[4] = l;
                    if l > b[2] {
                        b[2] = l;
                    }
                    if l < b[3] {
                        b[3] = l;
                    }
                }
            }
        }
    }

    let atr = atr_last(&bars, ATR_LEN);
    let mkt = if info.perp { "perp" } else { "spot" };
    // 同一品种同一方向只保留「最大的那个 FVG 缺口」（按缺口高度比较），避免小缺口刷屏
    let mut best_bull: Option<Hit> = None;
    let mut best_bear: Option<Hit> = None;
    for f in detect_fvg(&bars) {
        if let Some(h) = check_fvg(&f, &bars, atr, iv, &info.sym, &info.base, mkt, qv) {
            let slot = if h.dir == "bull" { &mut best_bull } else { &mut best_bear };
            let replace = match slot {
                Some(old) => (h.top - h.bot) > (old.top - old.bot),
                None => true,
            };
            if replace {
                *slot = Some(h);
            }
        }
    }
    let mut hits = Vec::new();
    if let Some(h) = best_bull {
        hits.push(h);
    }
    if let Some(h) = best_bear {
        hits.push(h);
    }
    hits
}

fn collect_symbols() -> Vec<SymInfo> {
    let t = app().hub.tickers.read().unwrap();
    let mut out: Vec<SymInfo> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (key, v) in t.iter() {
        // 只扫永续合约（hub 里永续的 key 带 @f 后缀），现货不进警报
        if !key.ends_with("@f") {
            continue;
        }
        let sym = key[..key.len() - 2].to_string();
        if sym.is_empty() || sym.contains('@') {
            continue;
        }
        let (base, quote) = match split_symbol(&sym) {
            (Some(b), Some(q)) => (b, q),
            _ => continue,
        };
        if !QUOTE_ASSETS.contains(&quote.as_str()) {
            continue;
        }
        if STABLE_COIN_BASES.contains(&base.as_str()) {
            continue;
        }
        let k = format!("f|{}", sym);
        if !seen.insert(k) {
            continue;
        }
        out.push(SymInfo { perp: true, sym, base, qv: v.qv });
    }
    out.sort_by(|a, b| b.qv.partial_cmp(&a.qv).unwrap_or(std::cmp::Ordering::Equal));
    out
}

fn merge_hits(per_sym: &HashMap<String, Vec<Hit>>) -> Vec<Hit> {
    let mut all: Vec<Hit> = per_sym.values().flatten().cloned().collect();
    // 同一 base 同一方向只保留成交额最大的那个（USDT / USDC 永续对不重复提醒）
    all.sort_by(|a, b| b.qv.partial_cmp(&a.qv).unwrap_or(std::cmp::Ordering::Equal));
    let mut uniq: HashSet<(String, &'static str)> = HashSet::new();
    all.retain(|h| uniq.insert((h.b.clone(), h.dir)));
    all
}

/// 把当前 per_sym 的合并结果发布给界面；返回 true 表示配置已变（本轮作废）
fn publish(gen: u64, baseline_pass: bool, final_pass: bool, done: usize, total: usize, iv: &str, now: f64) -> bool {
    let mut fresh: Vec<Hit> = Vec::new();
    let mut payload;
    let active;
    {
        let mut st = app().fvg.lock().unwrap();
        if st.gen != gen {
            st.scanning = false;
            return true;
        }
        let all = merge_hits(&st.per_sym);
        if baseline_pass {
            if final_pass {
                for h in &all {
                    st.seen.entry(h.key()).or_insert_with(now_ms);
                }
            }
        } else {
            for h in &all {
                let k = h.key();
                if !st.seen.contains_key(&k) {
                    st.seen.insert(k, now_ms());
                    fresh.push(h.clone());
                }
            }
        }
        active = all.len();
        st.hits = all.iter().map(|h| json!(h)).collect();
        st.done = done;
        st.total = total;
        if final_pass {
            st.scanning = false;
            st.baseline = false;
            st.ts = now;
            st.last_pass = now;
            st.save();
        } else {
            st.scanning = true;
            if !fresh.is_empty() {
                st.save();
            }
        }
        payload = st.payload();
    }
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("fresh".to_string(), json!(fresh));
    }
    app().hub.broadcast(json!({"t": "fvg", "d": payload}));
    if !fresh.is_empty() {
        log(&format!("FVG 0.618 二次回踩：新触发 {} 个（{}），当前活跃 {} 个", fresh.len(), iv, active));
    }
    false
}

async fn run_pass(iv: &str, gen: u64) {
    let syms = collect_symbols();
    if syms.is_empty() {
        return;
    }
    let total = syms.len();
    let baseline_pass = {
        let mut st = app().fvg.lock().unwrap();
        if st.gen != gen {
            return;
        }
        st.scanning = true;
        st.total = total;
        st.done = 0;
        st.baseline
    };
    app().hub.broadcast(json!({"t": "fvgp", "d": {"done": 0, "total": total, "iv": iv}}));

    let mut done = 0usize;
    let mut aborted = false;
    let mut last_pub = now_secs();
    let mut scanned: HashSet<String> = HashSet::with_capacity(total);
    {
        let mut stream = futures_util::stream::iter(syms.into_iter().map(|info| {
            let iv = iv.to_string();
            async move {
                let hits = scan_one(&info, &iv).await;
                (info, hits)
            }
        }))
        .buffer_unordered(CONCURRENCY);

        while let Some((info, hits)) = stream.next().await {
            let key = if info.perp { format!("{}@f", info.sym) } else { info.sym.clone() };
            scanned.insert(key.clone());
            {
                let mut st = app().fvg.lock().unwrap();
                if st.gen != gen {
                    st.scanning = false;
                    aborted = true;
                    break;
                }
                st.per_sym.insert(key, hits);
            }
            done += 1;
            if done % PROGRESS_EVERY == 0 || done == total {
                {
                    let mut st = app().fvg.lock().unwrap();
                    if st.gen != gen {
                        st.scanning = false;
                        aborted = true;
                        break;
                    }
                    st.done = done;
                }
                app().hub.broadcast(json!({"t": "fvgp", "d": {"done": done, "total": total, "iv": iv}}));
            }
            let now = now_secs();
            if done < total && now - last_pub >= 1.0 {
                if publish(gen, baseline_pass, false, done, total, iv, now) {
                    aborted = true;
                    break;
                }
                last_pub = now;
            }
        }
    }
    if aborted {
        return;
    }
    {
        let mut st = app().fvg.lock().unwrap();
        if st.gen != gen {
            st.scanning = false;
            return;
        }
        st.per_sym.retain(|k, _| scanned.contains(k));
    }
    publish(gen, baseline_pass, true, total, total, iv, now_secs());
}

pub async fn scanner_worker() {
    tokio::time::sleep(std::time::Duration::from_secs(12)).await;
    loop {
        let (on, iv, gen, baseline, last_pass) = {
            let st = app().fvg.lock().unwrap();
            (st.cfg.on, st.cfg.iv.clone(), st.gen, st.baseline, st.last_pass)
        };
        if !on {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            continue;
        }
        let now = now_secs();
        let gap = if baseline { 1.0 } else { PASS_GAP };
        if now - last_pass < gap {
            tokio::time::sleep(std::time::Duration::from_millis(700)).await;
            continue;
        }
        run_pass(&iv, gen).await;
        // 用户刚操作过界面时让一让
        if crate::app::user_busy(1.5) {
            tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        }
    }
}

/// 给 /api/status 用
pub fn summary() -> Value {
    let st = app().fvg.lock().unwrap();
    json!({
        "on": st.cfg.on,
        "iv": st.cfg.iv,
        "hits": st.hits.len(),
        "scanning": st.scanning,
        "done": st.done,
        "total": st.total,
        "ts": st.ts,
    })
}
