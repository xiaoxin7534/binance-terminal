//! HTTP 接口（axum）：/api/* + SSE + 静态资源
//! 对应原版 server.py 的 Handler

use crate::app::{app, funding_of, touch_user};
use crate::config::{is_stable, log, now_ms, now_secs, split_symbol};
use axum::extract::Query;
use axum::http::{header, StatusCode, Uri};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream;
use include_dir::{include_dir, Dir};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::time::Duration;
use tokio::sync::mpsc;

static WEB: Dir = include_dir!("$CARGO_MANIFEST_DIR/web");

pub fn router() -> Router {
    Router::new()
        .route("/api/stream", get(sse_handler))
        .route("/api/market", get(api_market))
        .route("/api/klines", get(api_klines))
        .route("/api/depth", get(api_depth))
        .route("/api/trades", get(api_trades))
        .route("/api/oihist", get(api_oihist))
        .route("/api/lsrh", get(api_lsrh))
        .route("/api/perp", get(api_perp))
        .route("/api/intraday", get(api_intraday))
        .route("/api/fundinghist", get(api_fundinghist))
        .route("/api/status", get(api_status))
        .route("/api/fvgscan", get(api_fvgscan).post(api_fvgscan_set))
        .route("/api/sub", post(api_sub))
        .route("/api/log", post(api_log))
        .fallback(static_handler)
}

fn q1<'a>(q: &'a HashMap<String, String>, k: &str, default: &'a str) -> String {
    q.get(k).cloned().unwrap_or_else(|| default.to_string())
}

fn qint(q: &HashMap<String, String>, k: &str, default: i64) -> i64 {
    q.get(k).and_then(|s| s.parse::<i64>().ok()).unwrap_or(default)
}

fn round_to(v: f64, n: i32) -> f64 {
    let m = 10f64.powi(n);
    (v * m).round() / m
}

/* ------------------------------------------------------------------ 静态资源 */

