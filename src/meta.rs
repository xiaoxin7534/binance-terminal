//! 板块 / 股票市场 / 上架时间 / 已见品种 / 自动归类
//! 对应原版 server.py 的 sectors / regions / listing / seen 相关部分 + stock_map.py + sector_rules.py

use crate::config::{self, is_stable, log, now_secs, now_ms, split_symbol};
use crate::http::Http;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, RwLock};
use tokio::sync::mpsc;

pub const SECTOR_ORDER: &[&str] = &[
    "AI", "L1", "L2", "RWA", "GAME", "MEME", "INFRA", "DEFI", "META",
    "TRADFI", "FX", "PREIPO", "PREMARKET", "CHINESE",
];

pub const SECTOR_LABELS: &[(&str, &str)] = &[
    ("AI", "AI"), ("L1", "Layer-1"), ("L2", "Layer-2"), ("RWA", "RWA"),
    ("GAME", "Gaming"), ("MEME", "Meme"), ("INFRA", "基础服务"), ("DEFI", "DeFi"),
    ("META", "元宇宙"), ("TRADFI", "TradFi"), ("FX", "外汇"), ("CHINESE", "Chinese"),
    ("PREIPO", "Pre-IPO"), ("PREMARKET", "Pre-Market"),
];

fn sub_map(t: &str) -> Option<&'static str> {
    Some(match t {
        "AI" => "AI",
        "Meme" => "MEME",
        "DeFi" => "DEFI",
        "Layer-1" => "L1",
        "Layer-2" => "L2",
        "Gaming" => "GAME",
        "Metaverse" => "META",
        "RWA" => "RWA",
        "Infrastructure" => "INFRA",
        "Chinese" => "CHINESE",
        "Pre-IPO" => "PREIPO",
        "Pre-Market" => "PREMARKET",
        "TradFi" => "TRADFI",
        _ => return None,
    })
}

fn tag_map(t: &str) -> Option<&'static str> {
    Some(match t {
        "AI" => "AI",
        "Meme" => "MEME",
        "defi" => "DEFI",
        "Layer1_Layer2" => "L1",
        "Gaming" => "GAME",
        "Metaverse" => "META",
        "RWA" => "RWA",
        "Infrastructure" => "INFRA",
        "bStocks" => "TRADFI",
        "tCommodities" => "TRADFI",
        _ => return None,
    })
}

fn type_map(t: &str) -> Option<&'static str> {
    Some(match t {
        "EQUITY" | "HK_EQUITY" | "KR_EQUITY" | "CN_EQUITY" | "COMMODITY" | "INDEX" => "TRADFI",
        "FX" => "FX",
        "PREMARKET" => "PREIPO",
        _ => return None,
    })
}

pub fn keys_from_tags(tags: &[String]) -> Vec<String> {
    let hit: HashSet<&str> = tags.iter().filter_map(|t| tag_map(t)).collect();
    SECTOR_ORDER.iter().filter(|k| hit.contains(**k)).map(|k| k.to_string()).collect()
}

pub fn keys_from_futures(subtypes: &[String], underlying_type: Option<&str>) -> Vec<String> {
    let mut hit: HashSet<&str> = subtypes.iter().filter_map(|t| sub_map(t)).collect();
    if let Some(ut) = underlying_type {
        if let Some(k) = type_map(ut) {
            hit.insert(k);
        }
        if ut == "FX" {
            hit.insert("FX");
            hit.insert("TRADFI");
        }
    }
    SECTOR_ORDER.iter().filter(|k| hit.contains(**k)).map(|k| k.to_string()).collect()
}

fn region_from_type(ut: &str) -> Option<&'static str> {
    Some(match ut {
        "EQUITY" => "US",
        "HK_EQUITY" => "HK",
        "KR_EQUITY" => "KR",
        "CN_EQUITY" => "CN",
        _ => return None,
    })
}

const REGION_ORDER: &[&str] = &["US", "HK", "CN", "KR", "JP"];
const REGION_LABELS: &[(&str, &str)] = &[("US", "美股"), ("HK", "港股"), ("CN", "A股"), ("KR", "韩股"), ("JP", "日股")];

