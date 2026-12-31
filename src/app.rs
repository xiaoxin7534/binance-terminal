//! 应用状态 + 后台任务（推送 / 资金费率 / 启动预热 / 外汇轮询 / 归类 / 上架时间）

use crate::config::{self, log, now_ms, now_secs, split_symbol, QUOTE_ASSETS};
use crate::fvgscan::FvgState;
use crate::http::Http;
use crate::hub::{Hub, Ticker};
use crate::klines::Klines;
use crate::meta::{classify_bases, Meta, SECTOR_ORDER};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;

#[derive(Clone)]
pub struct Funding {
    pub fr: f64,
    pub nft: i64,
    pub mp: f64,
    pub ip: f64,
}

pub struct App {
    pub http: Arc<Http>,
    pub hub: Arc<Hub>,
    pub meta: Meta,
    pub klines: Arc<Klines>,
    pub funding: Mutex<HashMap<String, Funding>>,
    pub perp_cache: Mutex<HashMap<String, (f64, Value)>>,
    pub intraday_cache: Mutex<HashMap<String, (f64, Value)>>,
    pub front_log_seen: Mutex<HashMap<String, f64>>,
    pub last_user_req: AtomicU64,
    pub fut_state: AsyncMutex<String>,
    pub fut_depth_state: AsyncMutex<String>,
    pub fx_symbols: Mutex<Vec<String>>,
    pub fvg: Mutex<FvgState>,
}

static APP: OnceLock<Arc<App>> = OnceLock::new();

pub fn app() -> &'static Arc<App> {
    APP.get().expect("app not initialized")
}

pub fn init_app() -> Arc<App> {
    let http = Arc::new(Http::new(config::proxy().cloned()));
    let a = Arc::new(App {
        http,
        hub: Arc::new(Hub::new()),
        meta: Meta::new(),
        klines: Arc::new(Klines::new()),
        funding: Mutex::new(HashMap::new()),
        perp_cache: Mutex::new(HashMap::new()),
        intraday_cache: Mutex::new(HashMap::new()),
        front_log_seen: Mutex::new(HashMap::new()),
        last_user_req: AtomicU64::new(0),
        fut_state: AsyncMutex::new("init".to_string()),
        fut_depth_state: AsyncMutex::new("init".to_string()),
        fx_symbols: Mutex::new(Vec::new()),
        fvg: Mutex::new(FvgState::load()),
    });
    let _ = APP.set(a.clone());
    a
}

pub fn touch_user() {
    if let Some(a) = APP.get() {
        a.last_user_req.store(now_ms() as u64, Ordering::Relaxed);
    }
}

/// 最近 secs 秒内有没有用户请求（后台预取/归类让路用）
pub fn user_busy(secs: f64) -> bool {
    match APP.get() {
        None => false,
        Some(a) => {
            let last = a.last_user_req.load(Ordering::Relaxed) as f64 / 1000.0;
            now_secs() - last < secs
        }
    }
}

/* ------------------------------------------------------------------ 推送循环 */

fn tick_row(hub: &Hub, sym: &str) -> Option<Value> {
    let t = hub.tickers.read().unwrap();
    let v = t.get(sym)?;
    let spd = (hub.speed(sym, v.l) * 1000.0).round() / 1000.0;
    Some(json!([sym, v.l, v.chgp, v.h, v.lo, v.v, v.qv, spd]))
}