fn mime_of(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "pine" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

async fn static_handler(uri: Uri) -> Response {
    let raw = uri.path().trim_start_matches('/');
    if raw.is_empty() || raw == "index.html" {
        log(&format!("页面请求: {}", uri.path()));
    }
    let path = if raw.is_empty() { "index.html" } else { raw };
    match WEB.get_file(path) {
        Some(f) => {
            let mime = mime_of(path);
            (
                [(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "no-store")],
                f.contents(),
            )
                .into_response()
        }
        None => (StatusCode::NOT_FOUND, "404 Not Found").into_response(),
    }
}

/* ------------------------------------------------------------------ 行情 */

async fn api_market() -> Json<Value> {
    let a = app();
    let snap = a.hub.tickers.read().unwrap().clone();
    let fund = a.funding.lock().unwrap().clone();
    let sectors = a.meta.sectors.read().unwrap().clone();
    let regions = a.meta.regions.read().unwrap().clone();
    let listing = a.meta.listing.lock().unwrap().clone();
    let labels = a.meta.sector_labels.read().unwrap().clone();
    let rlabels = a.meta.region_labels.read().unwrap().clone();
    let rorder = a.meta.region_order.read().unwrap().clone();

    let mut rows: Vec<Value> = Vec::with_capacity(snap.len());
    for (sym, t) in snap.iter() {
        let perp = sym.ends_with("@f");
        let (base, quote) = split_symbol(sym);
        let (base, quote) = match (base, quote) {
            (Some(b), Some(q)) if !is_stable(&b) => (b, q),
            _ => continue,
        };
        let sec: Vec<String> = sectors.get(&base).cloned().unwrap_or_default();
        let mut reg: Vec<String> = regions.get(&base).cloned().unwrap_or_default();
        if reg.is_empty() {
            let n = base.chars().count();
            if n > 1 {
                let cut: String = base.chars().take(n - 1).collect();
                reg = regions.get(&cut).cloned().unwrap_or_default();
            }
        }
        let ln_key = if perp { sym[..sym.len() - 2].to_string() } else { sym.clone() };
        let mut row = json!({
            "s": sym, "b": base, "q": quote, "dp": t.dp,
            "mkt": if perp { "perp" } else { "spot" },
            "spd": round_to(a.hub.speed(sym, t.l), 3),
            "l": t.l, "chgp": round_to(t.chgp, 4),
            "o": t.o, "h": t.h, "lo": t.lo, "v": t.v, "qv": t.qv,
            "wavg": if t.v != 0.0 { t.qv / t.v } else { t.l },
            "sec": sec, "reg": reg,
            "ln": listing.get(&ln_key).copied(),
        });
        if !reg.is_empty() {
            row["nm"] = json!(a.meta.stock_name(&base));
        }
        if perp {
            let k = &sym[..sym.len() - 2];
            if let Some(f) = fund.get(k) {
                row["fr"] = json!(round_to(f.fr * 100.0, 6));
                row["nft"] = json!(f.nft);
                if f.mp != 0.0 {
                    row["mp"] = json!(f.mp);
                }
                if f.ip != 0.0 {
                    row["ip"] = json!(f.ip);
                }
            }
        }
        rows.push(row);
    }
    rows.sort_by(|x, y| {
        let a1 = x.get("qv").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let b1 = y.get("qv").and_then(|v| v.as_f64()).unwrap_or(0.0);
        b1.partial_cmp(&a1).unwrap_or(std::cmp::Ordering::Equal)
    });
    Json(json!({
        "ts": now_ms(),
        "rows": rows,
        "labels": labels,
        "regions": {"labels": rlabels, "order": rorder},
    }))
}

async fn api_klines(Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    touch_user();
    let a = app();
    let sym_in = q1(&q, "symbol", "BTCUSDT");
    let perp = sym_in.ends_with("@f");
    let sym = if perp { sym_in[..sym_in.len() - 2].to_string() } else { sym_in.to_uppercase() };
    let iv = q1(&q, "interval", "1m");
    let limit = qint(&q, "limit", 400).clamp(1, 1000) as usize;
    if let Some(b) = q.get("before").and_then(|s| s.parse::<i64>().ok()) {
        let out = a.klines.get_before(&a.http, perp, &sym, &iv, limit, b).await;
        let more = !out.is_empty();
        return Json(json!({"symbol": sym, "interval": iv, "k": out, "more": more}));
    }
    match a.klines.get(&a.http, perp, &sym, &iv, limit, false, false).await {
        Ok(out) => Json(json!({"symbol": sym, "interval": iv, "k": out})),
        Err(e) => Json(json!({"error": e, "symbol": sym, "interval": iv, "k": []})),
    }
}

async fn api_depth(Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    touch_user();
    let a = app();
    let sym_in = q1(&q, "symbol", "BTCUSDT");
    let perp = sym_in.ends_with("@f");
    let sym = if perp { sym_in[..sym_in.len() - 2].to_string() } else { sym_in.to_uppercase() };
    let limit0 = qint(&q, "limit", 20).clamp(1, 5000);
    let snap = |opts: &[i64], l: i64| -> i64 { opts.iter().find(|v| **v >= l).copied().unwrap_or(*opts.last().unwrap()) };
    let limit = if perp { snap(&[5, 10, 20, 50, 100, 500, 1000], limit0) } else { snap(&[5, 10, 20, 50, 100, 500, 1000, 5000], limit0) };
    let path = if perp {
        format!("/fapi/v1/depth?symbol={}&limit={}", sym, limit)
    } else {
        format!("/api/v3/depth?symbol={}&limit={}", sym, limit)
    };
    let body = if perp {
        a.http.cached_fapi(&path, 1.0, 30).await
    } else {
        a.http.cached_get(&path, 1.0, 25).await
    };
    let raw: Value = body.ok().and_then(|b| serde_json::from_str(&b).ok()).unwrap_or(Value::Null);
    let conv = |key: &str| -> Vec<[f64; 2]> {
        raw.get(key)
            .and_then(|x| x.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_array().filter(|a| a.len() >= 2).map(|a| {
                        [
                            a[0].as_str().and_then(|s| s.parse::<f64>().ok()).or_else(|| a[0].as_f64()).unwrap_or(0.0),
                            a[1].as_str().and_then(|s| s.parse::<f64>().ok()).or_else(|| a[1].as_f64()).unwrap_or(0.0),
                        ]
                    }))
                    .collect()
            })
            .unwrap_or_default()
    };
    Json(json!({"symbol": sym, "b": conv("bids"), "a": conv("asks")}))
}

