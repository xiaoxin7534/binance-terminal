//! K 线缓存（内存 + 磁盘分片）、拉取、合并、预取
//! 对应原版 server.py 的 get_klines / get_klines_before / _fetch_klines / kline_saver / prefetch_klines

use crate::config::{self, log, now_secs};
use crate::http::Http;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::{Mutex as AsyncMutex, Notify};

pub type Bar = [f64; 8];

#[derive(Clone, Serialize, Deserialize)]
pub struct KEntry {
    pub ts: f64,
    pub bars: Vec<Bar>,
}

const KLINE_TTL: f64 = 30.0;
const KLINE_KEEP: usize = 3000;
const KLINE_MAX_SERIES: usize = 1200;
const KLINE_FETCH: usize = 1000;
const DISK_MAX_FILES: usize = 6000;
const OTHER_IVS: [&str; 5] = ["5m", "15m", "1h", "4h", "1d"];

pub fn iv_ms(iv: &str) -> f64 {
    match iv {
        "1m" => 60_000.0,
        "3m" => 180_000.0,
        "5m" => 300_000.0,
        "15m" => 900_000.0,
        "30m" => 1_800_000.0,
        "1h" => 3_600_000.0,
        "2h" => 7_200_000.0,
        "4h" => 14_400_000.0,
        "6h" => 21_600_000.0,
        "8h" => 28_800_000.0,
        "12h" => 43_200_000.0,
        "1d" => 86_400_000.0,
        "3d" => 259_200_000.0,
        "1w" => 604_800_000.0,
        "1M" => 2_592_000_000.0,
        _ => 60_000.0,
    }
}

pub fn bars_match_iv(bars: &[Bar], iv: &str) -> bool {
    if bars.len() < 3 {
        return true;
    }
    let step = iv_ms(iv);
    let tail = &bars[bars.len().saturating_sub(60)..];
    let mut gaps: Vec<f64> = tail.windows(2).map(|w| w[1][0] - w[0][0]).collect();
    gaps.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let med = gaps[gaps.len() / 2];
    if med <= 0.0 {
        return false;
    }
    let ratio = med / step;
    (0.5..=2.0).contains(&ratio)
}

pub fn kfile(key: &str) -> PathBuf {
    let mut key2 = key.to_string();
    if let Some((base, iv)) = key.rsplit_once('|') {
        let esc: String = iv
            .chars()
            .map(|c| {
                if c.is_ascii_uppercase() {
                    format!("%{:02X}", c as u32)
                } else {
                    c.to_string()
                }
            })
            .collect();
        key2 = format!("{}|{}", base, esc);
    }
    let name = key2.replace(':', "_").replace('|', "_").replace('@', "_");
    config::paths().klines_dir.join(format!("{}.json", name))
}

pub struct Klines {
    map: Mutex<HashMap<String, KEntry>>,
    dirty: Mutex<HashSet<String>>,
    locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    prefetch_q: Mutex<VecDeque<(bool, String, String)>>,
    seen_symbols: Mutex<HashSet<String>>,
    notify: Notify,
    scan_gate: AsyncMutex<f64>,
    scan_inflight: Mutex<HashSet<String>>,
}

fn read_disk(key: &str) -> Option<KEntry> {
    let text = std::fs::read_to_string(kfile(key)).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let ts = v.get("ts").and_then(|x| x.as_f64()).unwrap_or(0.0);
    let bars_v = v.get("bars")?.as_array()?;
    let mut bars: Vec<Bar> = Vec::with_capacity(bars_v.len());
    for b in bars_v {
        let arr = b.as_array()?;
        if arr.len() < 8 {
            return None;
        }
        let mut row = [0.0f64; 8];
        for i in 0..8 {
            row[i] = arr[i].as_f64()?;
        }
        bars.push(row);
    }
    Some(KEntry { ts, bars })
}

fn write_disk(key: &str, ent: &KEntry) -> std::io::Result<()> {
    let p = kfile(key);
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = p.with_extension("json.tmp");
    let body = serde_json::to_string(&serde_json::json!({"ts": ent.ts, "bars": ent.bars})).unwrap_or_default();
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, &p)?;
    Ok(())
}