pub async fn push_loop() {
    let a = app();
    let hub = &a.hub;
    let mut last_save = now_secs();
    let mut last_rebalance = now_secs();
    let mut last_snap = now_secs();
    let mut last_kl_save = now_secs();
    let mut last_slow = 0.0f64;
    loop {
        tokio::time::sleep(Duration::from_secs_f64(config::FAST_TICK_INTERVAL)).await;
        let now = now_secs();
        // 焦点品种高频推
        let fast: Vec<Value> = {
            let dirty: Vec<String> = hub.dirty.lock().unwrap().iter().cloned().collect();
            let explicit = hub.explicit.read().unwrap();
            dirty
                .iter()
                .filter(|s| explicit.contains(*s))
                .filter_map(|s| tick_row(hub, s))
                .collect()
        };
        if !fast.is_empty() {
            hub.broadcast(json!({"t": "tk", "d": fast}));
        }
        if now - last_slow < config::TICK_PUSH_INTERVAL {
            continue;
        }
        last_slow = now;
        let batch: Vec<Value> = {
            let mut d = hub.dirty.lock().unwrap();
            let syms: Vec<String> = d.iter().cloned().collect();
            d.clear();
            syms.iter().filter_map(|s| tick_row(hub, s)).collect()
        };
        if !batch.is_empty() {
            hub.broadcast(json!({"t": "tk", "d": batch}));
        }
        if now - last_snap > 10.0 {
            last_snap = now;
            let snap: HashMap<String, f64> = hub.tickers.read().unwrap().iter().map(|(k, v)| (k.clone(), v.l)).collect();
            let mut snaps = hub.snaps.lock().unwrap();
            snaps.push_back(snap);
            while snaps.len() > 7 {
                snaps.pop_front();
            }
        }
        if now - last_save > config::TICKER_SAVE_INTERVAL {
            last_save = now;
            hub.save_cache();
        }
        if now - last_kl_save > 120.0 {
            last_kl_save = now;
            a.klines.mark_all_dirty();
        }
        if now - last_rebalance > 120.0 {
            last_rebalance = now;
            hub.rebalance();
        }
    }
}

/* ------------------------------------------------------------------ 资金费率 */

pub fn funding_of(sym: &str) -> Option<Funding> {
    let key = sym.strip_suffix("@f").unwrap_or(sym);
    app().funding.lock().unwrap().get(key).cloned()
}

pub async fn funding_worker() {
    tokio::time::sleep(Duration::from_secs(5)).await;
    loop {
        match app().http.cached_fapi("/fapi/v1/premiumIndex", 25.0, 40).await {
            Ok(body) => {
                if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&body) {
                    let mut changed: Vec<Value> = Vec::new();
                    {
                        let mut f = app().funding.lock().unwrap();
                        for m in &arr {
                            let sym = match m.get("symbol").and_then(|x| x.as_str()) {
                                Some(s) if !s.is_empty() => s.to_string(),
                                _ => continue,
                            };
                            let fr = m.get("lastFundingRate").and_then(|x| x.as_str()).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
                            let nft = m.get("nextFundingTime").and_then(|x| x.as_i64()).unwrap_or(0);
                            let mp = m.get("markPrice").and_then(|x| x.as_str()).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
                            let ip = m.get("indexPrice").and_then(|x| x.as_str()).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
                            let old = f.get(&sym).cloned();
                            f.insert(sym.clone(), Funding { fr, nft, mp, ip });
                            if old.map(|o| o.fr != fr || o.nft != nft).unwrap_or(true) {
                                changed.push(json!([format!("{}@f", sym), ((fr * 100.0) * 1e6).round() / 1e6, nft]));
                            }
                        }
                    }
                    if !changed.is_empty() {
                        app().hub.broadcast(json!({"t": "fund", "d": changed}));
                    }
                }
            }
            Err(e) => log(&format!("资金费率获取失败: {}", e)),
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}

/* ------------------------------------------------------------------ 启动预热 */

pub async fn bootstrap_market() {
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let body = match app().http.cached_get("/api/v3/ticker/24hr", 1800.0, 90).await {
        Ok(b) => b,
        Err(e) => {
            log(&format!("全量行情预热失败: {}", e));
            return;
        }
    };
    let raw: Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(_) => return,
    };
    let arr = match raw.as_array() {
        Some(a) => a,
        None => return,
    };
    let mut added = 0usize;
    let ts = now_secs();
    {
        let mut t = app().hub.tickers.write().unwrap();
        for row in arr {
            let sym = row.get("symbol").and_then(|x| x.as_str()).unwrap_or("");
            let (base, _q) = split_symbol(sym);
            if base.is_none() {
                continue;
            }
            let qv = row.get("quoteVolume").and_then(|x| x.as_str()).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
            if qv < 1000.0 {
                continue;
            }
            let last_s = row.get("lastPrice").and_then(|x| x.as_str()).unwrap_or("");
            let last: f64 = match last_s.parse() {
                Ok(v) => v,
                Err(_) => continue,
            };
            let op: f64 = row.get("openPrice").and_then(|x| x.as_str()).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
            let op = if op == 0.0 { last } else { op };
            let fnum = |k: &str| row.get(k).and_then(|x| x.as_str()).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
            if !t.contains_key(sym) {
                t.insert(
                    sym.to_string(),
                    Ticker {
                        l: last,
                        chgp: if op != 0.0 { (last - op) / op * 100.0 } else { 0.0 },
                        h: fnum("highPrice"),
                        lo: fnum("lowPrice"),
                        v: fnum("volume"),
                        qv,
                        o: op,
                        dp: config::price_dp(last_s),
                        ts,
                        mkt: None,
                    },
                );
                added += 1;
            }
        }
    }
    log(&format!("全量行情预热：新增 {} 个交易对（共 {}）", added, app().hub.tickers.read().unwrap().len()));
}