async fn api_trades(Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    touch_user();
    let a = app();
    let sym_in = q1(&q, "symbol", "BTCUSDT");
    let perp = sym_in.ends_with("@f");
    let sym = if perp { sym_in[..sym_in.len() - 2].to_string() } else { sym_in.to_uppercase() };
    let limit = qint(&q, "limit", 30).clamp(1, 100);
    let path = if perp {
        format!("/fapi/v1/aggTrades?symbol={}&limit={}", sym, limit)
    } else {
        format!("/api/v3/aggTrades?symbol={}&limit={}", sym, limit)
    };
    let body = if perp { a.http.cached_fapi(&path, 2.0, 30).await } else { a.http.cached_get(&path, 2.0, 25).await };
    let raw: Value = body.ok().and_then(|b| serde_json::from_str(&b).ok()).unwrap_or(Value::Array(vec![]));
    let mut out: Vec<Value> = Vec::new();
    if let Some(arr) = raw.as_array() {
        for x in arr {
            let p = x.get("p").and_then(|v| v.as_str()).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
            let qv = x.get("q").and_then(|v| v.as_str()).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
            let t = x.get("T").and_then(|v| v.as_i64()).unwrap_or(0);
            let m = if x.get("m").and_then(|v| v.as_bool()).unwrap_or(false) { 1 } else { 0 };
            out.push(json!([p, qv, t, m]));
        }
    }
    Json(json!({"symbol": sym, "t": out}))
}

async fn api_oihist(Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    touch_user();
    let a = app();
    let sym = q1(&q, "symbol", "BTCUSDT").replace("@f", "").to_uppercase();
    let mut period = q1(&q, "period", "5m");
    if !["5m", "15m", "30m", "1h", "2h", "4h", "6h", "12h", "1d"].contains(&period.as_str()) {
        period = "5m".to_string();
    }
    let limit = qint(&q, "limit", 500).clamp(1, 500);
    let path = format!("/futures/data/openInterestHist?symbol={}&period={}&limit={}", sym, period, limit);
    let body = a.http.cached_fapi(&path, 120.0, 30).await.unwrap_or_else(|_| "[]".to_string());
    let raw: Value = serde_json::from_str(&body).unwrap_or(Value::Array(vec![]));
    let mut out: Vec<Value> = Vec::new();
    if let Some(arr) = raw.as_array() {
        for x in arr {
            let ts = x.get("timestamp").and_then(|v| v.as_i64()).unwrap_or(0);
            let oi = x.get("sumOpenInterest").and_then(|v| v.as_str()).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
            let oiv = x.get("sumOpenInterestValue").and_then(|v| v.as_str()).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
            out.push(json!([ts, oi, oiv]));
        }
    }
    Json(json!({"h": out}))
}

async fn api_lsrh(Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    touch_user();
    let a = app();
    let sym = q1(&q, "symbol", "BTCUSDT").replace("@f", "").to_uppercase();
    let mut period = q1(&q, "period", "5m");
    if !["5m", "15m", "30m", "1h", "2h", "4h", "6h", "12h", "1d"].contains(&period.as_str()) {
        period = "5m".to_string();
    }
    let limit = qint(&q, "limit", 60).clamp(1, 500);
    let path = format!("/futures/data/globalLongShortAccountRatio?symbol={}&period={}&limit={}", sym, period, limit);
    let body = a.http.cached_fapi(&path, 60.0, 30).await.unwrap_or_else(|_| "[]".to_string());
    let raw: Value = serde_json::from_str(&body).unwrap_or(Value::Array(vec![]));
    let mut out: Vec<Value> = Vec::new();
    if let Some(arr) = raw.as_array() {
        for x in arr {
            let ts = x.get("timestamp").and_then(|v| v.as_i64()).unwrap_or(0);
            let ratio = x.get("longShortRatio").and_then(|v| v.as_str()).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
            let la = x.get("longAccount").and_then(|v| v.as_str()).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
            out.push(json!([ts, ratio, la * 100.0]));
        }
    }
    Json(json!({"h": out}))
}

