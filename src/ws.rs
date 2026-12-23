//! 币安 WebSocket 流：现货 / 合约 / 合约盘口
//! 对应原版 server.py 的 StreamWorker / FuturesWorker / DepthWorker

use crate::app::app;
use crate::config::{self, log, now_secs, Proxy, FWS_DEPTH_PATH, FWS_HOST, FWS_PATH, WS_HOST};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use rustls::pki_types::ServerName;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Mutex as AsyncMutex;
use tokio_rustls::TlsConnector;

trait IoStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> IoStream for T {}
type BoxStream = Box<dyn IoStream>;
type WsStream = tokio_tungstenite::WebSocketStream<BoxStream>;

fn roots() -> Arc<rustls::RootCertStore> {
    static R: OnceLock<Arc<rustls::RootCertStore>> = OnceLock::new();
    R.get_or_init(|| {
        let mut store = rustls::RootCertStore::empty();
        store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        Arc::new(store)
    })
    .clone()
}

async fn ws_connect(host: &str, path: &str, proxy: Option<&Proxy>, timeout_secs: u64) -> Result<WsStream, String> {
    let to = Duration::from_secs(timeout_secs);
    let tcp: BoxStream = match proxy {
        Some(p) => {
            let s = tokio::time::timeout(to, tokio_socks::tcp::Socks5Stream::connect((p.0.as_str(), p.1), (host, 443)))
                .await
                .map_err(|_| "socks connect timeout".to_string())?
                .map_err(|e| format!("socks connect: {}", e))?;
            Box::new(s.into_inner())
        }
        None => {
            let s = tokio::time::timeout(to, tokio::net::TcpStream::connect((host, 443)))
                .await
                .map_err(|_| "tcp connect timeout".to_string())?
                .map_err(|e| format!("tcp connect: {}", e))?;
            let _ = s.set_nodelay(true);
            Box::new(s)
        }
    };
    let cfg = rustls::ClientConfig::builder()
        .with_root_certificates((*roots()).clone())
        .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(cfg));
    let sn = ServerName::try_from(host.to_string()).map_err(|e| format!("bad host: {}", e))?;
    let tls = tokio::time::timeout(to, connector.connect(sn, tcp))
        .await
        .map_err(|_| "tls timeout".to_string())?
        .map_err(|e| format!("tls: {}", e))?;
    let url = format!("wss://{}{}", host, path);
    let (ws, _resp) = tokio_tungstenite::client_async(url, Box::new(tls) as BoxStream)
        .await
        .map_err(|e| format!("ws handshake: {}", e))?;
    Ok(ws)
}

async fn sync_subs(ws: &mut WsStream, applied: &mut HashSet<String>, desired: HashSet<String>, chunk: usize) -> Result<(), String> {
    if desired == *applied {
        return Ok(());
    }
    let mut add: Vec<String> = desired.difference(applied).cloned().collect();
    let mut rem: Vec<String> = applied.difference(&desired).cloned().collect();
    add.sort();
    rem.sort();
    for (i, part) in rem.chunks(chunk).enumerate() {
        let msg = json!({"method": "UNSUBSCRIBE", "params": part, "id": 900 + i * 100});
        ws.send(tokio_tungstenite::tungstenite::Message::Text(msg.to_string().into()))
            .await
            .map_err(|e| e.to_string())?;
        tokio::time::sleep(Duration::from_millis(260)).await;
    }
    for (i, part) in add.chunks(chunk).enumerate() {
        let msg = json!({"method": "SUBSCRIBE", "params": part, "id": 100 + i * 100});
        ws.send(tokio_tungstenite::tungstenite::Message::Text(msg.to_string().into()))
            .await
            .map_err(|e| e.to_string())?;
        tokio::time::sleep(Duration::from_millis(260)).await;
    }
    *applied = desired;
    Ok(())
}

fn num(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(0.0),
        Value::String(s) => s.parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    }
}

fn pairs(v: &Value) -> Vec<[f64; 2]> {
    let mut out = Vec::new();
    if let Some(arr) = v.as_array() {
        for x in arr.iter().take(20) {
            if let Some(a) = x.as_array() {
                if a.len() >= 2 {
                    out.push([num(&a[0]), num(&a[1])]);
                }
            }
        }
    }
    out
}

