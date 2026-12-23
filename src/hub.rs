//! 行情中枢：tickers / dirty / SSE 客户端 / 涨速 / 订阅集合

use crate::config::{self, log, now_secs, price_dp, seed_set, split_symbol, is_stable};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};
use tokio::sync::mpsc;

#[derive(Clone, Serialize, Deserialize)]
pub struct Ticker {
    pub l: f64,
    pub chgp: f64,
    pub h: f64,
    pub lo: f64,
    pub v: f64,
    pub qv: f64,
    pub o: f64,
    pub dp: u32,
    pub ts: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mkt: Option<String>,
}

pub struct Hub {
    pub tickers: RwLock<HashMap<String, Ticker>>,
    pub dirty: Mutex<HashSet<String>>,
    pub clients: Mutex<Vec<mpsc::Sender<String>>>,
    pub explicit: RwLock<HashSet<String>>,
    pub top: RwLock<HashSet<String>>,
    pub want_klines: RwLock<HashSet<(String, String)>>,
    pub depth_symbol: RwLock<Option<String>>,
    pub trade_symbol: RwLock<Option<String>>,
    pub ws_connected: AtomicBool,
    pub msg_count: AtomicU64,
    pub last_ws_msg: Mutex<f64>,
    pub snaps: Mutex<VecDeque<HashMap<String, f64>>>,
}

impl Hub {
    pub fn new() -> Self {
        let mut h = Hub {
            tickers: RwLock::new(HashMap::new()),
            dirty: Mutex::new(HashSet::new()),
            clients: Mutex::new(Vec::new()),
            explicit: RwLock::new(seed_set()),
            top: RwLock::new(HashSet::new()),
            want_klines: RwLock::new(HashSet::new()),
            depth_symbol: RwLock::new(None),
            trade_symbol: RwLock::new(None),
            ws_connected: AtomicBool::new(false),
            msg_count: AtomicU64::new(0),
            last_ws_msg: Mutex::new(0.0),
            snaps: Mutex::new(VecDeque::new()),
        };
        h.load_cache();
        h
    }