fn region_fix(base: &str) -> Option<&'static [&'static str]> {
    match base {
        "ZHONGJI" => Some(&["CN"]),
        "GIGADEV" => Some(&["CN"]),
        _ => None,
    }
}

fn region_extra(base: &str) -> Option<&'static [&'static str]> {
    match base {
        "SONY" => Some(&["JP"]),
        "EWJ" => Some(&["JP"]),
        _ => None,
    }
}

pub fn regions_of(base: &str, underlying_type: Option<&str>) -> Vec<String> {
    let mut hit: HashSet<&str> = HashSet::new();
    if let Some(fx) = region_fix(base) {
        hit.extend(fx.iter());
    } else if let Some(ut) = underlying_type {
        if let Some(r) = region_from_type(ut) {
            hit.insert(r);
        }
    }
    if let Some(ex) = region_extra(base) {
        hit.extend(ex.iter());
    }
    REGION_ORDER.iter().filter(|k| hit.contains(**k)).map(|k| k.to_string()).collect()
}

pub struct Meta {
    pub sectors: RwLock<HashMap<String, Vec<String>>>,
    pub sector_labels: RwLock<Map<String, Value>>,
    pub regions: RwLock<HashMap<String, Vec<String>>>,
    pub region_labels: RwLock<Map<String, Value>>,
    pub region_order: RwLock<Vec<String>>,
    pub region_names: RwLock<HashMap<String, String>>,
    pub stock_names: HashMap<String, String>,
    pub listing: Mutex<HashMap<String, i64>>,
    pub new_seen: Mutex<HashSet<String>>,
    pub new_list: Mutex<Vec<Value>>,
    pub new_armed_at: Mutex<f64>,
    pub new_dirty: AtomicBool,
    pub sector_pending: Mutex<HashSet<String>>,
    pub sector_skip: Mutex<HashSet<String>>,
    pub sector_fails: Mutex<HashMap<String, u32>>,
    pub sector_added: Mutex<HashMap<String, Vec<String>>>,
    pub region_added: Mutex<HashMap<String, Vec<String>>>,
    pub region_none: Mutex<HashSet<String>>,
    pub sector_bulk_at: Mutex<f64>,
    pub unknown_tags: Mutex<HashMap<String, u32>>,
    pub sector_tx: mpsc::UnboundedSender<String>,
    pub sector_rx: Mutex<Option<mpsc::UnboundedReceiver<String>>>,
}