/* ------------------------------------------------------------------ 现货流 */

pub async fn stream_worker() {
    let mut backoff = 1.0f64;
    loop {
        if let Err(e) = stream_session().await {
            log(&format!("行情流断开: {}", e));
        }
        let a = app();
        a.hub.ws_connected.store(false, std::sync::atomic::Ordering::Relaxed);
        a.hub.broadcast(json!({"t": "ws", "up": false}));
        tokio::time::sleep(Duration::from_secs_f64(backoff)).await;
        backoff = (backoff * 1.8).min(20.0);
        if a.hub.msg_count.load(std::sync::atomic::Ordering::Relaxed) > 0 && backoff > 4.0 {
            backoff = 4.0;
        }
    }
}

async fn stream_session() -> Result<(), String> {
    log("连接币安行情流 ...");
    let mut ws = ws_connect(WS_HOST, "/stream", None, 15).await?;
    let a = app();
    a.hub.ws_connected.store(true, std::sync::atomic::Ordering::Relaxed);
    log("行情流已连接");
    a.hub.broadcast(json!({"t": "ws", "up": true}));
    let mut applied: HashSet<String> = HashSet::new();
    let mut last_sync = 0.0f64;
    let mut last_ping = 0.0f64;
    loop {
        let now = now_secs();
        if now - last_sync > 0.4 {
            let desired = a.hub.desired_streams();
            sync_subs(&mut ws, &mut applied, desired, 100).await?;
            last_sync = now;
        }
        if now - last_ping > 150.0 {
            let _ = ws.send(tokio_tungstenite::tungstenite::Message::Ping(Bytes::new())).await;
            last_ping = now;
        }
        match tokio::time::timeout(Duration::from_millis(200), ws.next()).await {
            Err(_) => continue,
            Ok(None) => return Err("server closed".into()),
            Ok(Some(Err(e))) => return Err(e.to_string()),
            Ok(Some(Ok(msg))) => handle_spot_msg(msg),
        }
    }
}

fn handle_spot_msg(msg: tokio_tungstenite::tungstenite::Message) {
    use tokio_tungstenite::tungstenite::Message;
    match msg {
        Message::Text(txt) => {
            if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                dispatch_spot(&v);
            }
        }
        Message::Ping(p) => {
            // tungstenite 会自动排队 pong；这里不用手动处理
            let _ = p;
        }
        Message::Close(_) => {}
        _ => {}
    }
}

fn dispatch_spot(v: &Value) {
    let a = app();
    let hub = &a.hub;
    let stream = v.get("stream").and_then(|x| x.as_str()).unwrap_or("");
    let null = Value::Null;
    let data = if !stream.is_empty() { v.get("data").unwrap_or(&null) } else { v };

    if stream == "!miniTicker@arr" {
        if let Some(arr) = data.as_array() {
            for m in arr {
                hub.on_mini_ticker(m);
            }
        }
        return;
    }
    if stream.contains("@depth") {
        if data.get("bids").is_some() {
            let sym = stream.split('@').next().unwrap_or("").to_uppercase();
            hub.broadcast(json!({
                "t": "d", "s": sym,
                "b": pairs(data.get("bids").unwrap_or(&null)),
                "a": pairs(data.get("asks").unwrap_or(&null)),
            }));
        }
        return;
    }
    if let Some(arr) = data.as_array() {
        for m in arr {
            if m.get("e").and_then(|x| x.as_str()) == Some("24hrMiniTicker") {
                hub.on_mini_ticker(m);
            }
        }
        return;
    }
    if !data.is_object() {
        return;
    }
    match data.get("e").and_then(|x| x.as_str()).unwrap_or("") {
        "24hrMiniTicker" => hub.on_mini_ticker(data),
        "kline" => {
            if let Some(k) = data.get("k") {
                hub.broadcast(json!({
                    "t": "k", "s": k.get("s"), "i": k.get("i"),
                    "d": [k.get("t"), num(k.get("o").unwrap_or(&null)), num(k.get("h").unwrap_or(&null)),
                          num(k.get("l").unwrap_or(&null)), num(k.get("c").unwrap_or(&null)),
                          num(k.get("v").unwrap_or(&null)), num(k.get("q").unwrap_or(&null)),
                          num(k.get("V").unwrap_or(&null)), if k.get("x").and_then(|x| x.as_bool()).unwrap_or(false) { 1 } else { 0 }]
                }));
            }
        }
        "aggTrade" => {
            hub.broadcast(json!({
                "t": "r", "s": data.get("s"), "p": num(data.get("p").unwrap_or(&null)),
                "q": num(data.get("q").unwrap_or(&null)),
                "m": if data.get("m").and_then(|x| x.as_bool()).unwrap_or(false) { 1 } else { 0 },
                "T": data.get("T")
            }));
        }
        _ => {}
    }
}