async fn api_perp(Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    touch_user();
    let a = app();
    let sym_in = q1(&q, "symbol", "BTCUSDT");
    let sym = if sym_in.ends_with("@f") { sym_in[..sym_in.len() - 2].to_uppercase() } else { sym_in.to_uppercase() };
    let now = now_secs();
    {
        let pc = a.perp_cache.lock().unwrap();
        if let Some((exp, v)) = pc.get(&sym) {
            if *exp > now {
                return Json(v.clone());
            }
        }
    }
    let (base, quote) = split_symbol(&sym);
    let f = funding_of(&sym);
    let mut out = json!({
        "symbol": sym, "base": base, "quote": quote, "mkt": "perp",
        "fr": f.as_ref().map(|x| round_to(x.fr * 100.0, 6)),
        "nft": f.as_ref().map(|x| x.nft),
        "mp": f.as_ref().map(|x| x.mp),
        "ip": f.as_ref().map(|x| x.ip),
    });
    let h = a.http.clone();
    let p_oi = format!("/fapi/v1/openInterest?symbol={}", sym);
    let p_lsr = format!("/futures/data/globalLongShortAccountRatio?symbol={}&period=5m&limit=1", sym);
    let (oi_r, lsr_r) = tokio::join!(
        async {
            tokio::time::timeout(Duration::from_secs(4), h.cached_fapi(&p_oi, 20.0, 12)).await.ok().and_then(|r| r.ok())
        },
        async {
            tokio::time::timeout(Duration::from_secs(4), h.cached_fapi(&p_lsr, 90.0, 12)).await.ok().and_then(|r| r.ok())
        }
    );
    if let Some(body) = oi_r {
        if let Ok(v) = serde_json::from_str::<Value>(&body) {
            if let Some(oi) = v.get("openInterest").and_then(|x| x.as_str()).and_then(|s| s.parse::<f64>().ok()) {
                out["oi"] = json!(oi);
            }
        }
    }
    if let Some(body) = lsr_r {
        if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&body) {
            if let Some(x) = arr.first() {
                if let Some(ratio) = x.get("longShortRatio").and_then(|v| v.as_str()).and_then(|s| s.parse::<f64>().ok()) {
                    out["lsr"] = json!(ratio);
                }
                if let Some(la) = x.get("longAccount").and_then(|v| v.as_str()).and_then(|s| s.parse::<f64>().ok()) {
                    out["longPct"] = json!(la * 100.0);
                }
            }
        }
    }
    {
        let mut pc = a.perp_cache.lock().unwrap();
        if pc.len() > 300 {
            pc.clear();
        }
        pc.insert(sym, (now_secs() + 10.0, out.clone()));
    }
    Json(out)
}