fn prune_disk() {
    let dir = config::paths().klines_dir.clone();
    let rd = match std::fs::read_dir(&dir) {
        Ok(r) => r,
        Err(_) => return,
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) == Some("json") {
            let t = e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
            files.push((t, p));
        }
    }
    if files.len() <= DISK_MAX_FILES {
        return;
    }
    files.sort_by_key(|x| x.0);
    let remove_n = files.len() - DISK_MAX_FILES;
    for (_, p) in files.into_iter().take(remove_n) {
        let _ = std::fs::remove_file(p);
    }
}

fn key_of(perp: bool, sym: &str, iv: &str) -> String {
    format!("{}:{}|{}", if perp { "f" } else { "s" }, sym, iv)
}

fn parse_bars(raw: &Value) -> Vec<Bar> {
    let mut out = Vec::new();
    if let Some(arr) = raw.as_array() {
        for k in arr {
            let a = match k.as_array() {
                Some(a) if a.len() >= 10 => a,
                _ => continue,
            };
            let f = |i: usize| a[i].as_f64().or_else(|| a[i].as_str().and_then(|s| s.parse::<f64>().ok())).unwrap_or(0.0);
            out.push([f(0), f(1), f(2), f(3), f(4), f(5), f(7), f(9)]);
        }
    }
    out
}

async fn fetch_klines(
    http: &Http,
    perp: bool,
    sym: &str,
    iv: &str,
    limit: usize,
    start: Option<i64>,
    end: Option<i64>,
) -> Result<Vec<Bar>, String> {
    let base = if perp { "/fapi/v1/klines" } else { "/api/v3/klines" };
    let mut path = format!("{}?symbol={}&interval={}&limit={}", base, sym, iv, limit);
    if let Some(s) = start {
        path.push_str(&format!("&startTime={}", s));
    }
    if let Some(e) = end {
        path.push_str(&format!("&endTime={}", e));
    }
    let body = if start.is_some() || end.is_some() {
        if perp {
            http.fapi_get(&path, 30).await?
        } else {
            http.http_get(&path, 30).await?
        }
    } else if perp {
        http.cached_fapi(&path, 2.0, 30).await?
    } else {
        http.cached_get(&path, 2.0, 30).await?
    };
    let v: Value = serde_json::from_str(&body).map_err(|e| format!("json: {}", e))?;
    if v.get("code").is_some() && v.get("msg").is_some() {
        return Err(format!("binance error: {}", body.chars().take(120).collect::<String>()));
    }
    Ok(parse_bars(&v))
}

fn merge_bars(old: &[Bar], new: &[Bar]) -> Vec<Bar> {
    if new.is_empty() {
        return old.to_vec();
    }
    let mut d: HashMap<i64, Bar> = HashMap::new();
    for b in old {
        d.insert(b[0] as i64, *b);
    }
    for b in new {
        d.insert(b[0] as i64, *b);
    }
    let mut keys: Vec<i64> = d.keys().cloned().collect();
    keys.sort();
    keys.into_iter().filter_map(|k| d.remove(&k)).collect()
}

impl Klines {
    pub fn new() -> Self {
        Klines {
            map: Mutex::new(HashMap::new()),
            dirty: Mutex::new(HashSet::new()),
            locks: Mutex::new(HashMap::new()),
            prefetch_q: Mutex::new(VecDeque::new()),
            seen_symbols: Mutex::new(HashSet::new()),
            notify: Notify::new(),
            scan_gate: AsyncMutex::new(0.0),
            scan_inflight: Mutex::new(HashSet::new()),
        }
    }

    fn key_lock(&self, key: &str) -> Arc<AsyncMutex<()>> {
        let mut m = self.locks.lock().unwrap();
        if m.len() > 3000 {
            m.retain(|_, v| Arc::strong_count(v) > 1);
        }
        m.entry(key.to_string()).or_insert_with(|| Arc::new(AsyncMutex::new(()))).clone()
    }