fn futures_rest_row(t: &Value) -> Option<Value> {
    let sym = t.get("symbol").and_then(|x| x.as_str()).unwrap_or("");
    let (base, quote) = split_symbol(sym);
    let (base, quote) = (base?, quote?);
    if !base.is_empty() && !QUOTE_ASSETS.contains(&quote.as_str()) {
        return None;
    }
    let last_s = t.get("lastPrice").and_then(|x| x.as_str()).unwrap_or("");
    let last: f64 = last_s.parse().ok()?;
    if last <= 0.0 {
        return None;
    }
    Some(json!({
        "s": sym, "c": last_s, "o": t.get("openPrice").and_then(|x| x.as_str()).unwrap_or("0"),
        "h": t.get("highPrice").and_then(|x| x.as_str()).unwrap_or("0"),
        "l": t.get("lowPrice").and_then(|x| x.as_str()).unwrap_or("0"),
        "v": t.get("volume").and_then(|x| x.as_str()).unwrap_or("0"),
        "q": t.get("quoteVolume").and_then(|x| x.as_str()).unwrap_or("0"),
        "P": t.get("priceChangePercent").and_then(|x| x.as_str()).unwrap_or("0"),
    }))
}

pub async fn futures_rest_bootstrap() {
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let a = app();
    // 先找出外汇合约（underlyingType=FX），直接打上 FX 板块
    if let Ok(body) = a.http.cached_fapi("/fapi/v1/exchangeInfo", 6.0 * 3600.0, 40).await {
        if let Ok(v) = serde_json::from_str::<Value>(&body) {
            if let Some(syms) = v.get("symbols").and_then(|x| x.as_array()) {
                let fx: Vec<String> = syms
                    .iter()
                    .filter(|s| {
                        s.get("status").and_then(|x| x.as_str()) == Some("TRADING")
                            && s.get("underlyingType").and_then(|x| x.as_str()) == Some("FX")
                    })
                    .filter_map(|s| s.get("symbol").and_then(|x| x.as_str()).map(|x| x.to_string()))
                    .collect();
                if !fx.is_empty() {
                    log(&format!("汇率合约 {} 个：{}", fx.len(), fx.join("、")));
                    let mut added: serde_json::Map<String, Value> = serde_json::Map::new();
                    {
                        let mut sm = a.meta.sectors.write().unwrap();
                        for sym in &fx {
                            if let (Some(base), _) = split_symbol(sym) {
                                let cur: HashSet<String> = sm.get(&base).cloned().unwrap_or_default().into_iter().collect();
                                let mut merged: HashSet<String> = cur;
                                merged.insert("TRADFI".to_string());
                                merged.insert("FX".to_string());
                                let want: Vec<String> = SECTOR_ORDER
                                    .iter()
                                    .filter(|k| merged.contains(**k))
                                    .map(|k| k.to_string())
                                    .collect();
                                if sm.get(&base) != Some(&want) {
                                    sm.insert(base.clone(), want.clone());
                                    a.meta.sector_added.lock().unwrap().insert(base.clone(), want.clone());
                                    added.insert(base, json!(want));
                                }
                            }
                        }
                    }
                    *a.fx_symbols.lock().unwrap() = fx;
                    if !added.is_empty() {
                        a.meta.save_sectors_local();
                        a.hub.broadcast(json!({"t": "sec", "d": Value::Object(added)}));
                    }
                }
            }
        }
    }
    loop {
        let mut wait = 120u64;
        match a.http.fapi_get("/fapi/v1/ticker/24hr", 45).await {
            Ok(body) => {
                if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&body) {
                    let mut added = 0usize;
                    let now = now_secs();
                    for t in &arr {
                        if let Some(m) = futures_rest_row(t) {
                            let sym = m.get("s").and_then(|x| x.as_str()).unwrap_or("").to_string();
                            let key = format!("{}@f", sym);
                            let fresh = {
                                let tk = a.hub.tickers.read().unwrap();
                                tk.get(&key).map(|o| now - o.ts < 10.0).unwrap_or(false)
                            };
                            if fresh {
                                continue;
                            }
                            if !a.hub.tickers.read().unwrap().contains_key(&key) {
                                added += 1;
                            }
                            a.hub.on_futures_ticker(&m, true);
                        }
                    }
                    if added > 0 {
                        log(&format!("合约行情补录：新增 {} 个品种（共 {}）", added, a.hub.tickers.read().unwrap().len()));
                    }
                }
            }
            Err(e) => {
                log(&format!("合约行情补录失败: {}", e));
                wait = if e.contains("418") || e.contains("429") { 180 } else { 60 };
            }
        }
        tokio::time::sleep(Duration::from_secs(wait)).await;
    }
}