async fn api_intraday(Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    touch_user();
    let a = app();
    let sym_in = q1(&q, "symbol", "BTCUSDT");
    let perp = sym_in.ends_with("@f");
    let sym = if perp { sym_in[..sym_in.len() - 2].to_uppercase() } else { sym_in.to_uppercase() };
    let midnight = crate::config::local_midnight_ms();
    let days = qint(&q, "days", 1).clamp(1, 10);

    if days > 1 {
        let step = 300_000i64;
        let start = midnight - (days - 1) * 86_400_000;
        let ck = format!("{}:{}|{}d", if perp { "f" } else { "s" }, sym, days);
        let now = now_secs();
        {
            let c = a.intraday_cache.lock().unwrap();
            if let Some((exp, v)) = c.get(&ck) {
                if *exp > now {
                    return Json(v.clone());
                }
            }
        }
        let h = a.http.clone();
        let fetch = |st: i64| {
            let h = h.clone();
            let sym = sym.clone();
            async move {
                let path = if perp {
                    format!("/fapi/v1/klines?symbol={}&interval=5m&startTime={}&limit=1000", sym, st)
                } else {
                    format!("/api/v3/klines?symbol={}&interval=5m&startTime={}&limit=1000", sym, st)
                };
                let body = if perp { h.cached_fapi(&path, 20.0, 30).await } else { h.cached_get(&path, 20.0, 25).await };
                let v: Value = body.ok().and_then(|b| serde_json::from_str(&b).ok()).unwrap_or(Value::Array(vec![]));
                v.as_array().cloned().unwrap_or_default()
            }
        };
        let (r1, r2) = tokio::join!(fetch(start), fetch(start + 1000 * step));
        let mut out: Vec<Value> = Vec::new();
        out.extend(r1);
        out.extend(r2);
        let ts = |x: &Value| x.get(0).and_then(|v| v.as_i64()).unwrap_or(0);
        out.sort_by_key(ts);
        out.retain(|r| ts(r) >= start);
        if out.is_empty() {
            return Json(json!({"symbol": sym, "o": null, "k": [], "days": days}));
        }
        let o = out[0].get(1).and_then(|v| v.as_str()).and_then(|s| s.parse::<f64>().ok());
        let k: Vec<Value> = out
            .iter()
            .map(|r| {
                json!([
                    r.get(0).and_then(|v| v.as_i64()).unwrap_or(0),
                    r.get(4).and_then(|v| v.as_str()).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0),
                    r.get(5).and_then(|v| v.as_str()).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0),
                ])
            })
            .collect();
        let payload = json!({"symbol": sym, "o": o, "days": days, "step": 300, "k": k});
        {
            let mut c = a.intraday_cache.lock().unwrap();
            if c.len() > 200 {
                c.clear();
            }
            c.insert(ck, (now + 20.0, payload.clone()));
        }
        return Json(payload);
    }

    let day = crate::config::local_day_str();
    let ck = format!("{}:{}|{}", if perp { "f" } else { "s" }, sym, day);
    let now = now_secs();
    {
        let c = a.intraday_cache.lock().unwrap();
        if let Some((exp, v)) = c.get(&ck) {
            if *exp > now {
                return Json(v.clone());
            }
        }
    }
    let h = a.http.clone();
    let fetch = |st: i64| {
        let h = h.clone();
        let sym = sym.clone();
        async move {
            let path = if perp {
                format!("/fapi/v1/klines?symbol={}&interval=1m&startTime={}&limit=1000", sym, st)
            } else {
                format!("/api/v3/klines?symbol={}&interval=1m&startTime={}&limit=1000", sym, st)
            };
            let body = if perp { h.cached_fapi(&path, 20.0, 30).await } else { h.cached_get(&path, 20.0, 25).await };
            let v: Value = body.ok().and_then(|b| serde_json::from_str(&b).ok()).unwrap_or(Value::Array(vec![]));
            v.as_array().cloned().unwrap_or_default()
        }
    };
    let (r1, r2) = tokio::join!(fetch(midnight), fetch(midnight + 1000 * 60_000));
    let mut out: Vec<Value> = Vec::new();
    out.extend(r1);
    out.extend(r2);
    let ts = |x: &Value| x.get(0).and_then(|v| v.as_i64()).unwrap_or(0);
    out.sort_by_key(ts);
    if out.is_empty() {
        return Json(json!({"symbol": sym, "o": null, "k": []}));
    }
    let o = out[0].get(1).and_then(|v| v.as_str()).and_then(|s| s.parse::<f64>().ok());
    let k: Vec<Value> = out
        .iter()
        .map(|r| {
            json!([
                r.get(0).and_then(|v| v.as_i64()).unwrap_or(0),
                r.get(4).and_then(|v| v.as_str()).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0),
                r.get(5).and_then(|v| v.as_str()).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0),
            ])
        })
        .collect();
    let payload = json!({"symbol": sym, "o": o, "k": k});
    {
        let mut c = a.intraday_cache.lock().unwrap();
        if c.len() > 200 {
            c.clear();
        }
        c.insert(ck, (now + 12.0, payload.clone()));
    }
    Json(payload)
}

async fn api_fundinghist(Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    touch_user();
    let a = app();
    let sym_in = q1(&q, "symbol", "BTCUSDT");
    let sym = if sym_in.ends_with("@f") { sym_in[..sym_in.len() - 2].to_uppercase() } else { sym_in.to_uppercase() };
    let path = format!("/fapi/v1/fundingRate?symbol={}&limit=12", sym);
    match a.http.cached_fapi(&path, 300.0, 30).await {
        Ok(body) => {
            let raw: Value = serde_json::from_str(&body).unwrap_or(Value::Array(vec![]));
            let mut h: Vec<Value> = Vec::new();
            if let Some(arr) = raw.as_array() {
                for x in arr {
                    let t = x.get("fundingTime").and_then(|v| v.as_i64()).unwrap_or(0);
                    let r = x.get("fundingRate").and_then(|v| v.as_str()).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
                    h.push(json!([t, round_to(r * 100.0, 6)]));
                }
            }
            Json(json!({"symbol": sym, "h": h}))
        }
        Err(e) => Json(json!({"symbol": sym, "h": [], "error": e})),
    }
}