/* ------------------------------------------------------------------ 合约流 */

pub async fn futures_worker() {
    let mut backoff = 5.0f64;
    loop {
        match futures_session().await {
            Ok(()) => backoff = 5.0,
            Err(e) => {
                if e.contains("451") {
                    *app().fut_state.lock().await = "blocked".to_string();
                    log(&format!("合约行情不可用：{}（代理节点被币安限制）", e));
                    tokio::time::sleep(Duration::from_secs(600)).await;
                    continue;
                }
                *app().fut_state.lock().await = "off".to_string();
                log(&format!("合约行情断开: {}", e));
            }
        }
        tokio::time::sleep(Duration::from_secs_f64(backoff)).await;
        backoff = (backoff * 1.6).min(60.0);
    }
}

fn futures_wanted() -> HashSet<String> {
    let a = app();
    let mut want: HashSet<String> = HashSet::new();
    want.insert("!ticker@arr".to_string());
    for (sym, iv) in a.hub.want_klines.read().unwrap().iter() {
        if let Some(s) = sym.strip_suffix("@f") {
            want.insert(format!("{}@kline_{}", s.to_lowercase(), iv));
        }
    }
    if let Some(tr) = a.hub.trade_symbol.read().unwrap().as_ref() {
        if let Some(s) = tr.strip_suffix("@f") {
            want.insert(format!("{}@aggTrade", s.to_lowercase()));
        }
    }
    want
}

async fn futures_session() -> Result<(), String> {
    let px = match config::proxy() {
        Some(p) => p,
        None => {
            *app().fut_state.lock().await = "off".to_string();
            return Err("未检测到代理".into());
        }
    };
    log("连接币安合约行情流（经代理）...");
    let mut ws = ws_connect(FWS_HOST, FWS_PATH, Some(px), 20).await?;
    *app().fut_state.lock().await = "ok".to_string();
    log("合约行情流已连接");
    let mut applied: HashSet<String> = HashSet::new();
    let mut last_sync = 0.0f64;
    let mut last_ping = 0.0f64;
    loop {
        let now = now_secs();
        if now - last_sync > 0.4 {
            sync_subs(&mut ws, &mut applied, futures_wanted(), 40).await?;
            last_sync = now;
        }
        if now - last_ping > 150.0 {
            let _ = ws.send(tokio_tungstenite::tungstenite::Message::Ping(Bytes::new())).await;
            last_ping = now;
        }
        match tokio::time::timeout(Duration::from_millis(200), ws.next()).await {
            Err(_) => continue,
            Ok(None) => return Err("server closed".into()),
            Ok(Some(Err(e))) => return Err(e.to_string()),
            Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Text(txt)))) => {
                if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                    dispatch_futures(&v);
                }
            }
            Ok(Some(Ok(_))) => {}
        }
    }
}