pub async fn fx_poller() {
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let syms: Vec<String> = app().fx_symbols.lock().unwrap().clone();
        if syms.is_empty() || config::proxy().is_none() {
            continue;
        }
        let mut blocked = false;
        for sym in syms {
            let path = format!("/fapi/v1/ticker/24hr?symbol={}", sym);
            match app().http.fapi_get(&path, 15).await {
                Ok(body) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&body) {
                        if let Some(m) = futures_rest_row(&v) {
                            app().hub.on_futures_ticker(&m, true);
                        }
                    }
                }
                Err(e) => {
                    if e.contains("418") || e.contains("429") {
                        blocked = true;
                        break;
                    }
                }
            }
        }
        if blocked {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    }
}

/* ------------------------------------------------------------------ 归类 / 上架 / 已见 */

pub async fn sector_sync_worker() {
    // 先把 receiver 从 Meta 里取出来（全局唯一）
    let rx = {
        let mut g = app().meta.sector_rx.lock().unwrap();
        g.take()
    };
    let mut rx = match rx {
        Some(r) => r,
        None => return,
    };
    loop {
        let first = match tokio::time::timeout(Duration::from_secs(60), rx.recv()).await {
            Err(_) => continue,
            Ok(None) => return,
            Ok(Some(x)) => x,
        };
        let mut batch = vec![first];
        tokio::time::sleep(Duration::from_secs(6)).await;
        while let Ok(x) = rx.try_recv() {
            batch.push(x);
        }
        let mut uniq: Vec<String> = Vec::new();
        for b in batch {
            if !uniq.contains(&b) {
                uniq.push(b);
            }
        }
        let _ = classify_bases(uniq).await;
    }
}