async fn api_status() -> Json<Value> {
    let a = app();
    let explicit = a.hub.explicit.read().unwrap().len();
    let top = a.hub.top.read().unwrap().len();
    let wk = a.hub.want_klines.read().unwrap().len();
    let last = *a.hub.last_ws_msg.lock().unwrap();
    Json(json!({
        "ws": a.hub.ws_connected.load(std::sync::atomic::Ordering::Relaxed),
        "msgs": a.hub.msg_count.load(std::sync::atomic::Ordering::Relaxed),
        "tickers": a.hub.tickers.read().unwrap().len(),
        "clients": a.hub.client_count(),
        "streams": explicit + top + wk,
        "last": (last * 1000.0) as i64,
        "fut": *a.fut_state.lock().await,
        "futdepth": *a.fut_depth_state.lock().await,
        "depth": a.hub.depth_symbol.read().unwrap().clone().unwrap_or_default(),
        "trades": a.hub.trade_symbol.read().unwrap().clone().unwrap_or_default(),
        "fvg": crate::fvgscan::summary(),
    }))
}

async fn api_fvgscan() -> Json<Value> {
    Json(crate::fvgscan::state_json())
}

async fn api_fvgscan_set(Json(body): Json<Value>) -> Json<Value> {
    let on = body.get("on").and_then(|x| x.as_bool());
    let iv = body.get("interval").or_else(|| body.get("iv")).and_then(|x| x.as_str()).map(|s| s.to_string());
    Json(crate::fvgscan::set_config(on, iv))
}

async fn api_sub(Json(body): Json<Value>) -> Json<Value> {
    let a = app();
    let tickers = body.get("tickers").and_then(|x| x.as_array()).map(|arr| {
        arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect::<Vec<String>>()
    });
    let klines = body.get("klines").and_then(|x| x.as_array()).map(|arr| {
        arr.iter()
            .filter_map(|v| {
                let a = v.as_array()?;
                if a.len() >= 2 {
                    Some((a[0].as_str()?.to_string(), a[1].as_str()?.to_string()))
                } else {
                    None
                }
            })
            .collect::<Vec<(String, String)>>()
    });
    let depth = body.get("depth").and_then(|x| x.as_str()).map(|s| s.to_string());
    let trades = body.get("trades").and_then(|x| x.as_str()).map(|s| s.to_string());
    a.hub.set_wanted(tickers, klines, depth, trades);
    Json(json!({"ok": true}))
}

async fn api_log(Json(body): Json<Value>) -> Json<Value> {
    let msg = body.get("msg").and_then(|x| x.as_str()).unwrap_or("");
    if !msg.is_empty() {
        let msg = msg.chars().take(2000).collect::<String>();
        let key: String = msg.chars().take(160).collect();
        let a = app();
        let now = now_secs();
        let mut seen = a.front_log_seen.lock().unwrap();
        let dup = seen.get(&key).map(|t| now - *t < 300.0).unwrap_or(false);
        if !dup {
            seen.insert(key, now);
            if seen.len() > 500 {
                seen.clear();
            }
            drop(seen);
            let p = crate::config::paths().front_log.clone();
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let url = body.get("url").and_then(|x| x.as_str()).unwrap_or("");
            let stack: String = body.get("stack").and_then(|x| x.as_str()).unwrap_or("").chars().take(4000).collect();
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
                use std::io::Write;
                let _ = writeln!(f, "[{}] {}\n  url={}\n  stack={}", crate::config::time_hms(), msg, url, stack);
            }
        }
    }
    Json(json!({"ok": true}))
}

/* ------------------------------------------------------------------ SSE */

async fn sse_handler() -> Sse<impl stream::Stream<Item = Result<Event, Infallible>>> {
    let a = app();
    let (tx, mut rx) = mpsc::channel::<String>(1200);
    let hello = {
        let n = a.hub.tickers.read().unwrap().len();
        let ws = a.hub.ws_connected.load(std::sync::atomic::Ordering::Relaxed);
        json!({"t": "hi", "ws": ws, "n": n}).to_string()
    };
    let _ = tx.try_send(hello);
    a.hub.add_client(tx);
    log(&format!("界面已连接（{} 个客户端）", a.hub.client_count()));
    let s = stream::unfold(rx, |mut rx| async move {
        match rx.recv().await {
            Some(msg) => Some((Ok(Event::default().data(msg)), rx)),
            None => None,
        }
    });
    Sse::new(s).keep_alive(KeepAlive::new().interval(Duration::from_secs(12)).text("ping"))
}