fn dispatch_futures(v: &Value) {
    let a = app();
    let hub = &a.hub;
    let null = Value::Null;
    let data = v.get("data").unwrap_or(v);
    if let Some(arr) = data.as_array() {
        for x in arr {
            if x.get("e").and_then(|e| e.as_str()) == Some("24hrTicker") {
                hub.on_futures_ticker(x, false);
            }
        }
        return;
    }
    if !data.is_object() {
        return;
    }
    match data.get("e").and_then(|x| x.as_str()).unwrap_or("") {
        "kline" => {
            if let Some(k) = data.get("k") {
                let sym = format!("{}@f", k.get("s").and_then(|x| x.as_str()).unwrap_or(""));
                hub.broadcast(json!({
                    "t": "k", "s": sym, "i": k.get("i"),
                    "d": [k.get("t"), num(k.get("o").unwrap_or(&null)), num(k.get("h").unwrap_or(&null)),
                          num(k.get("l").unwrap_or(&null)), num(k.get("c").unwrap_or(&null)),
                          num(k.get("v").unwrap_or(&null)), num(k.get("q").unwrap_or(&null)),
                          num(k.get("V").unwrap_or(&null)), if k.get("x").and_then(|x| x.as_bool()).unwrap_or(false) { 1 } else { 0 }]
                }));
            }
        }
        "aggTrade" => {
            let sym = format!("{}@f", data.get("s").and_then(|x| x.as_str()).unwrap_or(""));
            hub.broadcast(json!({
                "t": "r", "s": sym, "p": num(data.get("p").unwrap_or(&null)),
                "q": num(data.get("q").unwrap_or(&null)),
                "m": if data.get("m").and_then(|x| x.as_bool()).unwrap_or(false) { 1 } else { 0 },
                "T": data.get("T")
            }));
        }
        _ => {}
    }
}

/* ------------------------------------------------------------------ 合约盘口 */

pub async fn depth_worker() {
    let mut backoff = 5.0f64;
    loop {
        if let Err(e) = depth_session().await {
            *app().fut_depth_state.lock().await = "off".to_string();
            log(&format!("合约盘口流断开: {}", e));
        }
        tokio::time::sleep(Duration::from_secs_f64(backoff)).await;
        backoff = (backoff * 1.6).min(60.0);
    }
}

fn depth_wanted() -> HashSet<String> {
    let mut want = HashSet::new();
    if let Some(sym) = app().hub.depth_symbol.read().unwrap().as_ref() {
        if let Some(s) = sym.strip_suffix("@f") {
            want.insert(format!("{}@depth20@100ms", s.to_lowercase()));
        }
    }
    want
}

async fn depth_session() -> Result<(), String> {
    let px = match config::proxy() {
        Some(p) => p,
        None => {
            *app().fut_depth_state.lock().await = "off".to_string();
            return Err("未检测到代理".into());
        }
    };
    log("连接币安合约盘口流...");
    let mut ws = ws_connect(FWS_HOST, FWS_DEPTH_PATH, Some(px), 20).await?;
    *app().fut_depth_state.lock().await = "ok".to_string();
    log("合约盘口流已连接");
    let mut applied: HashSet<String> = HashSet::new();
    let mut last_sync = 0.0f64;
    let mut last_ping = 0.0f64;
    loop {
        let now = now_secs();
        if now - last_sync > 0.3 {
            sync_subs(&mut ws, &mut applied, depth_wanted(), 50).await?;
            last_sync = now;
        }
        if now - last_ping > 150.0 {
            let _ = ws.send(tokio_tungstenite::tungstenite::Message::Ping(Bytes::new())).await;
            last_ping = now;
        }
        match tokio::time::timeout(Duration::from_millis(500), ws.next()).await {
            Err(_) => continue,
            Ok(None) => return Err("server closed".into()),
            Ok(Some(Err(e))) => return Err(e.to_string()),
            Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Text(txt)))) => {
                if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                    let null = Value::Null;
                    let data = v.get("data").unwrap_or(&v);
                    let s = data.get("s").and_then(|x| x.as_str());
                    if let (Some(s), Some(_b), Some(_a)) = (s, data.get("b"), data.get("a")) {
                        app().hub.broadcast(json!({
                            "t": "d", "s": format!("{}@f", s),
                            "b": pairs(data.get("b").unwrap_or(&null)),
                            "a": pairs(data.get("a").unwrap_or(&null)),
                        }));
                    }
                }
            }
            Ok(Some(Ok(_))) => {}
        }
    }
}

/// 占位，避免 unused import 警告（AsyncMutex 在 app 中使用）
#[allow(dead_code)]
fn _keep(_: &AsyncMutex<()>) {}