    /// 拉 before 之前的 limit 根，并合并进缓存
    pub async fn get_before(&self, http: &Http, perp: bool, sym: &str, iv: &str, limit: usize, before: i64) -> Vec<Bar> {
        let key = key_of(perp, sym, iv);
        let mut ent = self.map.lock().unwrap().get(&key).cloned();
        if ent.is_none() {
            if let Some(e) = read_disk(&key) {
                if bars_match_iv(&e.bars, iv) {
                    self.map.lock().unwrap().insert(key.clone(), e.clone());
                    ent = Some(e);
                }
            }
        }
        let bars = ent.map(|e| e.bars).unwrap_or_default();
        if let Some(first) = bars.first() {
            if (first[0] as i64) < before {
                let earlier: Vec<Bar> = bars.iter().filter(|b| (b[0] as i64) < before).cloned().collect();
                if !earlier.is_empty() {
                    let n = earlier.len();
                    return earlier[n.saturating_sub(limit)..].to_vec();
                }
            }
        }
        let raw = match fetch_klines(http, perp, sym, iv, limit, None, Some(before)).await {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        let raw: Vec<Bar> = raw.into_iter().filter(|b| (b[0] as i64) < before).collect();
        if raw.is_empty() {
            return Vec::new();
        }
        let mut merged = merge_bars(&raw, &bars);
        if merged.len() > KLINE_KEEP {
            merged = merged[merged.len() - KLINE_KEEP..].to_vec();
        }
        self.map.lock().unwrap().insert(key.clone(), KEntry { ts: now_secs(), bars: merged });
        self.dirty.lock().unwrap().insert(key);
        raw
    }

    /// 取 K 线（缓存 / 过期重拉 / 增量补 / 并发去重）
    pub fn get<'a>(
        self: &'a Arc<Self>,
        http: &'a Arc<Http>,
        perp: bool,
        sym: &'a str,
        iv: &'a str,
        limit: usize,
        prefetch: bool,
        bg: bool,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<Bar>, String>> + Send + 'a>> {
        Box::pin(async move {
            self.get_inner(http, perp, sym, iv, limit, prefetch, bg, KLINE_FETCH, false, None).await
        })
    }