impl Meta {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut m = Meta {
            sectors: RwLock::new(HashMap::new()),
            sector_labels: RwLock::new(Map::new()),
            regions: RwLock::new(HashMap::new()),
            region_labels: RwLock::new(Map::new()),
            region_order: RwLock::new(REGION_ORDER.iter().map(|s| s.to_string()).collect()),
            region_names: RwLock::new(HashMap::new()),
            stock_names: HashMap::new(),
            listing: Mutex::new(HashMap::new()),
            new_seen: Mutex::new(HashSet::new()),
            new_list: Mutex::new(Vec::new()),
            new_armed_at: Mutex::new(0.0),
            new_dirty: AtomicBool::new(false),
            sector_pending: Mutex::new(HashSet::new()),
            sector_skip: Mutex::new(HashSet::new()),
            sector_fails: Mutex::new(HashMap::new()),
            sector_added: Mutex::new(HashMap::new()),
            region_added: Mutex::new(HashMap::new()),
            region_none: Mutex::new(HashSet::new()),
            sector_bulk_at: Mutex::new(0.0),
            unknown_tags: Mutex::new(HashMap::new()),
            sector_tx: tx,
            sector_rx: Mutex::new(Some(rx)),
        };
        m.load();
        m
    }

    fn load(&mut self) {
        let p = config::paths();
        // ---- 板块 ----
        let mut labels = Map::new();
        let mut map: HashMap<String, Vec<String>> = HashMap::new();
        if let Ok(text) = std::fs::read_to_string(&p.sectors_file) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if let Some(l) = v.get("labels").and_then(|x| x.as_object()) {
                    labels = l.clone();
                }
                if let Some(m) = v.get("map").and_then(|x| x.as_object()) {
                    for (k, val) in m {
                        if let Ok(keys) = serde_json::from_value::<Vec<String>>(val.clone()) {
                            map.insert(k.clone(), keys);
                        }
                    }
                }
            }
            log(&format!("载入板块分类 {} 个币种", map.len()));
        }
        for (k, v) in SECTOR_LABELS {
            labels.entry(k.to_string()).or_insert_with(|| Value::String(v.to_string()));
        }
        // 本地增量
        let mut added = HashMap::new();
        let mut reg_added = HashMap::new();
        if let Ok(text) = std::fs::read_to_string(&p.sectors_local) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if let Some(m) = v.get("map").and_then(|x| x.as_object()) {
                    for (k, val) in m {
                        if let Ok(keys) = serde_json::from_value::<Vec<String>>(val.clone()) {
                            map.insert(k.clone(), keys.clone());
                            added.insert(k.clone(), keys);
                        }
                    }
                }
                if let Some(arr) = v.get("skip").and_then(|x| x.as_array()) {
                    for b in arr {
                        if let Some(s) = b.as_str() {
                            self.sector_skip.lock().unwrap().insert(s.to_string());
                        }
                    }
                }
                if let Some(r) = v.get("reg").and_then(|x| x.as_object()) {
                    for (k, val) in r {
                        if let Ok(keys) = serde_json::from_value::<Vec<String>>(val.clone()) {
                            reg_added.insert(k.clone(), keys);
                        }
                    }
                }
                if let Some(arr) = v.get("regn").and_then(|x| x.as_array()) {
                    for b in arr {
                        if let Some(s) = b.as_str() {
                            self.region_none.lock().unwrap().insert(s.to_string());
                        }
                    }
                }
            }
        }
        if !added.is_empty() {
            log(&format!("叠加运行时归类 {} 个币种", added.len()));
        }
        *self.sector_added.lock().unwrap() = added;
        *self.sectors.write().unwrap() = map;
        *self.sector_labels.write().unwrap() = labels;

        // ---- 股票市场 ----
        let mut rlabels = Map::new();
        let mut rorder: Vec<String> = REGION_ORDER.iter().map(|s| s.to_string()).collect();
        let mut rmap: HashMap<String, Vec<String>> = HashMap::new();
        let mut rnames: HashMap<String, String> = HashMap::new();
        if let Ok(text) = std::fs::read_to_string(&p.regions_file) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if let Some(l) = v.get("labels").and_then(|x| x.as_object()) {
                    rlabels = l.clone();
                }
                if let Some(o) = v.get("order").and_then(|x| x.as_array()) {
                    rorder = o.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect();
                }
                if let Some(m) = v.get("map").and_then(|x| x.as_object()) {
                    for (k, val) in m {
                        if let Ok(keys) = serde_json::from_value::<Vec<String>>(val.clone()) {
                            rmap.insert(k.clone(), keys);
                        }
                    }
                }
                if let Some(n) = v.get("names").and_then(|x| x.as_object()) {
                    for (k, val) in n {
                        if let Some(s) = val.as_str() {
                            rnames.insert(k.clone(), s.to_string());
                        }
                    }
                }
            }
            log(&format!("载入股票市场细分 {} 个代码", rmap.len()));
        }
        if rlabels.is_empty() {
            for (k, v) in REGION_LABELS {
                rlabels.insert(k.to_string(), Value::String(v.to_string()));
            }
        }
        if !reg_added.is_empty() {
            for (k, v) in &reg_added {
                rmap.insert(k.clone(), v.clone());
            }
            log(&format!("叠加运行时股票市场 {} 个", reg_added.len()));
        }
        *self.region_added.lock().unwrap() = reg_added;
        *self.region_labels.write().unwrap() = rlabels;
        *self.region_order.write().unwrap() = rorder;
        *self.regions.write().unwrap() = rmap;
        *self.region_names.write().unwrap() = rnames;

        // ---- 股票中文名 ----
        if let Ok(text) = std::fs::read_to_string(&p.stock_names_file) {
            if let Ok(m) = serde_json::from_str::<HashMap<String, String>>(&text) {
                self.stock_names = m;
            }
        }

        // ---- 上架时间 ----
        if let Ok(text) = std::fs::read_to_string(&p.listing_cache) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if v.get("v").and_then(|x| x.as_i64()) == Some(2) {
                    if let Some(t) = v.get("t").and_then(|x| x.as_object()) {
                        let mut l = self.listing.lock().unwrap();
                        for (k, val) in t {
                            if let Some(ts) = val.as_i64() {
                                l.insert(k.clone(), ts);
                            }
                        }
                    }
                }
            }
            log(&format!("载入上架时间 {} 个币种", self.listing.lock().unwrap().len()));
        }

        // ---- 已见品种 ----
        let mut n = 0;
        if let Ok(text) = std::fs::read_to_string(&p.seen_file) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if let Some(arr) = v.get("bases").and_then(|x| x.as_array()) {
                    let mut s = self.new_seen.lock().unwrap();
                    for b in arr {
                        if let Some(x) = b.as_str() {
                            s.insert(x.to_string());
                            n += 1;
                        }
                    }
                }
            }
            log(&format!("载入已见品种 {} 个", n));
        } else {
            log(&format!("没有 seen.json，首次启动的前 {} 秒只收录不通知", config::NEW_GRACE));
        }
        *self.new_armed_at.lock().unwrap() = now_secs() + config::NEW_GRACE;
    }

    pub fn save_sectors_local(&self) {
        let p = config::paths().sectors_local.clone();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut skip: Vec<String> = self.sector_skip.lock().unwrap().iter().cloned().collect();
        skip.sort();
        let mut regn: Vec<String> = self.region_none.lock().unwrap().iter().cloned().collect();
        regn.sort();
        let body = json!({
            "v": 4,
            "map": *self.sector_added.lock().unwrap(),
            "skip": skip,
            "reg": *self.region_added.lock().unwrap(),
            "regn": regn,
            "ts": now_secs() as i64,
        });
        let tmp = p.with_extension("json.tmp");
        if let Ok(s) = serde_json::to_string(&body) {
            if std::fs::write(&tmp, s).is_ok() {
                let _ = std::fs::rename(&tmp, &p);
            }
        }
    }

    pub fn save_seen(&self) {
        let p = config::paths().seen_file.clone();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut bases: Vec<String> = self.new_seen.lock().unwrap().iter().cloned().collect();
        bases.sort();
        let body = json!({"v": 1, "bases": bases});
        let tmp = p.with_extension("json.tmp");
        if let Ok(s) = serde_json::to_string(&body) {
            if std::fs::write(&tmp, s).is_ok() {
                let _ = std::fs::rename(&tmp, &p);
            }
        }
        self.new_dirty.store(false, Ordering::Relaxed);
    }

    pub fn save_listing(&self) {
        let p = config::paths().listing_cache.clone();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let snap = self.listing.lock().unwrap().clone();
        let body = json!({"v": 2, "t": snap});
        let tmp = p.with_extension("json.tmp");
        if let Ok(s) = serde_json::to_string(&body) {
            if std::fs::write(&tmp, s).is_ok() {
                let _ = std::fs::rename(&tmp, &p);
            }
        }
    }

    pub fn stock_name(&self, base: &str) -> String {
        if base.is_empty() {
            return String::new();
        }
        let mut alts = vec![base.to_string()];
        if base.ends_with('B') && base.len() > 2 {
            alts.push(base[..base.len() - 1].to_string());
        } else {
            alts.push(format!("{}B", base));
        }
        for a in &alts {
            if let Some(n) = self.stock_names.get(a) {
                return n.clone();
            }
        }
        let rn = self.region_names.read().unwrap();
        for a in &alts {
            if let Some(n) = rn.get(a) {
                return n.clone();
            }
        }
        String::new()
    }

    /// 把「已有 TradFi 板块、却没有股票市场归属」的 base 排进归类队列
    pub fn queue_unregioned(&self) {
        let sectors = self.sectors.read().unwrap().clone();
        let regions = self.regions.read().unwrap().clone();
        let none = self.region_none.lock().unwrap().clone();
        let skip = self.sector_skip.lock().unwrap().clone();
        let mut n = 0;
        for (base, keys) in sectors.iter() {
            if regions.contains_key(base) || none.contains(base) || skip.contains(base) {
                continue;
            }
            if !keys.iter().any(|k| k == "TRADFI" || k == "PREIPO" || k == "PREMARKET") {
                continue;
            }
            {
                let mut pend = self.sector_pending.lock().unwrap();
                if pend.contains(base) {
                    continue;
                }
                pend.insert(base.clone());
            }
            if self.sector_tx.send(base.clone()).is_ok() {
                n += 1;
            } else {
                self.sector_pending.lock().unwrap().remove(base);
                break;
            }
        }
        if n > 0 {
            log(&format!("补历史股票的市场归属：排队 {} 个", n));
        }
    }

    pub fn note_new_symbol(&self, sym: &str) {
        let (base, _) = split_symbol(sym);
        let base = match base {
            Some(b) if !is_stable(&b) => b,
            _ => return,
        };
        {
            let mut pend = self.sector_pending.lock().unwrap();
            if self.sectors.read().unwrap().contains_key(&base)
                || pend.contains(&base)
                || self.sector_skip.lock().unwrap().contains(&base)
            {
                return;
            }
            pend.insert(base.clone());
        }
        if self.sector_tx.send(base.clone()).is_err() {
            self.sector_pending.lock().unwrap().remove(&base);
        }
    }

    pub fn note_new_listing(&self, sym: &str) {
        let (base, quote) = split_symbol(sym);
        let (base, quote) = match (base, quote) {
            (Some(b), Some(q)) if !is_stable(&b) => (b, q),
            _ => return,
        };
        let now = now_secs();
        {
            let mut seen = self.new_seen.lock().unwrap();
            if seen.contains(&base) {
                return;
            }
            seen.insert(base.clone());
            self.new_dirty.store(true, Ordering::Relaxed);
            if now < *self.new_armed_at.lock().unwrap() {
                return;
            }
            let item = json!({"b": base, "s": sym, "q": quote, "ts": now_ms()});
            let mut nl = self.new_list.lock().unwrap();
            nl.push(item.clone());
            let len = nl.len();
            if len > config::NEW_KEEP {
                let drop_n = len - config::NEW_KEEP;
                nl.drain(0..drop_n);
            }
            self.listing.lock().unwrap().entry(format!("{}USDT", base)).or_insert(now_ms());
            log(&format!("新品种上线：{}（{}）", base, quote));
            drop(seen);
            crate::app::app().hub.broadcast(json!({"t": "new", "d": [item]}));
        }
    }
}