pub async fn sector_sweep_worker() {
    tokio::time::sleep(Duration::from_secs(90)).await;
    loop {
        let a = app();
        let syms: Vec<String> = a.hub.tickers.read().unwrap().keys().filter(|k| !k.contains('@')).cloned().collect();
        let pend = a.meta.sector_pending.lock().unwrap().clone();
        let skip = a.meta.sector_skip.lock().unwrap().clone();
        let known: HashSet<String> = a.meta.sectors.read().unwrap().keys().cloned().collect();
        let mut todo: Vec<String> = Vec::new();
        for s in syms {
            if let (Some(base), _) = split_symbol(&s) {
                if !known.contains(&base) && !pend.contains(&base) && !skip.contains(&base) && !todo.contains(&base) {
                    todo.push(base);
                }
            }
        }
        if !todo.is_empty() {
            log(&format!("扫描到 {} 个未归类币种，开始补", todo.len()));
            for chunk in todo.chunks(40) {
                while user_busy(2.0) {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                let _ = classify_bases(chunk.to_vec()).await;
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            let known2: HashSet<String> = a.meta.sectors.read().unwrap().keys().cloned().collect();
            let skip = a.meta.sector_skip.lock().unwrap().clone();
            let left = todo.iter().filter(|b| !known2.contains(*b) && !skip.contains(*b)).count();
            log(&format!("归类扫描结束：补上 {} 个，{} 个确实不属于任何板块", todo.len() - left, left));
            let mut ut = a.meta.unknown_tags.lock().unwrap();
            if !ut.is_empty() {
                let mut items: Vec<(String, u32)> = ut.drain().collect();
                items.sort_by(|x, y| y.1.cmp(&x.1));
                let brief: Vec<String> = items.iter().take(8).map(|(t, n)| format!("{}×{}", t, n)).collect();
                log(&format!("未映射的币安标签（可加进 sector_rules.TAG_MAP）：{}", brief.join("、")));
            }
        }
        tokio::time::sleep(Duration::from_secs(30 * 60)).await;
    }
}

pub async fn seen_saver() {
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
        if app().meta.new_dirty.load(Ordering::Relaxed) {
            app().meta.save_seen();
        }
    }
}

async fn fetch_first_kline(sym: &str) -> Option<i64> {
    let path = format!("/api/v3/klines?symbol={}&interval=1d&startTime=0&limit=1", sym);
    let body = app().http.cached_get(&path, 86400.0, 12).await.ok()?;
    let v: Value = serde_json::from_str(&body).ok()?;
    v.get(0)?.get(0)?.as_i64()
}

pub async fn listing_worker() {
    use futures_util::StreamExt;
    tokio::time::sleep(Duration::from_secs(20)).await;
    loop {
        let todo: Vec<String> = {
            let tk = app().hub.tickers.read().unwrap();
            let ls = app().meta.listing.lock().unwrap();
            let mut v: Vec<String> = tk.keys().filter(|k| !k.contains('@') && !ls.contains_key(*k)).cloned().collect();
            v.sort();
            v.truncate(72);
            v
        };
        if !todo.is_empty() {
            let results: Vec<(String, Option<i64>)> = futures_util::stream::iter(todo.into_iter().map(|s| async move {
                let ts = fetch_first_kline(&s).await;
                (s, ts)
            }))
            .buffer_unordered(6)
            .collect()
            .await;
            {
                let mut ls = app().meta.listing.lock().unwrap();
                for (s, ts) in results {
                    if let Some(t) = ts {
                        ls.insert(s, t);
                    }
                }
            }
            app().meta.save_listing();
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}

/* ------------------------------------------------------------------ 启动全部后台任务 */

pub fn spawn_all(a: &Arc<App>) {
    let http = a.http.clone();
    tokio::spawn(async move { http.probe_fapi_direct().await });
    tokio::spawn(crate::ws::stream_worker());
    if config::proxy().is_some() {
        tokio::spawn(crate::ws::futures_worker());
        tokio::spawn(crate::ws::depth_worker());
        tokio::spawn(funding_worker());
    }
    tokio::spawn(push_loop());
    tokio::spawn(bootstrap_market());
    tokio::spawn(futures_rest_bootstrap());
    tokio::spawn(fx_poller());
    tokio::spawn(sector_sync_worker());
    tokio::spawn(sector_sweep_worker());
    tokio::spawn(seen_saver());
    tokio::spawn(listing_worker());
    tokio::spawn(crate::fvgscan::scanner_worker());
    tokio::spawn(a.klines.clone().prefetch_worker(a.http.clone()));
    tokio::spawn(a.klines.clone().startup_prefetch(a.http.clone()));
    tokio::spawn(a.klines.clone().saver_loop());
}