    /// 全市场扫描专用：
    /// - 有缓存就直接返回（哪怕略旧），过期刷新放到后台按全局节拍慢慢补，不阻塞扫描轮次
    /// - 完全没有缓存时才同步拉取（首次预热 / 新上市品种）
    pub fn get_scan<'a>(
        self: &'a Arc<Self>,
        http: &'a Arc<Http>,
        perp: bool,
        sym: &'a str,
        iv: &'a str,
        limit: usize,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<Bar>, String>> + Send + 'a>> {
        Box::pin(async move {
            let key = key_of(perp, sym, iv);
            let step_sec = iv_ms(iv) / 1000.0;
            let ttl = (step_sec * 0.9).max(60.0);
            let now = now_secs();

            let mut ent = self.map.lock().unwrap().get(&key).cloned();
            if let Some(e) = &ent {
                if !bars_match_iv(&e.bars, iv) {
                    self.map.lock().unwrap().remove(&key);
                    ent = None;
                }
            }
            if ent.is_none() {
                if let Some(e) = read_disk(&key) {
                    if bars_match_iv(&e.bars, iv) {
                        self.map.lock().unwrap().insert(key.clone(), e.clone());
                        ent = Some(e);
                    }
                }
            }
            if let Some(e) = ent {
                if e.bars.len() >= 50 {
                    if now - e.ts >= ttl {
                        let spawn = self.scan_inflight.lock().unwrap().insert(key.clone());
                        if spawn {
                            let this = self.clone();
                            let h = http.clone();
                            let (p, s2, i2, k2) = (perp, sym.to_string(), iv.to_string(), key.clone());
                            tokio::spawn(async move {
                                let _ = this
                                    .get_inner(&h, p, &s2, &i2, limit, true, false, limit.max(1), true, Some(ttl))
                                    .await;
                                this.scan_inflight.lock().unwrap().remove(&k2);
                            });
                        }
                    }
                    let n = e.bars.len();
                    return Ok(e.bars[n.saturating_sub(limit)..].to_vec());
                }
            }
            self.get_inner(http, perp, sym, iv, limit, true, false, limit.max(1), true, Some(ttl)).await
        })
    }

    async fn get_inner(
        self: &Arc<Self>,
        http: &Arc<Http>,
        perp: bool,
        sym: &str,
        iv: &str,
        limit: usize,
        prefetch: bool,
        bg: bool,
        full_fetch: usize,
        paced: bool,
        ttl_override: Option<f64>,
    ) -> Result<Vec<Bar>, String> {
        let key = key_of(perp, sym, iv);
        let step = iv_ms(iv);
        let now = now_secs();
        let ttl = ttl_override.unwrap_or_else(|| KLINE_TTL.max((step / 2000.0).min(300.0)));

        let mut ent = self.map.lock().unwrap().get(&key).cloned();
        if let Some(e) = &ent {
            if !bars_match_iv(&e.bars, iv) {
                self.map.lock().unwrap().remove(&key);
                ent = None;
            }
        }
        if ent.is_none() {
            if let Some(e) = read_disk(&key) {
                if bars_match_iv(&e.bars, iv) {
                    self.map.lock().unwrap().insert(key.clone(), e.clone());
                    ent = Some(e);
                }
            }
        }
        if let Some(e) = &ent {
            if now - e.ts < ttl && e.bars.len() >= limit.min(50) {
                let n = e.bars.len();
                return Ok(e.bars[n.saturating_sub(limit)..].to_vec());
            }
        }
        let missing = match &ent {
            Some(e) if !e.bars.is_empty() => (now * 1000.0 - e.bars[e.bars.len() - 1][0]) / step,
            _ => 999.0,
        };
        if let Some(e) = &ent {
            if !bg && !prefetch && missing <= 2.0 && e.bars.len() >= limit.min(50) {
                let old = e.bars.clone();
                let this = self.clone();
                let h = http.clone();
                let (p, s, i2) = (perp, sym.to_string(), iv.to_string());
                tokio::spawn(async move {
                    let _ = this.get(&h, p, &s, &i2, limit, false, true).await;
                });
                let n = old.len();
                return Ok(old[n.saturating_sub(limit)..].to_vec());
            }
        }

        let bars = ent.map(|e| e.bars).unwrap_or_default();
        let mut start = bars.last().map(|b| b[0] as i64);
        if let Some(st) = start {
            if (now * 1000.0 - st as f64) / step > limit as f64 {
                start = None;
            }
        }

        let lk = self.key_lock(&key);
        let _g = lk.lock().await;
        // 等锁期间别人可能已经拉好了
        if let Some(done) = self.map.lock().unwrap().get(&key).cloned() {
            if done.bars.len() >= limit.min(50) && now_secs() - done.ts < ttl {
                let n = done.bars.len();
                return Ok(done.bars[n.saturating_sub(limit)..].to_vec());
            }
        }

        if paced {
            // 全市场扫描的全局节拍：约 9 次/秒，给用户自己的图表请求留足余量
            let mut g = self.scan_gate.lock().await;
            let now2 = now_secs();
            let wait = (*g - now2).max(0.0);
            if wait > 0.0 {
                tokio::time::sleep(std::time::Duration::from_secs_f64(wait)).await;
            }
            *g = now_secs() + 0.10;
            drop(g);
        }
        let fetched = match start {
            None => fetch_klines(http, perp, sym, iv, limit.max(full_fetch), None, None).await,
            Some(st) => {
                let need = ((now * 1000.0 - st as f64) / step) as usize + 3;
                let lim = need.clamp(2, 500);
                fetch_klines(http, perp, sym, iv, lim, Some(st), None).await
            }
        };
        let merged = match fetched {
            Ok(fresh) => {
                if start.is_none() {
                    if !bars.is_empty() && !fresh.is_empty() && bars[0][0] < fresh[0][0] {
                        let older: Vec<Bar> = bars.iter().filter(|b| b[0] < fresh[0][0]).cloned().collect();
                        let mut m = older;
                        m.extend(fresh);
                        m
                    } else {
                        fresh
                    }
                } else {
                    merge_bars(&bars, &fresh)
                }
            }
            Err(e) => {
                if !bars.is_empty() {
                    log(&format!("K 线拉取失败，用缓存兜底: {} {} ({})", sym, iv, e));
                    let n = bars.len();
                    return Ok(bars[n.saturating_sub(limit)..].to_vec());
                }
                return Err(e);
            }
        };
        let mut merged = merged;
        if merged.len() > KLINE_KEEP {
            merged = merged[merged.len() - KLINE_KEEP..].to_vec();
        }
        {
            let mut m = self.map.lock().unwrap();
            m.insert(key.clone(), KEntry { ts: now, bars: merged.clone() });
            if m.len() > KLINE_MAX_SERIES {
                let mut keys: Vec<(f64, String)> = m.iter().map(|(k, v)| (v.ts, k.clone())).collect();
                keys.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
                for (_, k) in keys.into_iter().take(40) {
                    m.remove(&k);
                }
            }
        }
        self.dirty.lock().unwrap().insert(key);
        if !prefetch {
            self.maybe_prefetch_other(perp, sym, iv);
        }
        let n = merged.len();
        Ok(merged[n.saturating_sub(limit)..].to_vec())
    }

    fn maybe_prefetch_other(&self, perp: bool, sym: &str, iv: &str) {
        let sk = format!("{}:{}", if perp { "f" } else { "s" }, sym);
        {
            let mut seen = self.seen_symbols.lock().unwrap();
            if seen.contains(&sk) {
                return;
            }
            seen.insert(sk);
            if seen.len() > 3000 {
                seen.clear();
            }
        }
        let mut q = self.prefetch_q.lock().unwrap();
        for o in OTHER_IVS {
            if o == iv {
                continue;
            }
            if q.len() >= 400 {
                return;
            }
            q.push_back((perp, sym.to_string(), o.to_string()));
        }
        drop(q);
        self.notify.notify_one();
    }

    /// 后台把队列里的周期一个个拉好；用户一有请求就让路
    pub async fn prefetch_worker(self: Arc<Self>, http: Arc<Http>) {
        loop {
            let job = { self.prefetch_q.lock().unwrap().pop_front() };
            let (perp, sym, iv) = match job {
                Some(j) => j,
                None => {
                    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), self.notify.notified()).await;
                    continue;
                }
            };
            while crate::app::user_busy(1.5) {
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            }
            let _ = self.get(&http, perp, &sym, &iv, 500, true, false).await;
            tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        }
    }

    /// 启动后预热默认格子的 1m K 线（SEED 前 12 + 成交额前 40）
    pub async fn startup_prefetch(self: Arc<Self>, http: Arc<Http>) {
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        let mut queue: Vec<String> = config::SEED_SYMBOLS.iter().take(12).map(|s| s.to_string()).collect();
        {
            let t = crate::app::app().hub.tickers.read().unwrap();
            let mut ranked: Vec<(String, f64)> = t.iter().map(|(k, v)| (k.clone(), v.qv)).collect();
            ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            for (k, _) in ranked.into_iter().take(40) {
                if !queue.contains(&k) {
                    queue.push(k);
                }
            }
        }
        let q = Arc::new(Mutex::new(queue));
        for _ in 0..3 {
            let this = self.clone();
            let h = http.clone();
            let q = q.clone();
            tokio::spawn(async move {
                loop {
                    let sym = { q.lock().unwrap().pop() };
                    let sym = match sym {
                        Some(s) => s,
                        None => return,
                    };
                    if sym.contains('@') {
                        continue;
                    }
                    let key = key_of(false, &sym, "1m");
                    let fresh = this
                        .map
                        .lock()
                        .unwrap()
                        .get(&key)
                        .map(|e| now_secs() - e.ts < 20.0)
                        .unwrap_or(false);
                    if fresh {
                        continue;
                    }
                    while crate::app::user_busy(2.0) {
                        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                    }
                    let _ = this.get(&h, false, &sym, "1m", 500, false, false).await;
                    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                }
            });
        }
    }

    /// 后台把改动过的序列写回磁盘（每条一个文件）
    pub async fn saver_loop(self: Arc<Self>) {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            let keys: Vec<String> = {
                let mut d = self.dirty.lock().unwrap();
                d.drain().collect()
            };
            if keys.is_empty() {
                continue;
            }
            for k in &keys {
                let ent = self.map.lock().unwrap().get(k).cloned();
                if let Some(e) = ent {
                    let _ = write_disk(k, &e);
                }
            }
            if keys.len() > 20 {
                prune_disk();
            }
        }
    }

    pub fn mark_all_dirty(&self) {
        let keys: Vec<String> = self.map.lock().unwrap().keys().cloned().collect();
        self.dirty.lock().unwrap().extend(keys);
    }
}