/// 单币查现货标签
async fn fetch_spot_tags(http: &Http, base: &str) -> (Vec<String>, Vec<String>) {
    let path = format!("/bapi/asset/v1/public/asset-service/product/get-products?symbol={}USDT", base);
    if let Ok((200, body)) = http.via_socks("www.binance.com", &path, 20).await {
        if let Ok(v) = serde_json::from_str::<Value>(&body) {
            if let Some(rows) = v.get("data").and_then(|x| x.as_array()) {
                for r in rows {
                    if r.get("b").and_then(|x| x.as_str()) == Some(base) {
                        let tags: Vec<String> = r
                            .get("tags")
                            .and_then(|x| x.as_array())
                            .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
                            .unwrap_or_default();
                        let keys = keys_from_tags(&tags);
                        return (keys, tags);
                    }
                }
            }
        }
    }
    (Vec::new(), Vec::new())
}

/// 全量 exchangeInfo（缓存 10 分钟），只取需要的 base
async fn fetch_futures_subtypes(
    http: &Http,
    bases: &[String],
) -> (HashMap<String, Vec<String>>, HashMap<String, Vec<String>>) {
    let mut out: HashMap<String, HashSet<String>> = HashMap::new();
    let mut reg: HashMap<String, Vec<String>> = HashMap::new();
    let want: HashSet<&str> = bases.iter().map(|s| s.as_str()).collect();
    match http.cached_fapi("/fapi/v1/exchangeInfo", 600.0, 40).await {
        Ok(body) => {
            if let Ok(v) = serde_json::from_str::<Value>(&body) {
                if let Some(syms) = v.get("symbols").and_then(|x| x.as_array()) {
                    for s in syms {
                        let b = s.get("baseAsset").and_then(|x| x.as_str()).unwrap_or("");
                        if !want.contains(b) {
                            continue;
                        }
                        let ut = s.get("underlyingType").and_then(|x| x.as_str());
                        let subtypes: Vec<String> = s
                            .get("underlyingSubType")
                            .and_then(|x| x.as_array())
                            .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
                            .unwrap_or_default();
                        let keys = keys_from_futures(&subtypes, ut);
                        if !keys.is_empty() {
                            out.entry(b.to_string()).or_default().extend(keys);
                        }
                        let r = regions_of(b, ut);
                        if !r.is_empty() {
                            reg.insert(b.to_string(), r);
                        }
                    }
                }
            }
        }
        Err(e) => log(&format!("拉 exchangeInfo 失败: {}", e)),
    }
    let out2 = out
        .into_iter()
        .map(|(b, set)| {
            let keys = SECTOR_ORDER
                .iter()
                .filter(|k| set.contains(**k))
                .map(|k| k.to_string())
                .collect();
            (b, keys)
        })
        .collect();
    (out2, reg)
}