    fn load_cache(&mut self) {
        let p = config::paths().ticker_cache.clone();
        if let Ok(text) = std::fs::read_to_string(&p) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                let ts = v.get("ts").and_then(|x| x.as_f64()).unwrap_or(0.0);
                if now_secs() - ts < 86400.0 * 30.0 {
                    if let Some(t) = v.get("t") {
                        if let Ok(map) = serde_json::from_value::<HashMap<String, Ticker>>(t.clone()) {
                            log(&format!("载入本地行情快照 {} 个交易对", map.len()));
                            *self.tickers.write().unwrap() = map;
                        }
                    }
                }
            }
        }
    }

    pub fn save_cache(&self) {
        let snap = self.tickers.read().unwrap().clone();
        let p = config::paths().ticker_cache.clone();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let body = json!({"ts": now_secs(), "t": snap});
        if let Ok(s) = serde_json::to_string(&body) {
            let tmp = p.with_extension("json.tmp");
            if std::fs::write(&tmp, s).is_ok() {
                let _ = std::fs::rename(&tmp, &p);
            }
        }
    }

    pub fn add_client(&self, tx: mpsc::Sender<String>) {
        let mut c = self.clients.lock().unwrap();
        c.push(tx);
    }

    pub fn client_count(&self) -> usize {
        self.clients.lock().unwrap().len()
    }

    pub fn broadcast(&self, obj: Value) {
        let payload = serde_json::to_string(&obj).unwrap_or_default();
        let mut c = self.clients.lock().unwrap();
        c.retain(|tx| !tx.is_closed());
        for tx in c.iter() {
            let _ = tx.try_send(payload.clone());
        }
    }

    pub fn set_wanted(
        &self,
        tickers: Option<Vec<String>>,
        klines: Option<Vec<(String, String)>>,
        depth: Option<String>,
        trades: Option<String>,
    ) {
        if let Some(t) = tickers {
            let mut set: HashSet<String> = t.into_iter().collect();
            set.extend(seed_set());
            *self.explicit.write().unwrap() = set;
        }
        *self.want_klines.write().unwrap() = klines.unwrap_or_default().into_iter().collect();
        // 和原版一致：传空 / null 也要清掉（面板收起后要停止订阅）
        *self.depth_symbol.write().unwrap() = depth.filter(|s| !s.is_empty());
        *self.trade_symbol.write().unwrap() = trades.filter(|s| !s.is_empty());
    }

    pub fn rebalance(&self) {
        let t = self.tickers.read().unwrap();
        let mut ranked: Vec<(&String, &Ticker)> = t.iter().collect();
        ranked.sort_by(|a, b| b.1.qv.partial_cmp(&a.1.qv).unwrap_or(std::cmp::Ordering::Equal));
        let top: HashSet<String> = ranked.iter().take(config::TOP_TICKER_STREAMS).map(|(k, _)| (*k).clone()).collect();
        *self.top.write().unwrap() = top;
    }

    /// 现货流要订阅的流名集合
    pub fn desired_streams(&self) -> HashSet<String> {
        let mut s: HashSet<String> = HashSet::new();
        s.insert("!miniTicker@arr".to_string());
        {
            let t = self.tickers.read().unwrap();
            let mut spot: Vec<(&String, &Ticker)> = t.iter().filter(|(k, _)| !k.contains('@')).collect();
            spot.sort_by(|a, b| b.1.qv.partial_cmp(&a.1.qv).unwrap_or(std::cmp::Ordering::Equal));
            for (k, _) in spot.iter().take(config::MAX_TICKER_STREAMS) {
                s.insert(format!("{}@miniTicker", k.to_lowercase()));
            }
            for sym in config::SEED_SYMBOLS {
                s.insert(format!("{}@miniTicker", sym.to_lowercase()));
            }
        }
        for (sym, iv) in self.want_klines.read().unwrap().iter() {
            if sym.ends_with("@f") {
                continue;
            }
            s.insert(format!("{}@kline_{}", sym.to_lowercase(), iv));
        }
        if let Some(d) = self.depth_symbol.read().unwrap().as_ref() {
            if !d.ends_with("@f") {
                s.insert(format!("{}@depth20@100ms", d.to_lowercase()));
            }
        }
        if let Some(tr) = self.trade_symbol.read().unwrap().as_ref() {
            if !tr.ends_with("@f") {
                s.insert(format!("{}@aggTrade", tr.to_lowercase()));
            }
        }
        s
    }

    /// 相对最早一份快照（约 60~70 秒前）的涨速 %
    pub fn speed(&self, sym: &str, price: f64) -> f64 {
        if price == 0.0 {
            return 0.0;
        }
        let snaps = self.snaps.lock().unwrap();
        if let Some(first) = snaps.front() {
            if let Some(p0) = first.get(sym) {
                if *p0 != 0.0 {
                    return (price - p0) / p0 * 100.0;
                }
            }
        }
        0.0
    }

    /// 合约 ticker（WS 的 24hrTicker 或 REST 24hr）写入
    pub fn on_futures_ticker(&self, m: &Value, rest: bool) {
        let sym = match m.get("s").and_then(|x| x.as_str()) {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => return,
        };
        let key = format!("{}@f", sym);
        let last_s = match m.get("c").and_then(|x| x.as_str()) {
            Some(s) => s.to_string(),
            None => match m.get("c").and_then(|x| x.as_f64()) {
                Some(f) => f.to_string(),
                None => return,
            },
        };
        let last: f64 = match last_s.parse() {
            Ok(v) => v,
            Err(_) => return,
        };
        let op: f64 = m.get("o").and_then(|x| x.as_str()).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
        let op = if op == 0.0 { last } else { op };
        let fnum = |k: &str| -> f64 {
            match m.get(k) {
                Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
                Some(Value::String(s)) => s.parse::<f64>().unwrap_or(0.0),
                _ => 0.0,
            }
        };
        let dp = price_dp(&last_s);
        let (is_new, ts) = {
            let mut t = self.tickers.write().unwrap();
            let old = t.get(&key).cloned();
            let dp2 = match &old {
                Some(o) if o.dp > dp => o.dp,
                _ => dp,
            };
            let ts = now_secs();
            t.insert(
                key.clone(),
                Ticker {
                    l: last,
                    chgp: fnum("P"),
                    h: fnum("h"),
                    lo: fnum("l"),
                    v: fnum("v"),
                    qv: fnum("q"),
                    o: op,
                    dp: dp2,
                    ts,
                    mkt: Some("perp".to_string()),
                },
            );
            (old.is_none(), ts)
        };
        self.dirty.lock().unwrap().insert(key.clone());
        if !rest {
            self.msg_count.fetch_add(1, Ordering::Relaxed);
            *self.last_ws_msg.lock().unwrap() = ts;
        }
        if is_new {
            crate::app::app().meta.note_new_symbol(&key);
            crate::app::app().meta.note_new_listing(&key);
        }
    }

    /// 现货 miniTicker 写入
    pub fn on_mini_ticker(&self, m: &Value) {
        let sym = match m.get("s").and_then(|x| x.as_str()) {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => return,
        };
        let (base, _) = split_symbol(&sym);
        let base = match base {
            Some(b) if !is_stable(&b) => b,
            Some(_) => return,
            None => return,
        };
        let _ = base;
        let last_s = match m.get("c").and_then(|x| x.as_str()) {
            Some(s) => s.to_string(),
            None => match m.get("c").and_then(|x| x.as_f64()) {
                Some(f) => f.to_string(),
                None => return,
            },
        };
        let last: f64 = match last_s.parse() {
            Ok(v) => v,
            Err(_) => return,
        };
        let op: f64 = m.get("o").and_then(|x| x.as_str()).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
        let op = if op == 0.0 { last } else { op };
        let fnum = |k: &str| -> f64 {
            match m.get(k) {
                Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
                Some(Value::String(s)) => s.parse::<f64>().unwrap_or(0.0),
                _ => 0.0,
            }
        };
        let chgp = if op != 0.0 { (last - op) / op * 100.0 } else { 0.0 };
        let dp = price_dp(&last_s);
        let ts = now_secs();
        let is_new = {
            let mut t = self.tickers.write().unwrap();
            let old = t.get(&sym).cloned();
            let dp2 = match &old {
                Some(o) if o.dp > dp => o.dp,
                _ => dp,
            };
            t.insert(
                sym.clone(),
                Ticker {
                    l: last,
                    chgp,
                    h: fnum("h"),
                    lo: fnum("l"),
                    v: fnum("v"),
                    qv: fnum("q"),
                    o: op,
                    dp: dp2,
                    ts,
                    mkt: None,
                },
            );
            old.is_none()
        };
        self.dirty.lock().unwrap().insert(sym.clone());
        self.msg_count.fetch_add(1, Ordering::Relaxed);
        *self.last_ws_msg.lock().unwrap() = ts;
        if is_new {
            crate::app::app().meta.note_new_symbol(&sym);
            crate::app::app().meta.note_new_listing(&sym);
        }
    }
}