pub async fn classify_bases(bases: Vec<String>) -> HashMap<String, Vec<String>> {
    use futures_util::StreamExt;
    let app = crate::app::app();
    let http = app.http.clone();
    let mut got: HashMap<String, Vec<String>> = HashMap::new();
    let mut need_bulk: Vec<String> = Vec::new();
    let mut dirty = false;

    // 6 路并发查单币标签
    let fetched: Vec<(String, (Vec<String>, Vec<String>))> = futures_util::stream::iter(
        bases.iter().cloned().map(|b| {
            let h = http.clone();
            async move {
                let r = fetch_spot_tags(&h, &b).await;
                (b, r)
            }
        }),
    )
    .buffer_unordered(6)
    .collect()
    .await;

    let mut had_tags: HashSet<String> = HashSet::new();
    for (base, (keys, tags)) in &fetched {
        if !keys.is_empty() {
            got.insert(base.clone(), keys.clone());
        }
        if !tags.is_empty() {
            had_tags.insert(base.clone());
        }
        if keys.is_empty() || keys == &vec!["L1".to_string()] {
            need_bulk.push(base.clone());
        }
        for t in tags {
            if tag_map(t).is_none() {
                *app.meta.unknown_tags.lock().unwrap().entry(t.clone()).or_insert(0) += 1;
            }
        }
    }

    let regions_now = app.meta.regions.read().unwrap().clone();
    let need_region: Vec<String> = bases
        .iter()
        .filter(|b| {
            !regions_now.contains_key(*b)
                && got
                    .get(*b)
                    .map(|ks| ks.iter().any(|k| k == "TRADFI" || k == "PREIPO" || k == "PREMARKET"))
                    .unwrap_or(false)
        })
        .cloned()
        .collect();
    let has_need_region = !need_region.is_empty();
    let mut todo: Vec<String> = Vec::new();
    for b in need_bulk.into_iter().chain(need_region.into_iter()) {
        if !todo.contains(&b) {
            todo.push(b);
        }
    }

    let mut bulk_checked: HashSet<String> = HashSet::new();
    if !todo.is_empty() {
        let age = now_secs() - *app.meta.sector_bulk_at.lock().unwrap();
        let blind = todo.iter().any(|b| !had_tags.contains(b));
        if age > 6.0 * 3600.0 || has_need_region || blind {
            let (bulk, regs) = fetch_futures_subtypes(&http, &todo).await;
            bulk_checked = todo.iter().cloned().collect();
            *app.meta.sector_bulk_at.lock().unwrap() = now_secs();
            for (b, keys) in bulk {
                let mut merged_set: HashSet<String> = keys.into_iter().collect();
                if let Some(prev) = got.get(&b) {
                    merged_set.extend(prev.iter().cloned());
                }
                let merged: Vec<String> = SECTOR_ORDER
                    .iter()
                    .filter(|k| merged_set.contains(**k))
                    .map(|k| k.to_string())
                    .collect();
                if app.meta.sectors.read().unwrap().get(&b) == Some(&merged) {
                    got.remove(&b);
                } else {
                    got.insert(b, merged);
                }
            }
            let mut marked = 0;
            for b in &todo {
                if regs.contains_key(b) || app.meta.region_none.lock().unwrap().contains(b) {
                    continue;
                }
                let keys_now: Vec<String> = got
                    .get(b)
                    .cloned()
                    .or_else(|| app.meta.sectors.read().unwrap().get(b).cloned())
                    .unwrap_or_default();
                if keys_now.iter().any(|k| k == "TRADFI" || k == "PREIPO" || k == "PREMARKET") {
                    app.meta.region_none.lock().unwrap().insert(b.clone());
                    marked += 1;
                }
            }
            if !regs.is_empty() || marked > 0 {
                {
                    let mut rm = app.meta.regions.write().unwrap();
                    for (k, v) in &regs {
                        rm.insert(k.clone(), v.clone());
                    }
                }
                app.meta.region_added.lock().unwrap().extend(regs.clone());
                app.meta.save_sectors_local();
            }
            if !regs.is_empty() {
                let labels = app.meta.region_labels.read().unwrap().clone();
                let brief: Vec<String> = regs
                    .iter()
                    .take(4)
                    .map(|(b, v)| {
                        let names: Vec<String> = v
                            .iter()
                            .map(|k| labels.get(k).and_then(|x| x.as_str()).unwrap_or(k).to_string())
                            .collect();
                        format!("{}({})", b, names.join("/"))
                    })
                    .collect();
                log(&format!("补充股票市场归属 {} 个：{}", regs.len(), brief.join("、")));
                app.hub.broadcast(json!({"t": "reg", "d": regs}));
            }
        }
    }

    if !got.is_empty() {
        {
            let mut sm = app.meta.sectors.write().unwrap();
            for (k, v) in &got {
                sm.insert(k.clone(), v.clone());
            }
        }
        app.meta.sector_added.lock().unwrap().extend(got.clone());
        app.meta.save_sectors_local();
        let labels = app.meta.sector_labels.read().unwrap().clone();
        let brief: Vec<String> = got
            .iter()
            .take(4)
            .map(|(b, v)| {
                let names: Vec<String> = v
                    .iter()
                    .map(|k| labels.get(k).and_then(|x| x.as_str()).unwrap_or(k).to_string())
                    .collect();
                format!("{}({})", b, names.join("/"))
            })
            .collect();
        log(&format!("新币自动归类 {} 个：{}", got.len(), brief.join("、")));
        app.hub.broadcast(json!({"t": "sec", "d": got}));
    }

    {
        let mut pend = app.meta.sector_pending.lock().unwrap();
        for b in &bases {
            pend.remove(b);
            if got.contains_key(b) {
                app.meta.sector_fails.lock().unwrap().remove(b);
            } else if had_tags.contains(b) {
                app.meta.sector_skip.lock().unwrap().insert(b.clone());
                app.meta.sector_fails.lock().unwrap().remove(b);
                dirty = true;
            } else if bulk_checked.contains(b) {
                let n = {
                    let mut f = app.meta.sector_fails.lock().unwrap();
                    let e = f.entry(b.clone()).or_insert(0);
                    *e += 1;
                    *e
                };
                if n >= 3 {
                    app.meta.sector_skip.lock().unwrap().insert(b.clone());
                    app.meta.sector_fails.lock().unwrap().remove(b);
                    dirty = true;
                }
            }
        }
    }
    if dirty {
        app.meta.save_sectors_local();
    }
    got
}
