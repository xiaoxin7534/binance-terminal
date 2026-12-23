//! HTTP 客户端（直连 + SOCKS5 代理）+ 缓存 + 同 key 去重
//!
//! 对应原版 server.py 的 https_via_socks / fapi_get / http_get / cached_fapi / cached_get。
//! reqwest 自带 gzip/chunked 解码，不会再出现手写 socket 读一半卡住的问题。

use crate::config::{self, log, now_secs, Proxy, FAPI_HOST, REST_HOST_ALT, REST_HOST_DEFAULT, UA};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;

pub struct Http {
    direct: reqwest::Client,
    socks: Option<reqwest::Client>,
    rest_host: String,
    fapi_direct: RwLock<Option<String>>,
    cache: Mutex<HashMap<String, (f64, String)>>,
    locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
}

fn build_direct(timeout_secs: u64) -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(timeout_secs))
        .user_agent(UA)
        .build()
        .expect("build direct client")
}

fn build_socks(proxy: &Proxy) -> reqwest::Client {
    let url = format!("socks5h://{}:{}", proxy.0, proxy.1);
    reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(&url).expect("proxy url"))
        .timeout(Duration::from_secs(40))
        .user_agent(UA)
        .build()
        .expect("build socks client")
}

impl Http {
    pub fn new(proxy: Option<Proxy>) -> Self {
        let rest_host = std::env::var("BINANCE_REST_HOST")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| REST_HOST_DEFAULT.to_string());
        Http {
            direct: build_direct(40),
            socks: proxy.as_ref().map(build_socks),
            rest_host,
            fapi_direct: RwLock::new(None),
            cache: Mutex::new(HashMap::new()),
            locks: Mutex::new(HashMap::new()),
        }
    }

    pub fn has_proxy(&self) -> bool {
        self.socks.is_some()
    }

    pub fn fapi_direct_host(&self) -> Option<String> {
        self.fapi_direct.read().unwrap().clone()
    }

    async fn key_lock(&self, key: &str) -> Arc<AsyncMutex<()>> {
        let mut m = self.locks.lock().unwrap();
        if m.len() > 2000 {
            m.retain(|_, v| Arc::strong_count(v) > 1);
        }
        m.entry(key.to_string())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    /// 走 SOCKS5 发一个 HTTPS GET（任意 host），返回 (status, body_text)
    pub async fn via_socks(&self, host: &str, path: &str, timeout: u64) -> Result<(u16, String), String> {
        let client = self.socks.as_ref().ok_or_else(|| "未检测到可用代理".to_string())?;
        let url = format!("https://{}{}", host, path);
        let mut last = String::new();
        for attempt in 0..3 {
            match client.get(&url).timeout(Duration::from_secs(timeout)).send().await {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    match resp.text().await {
                        Ok(body) => return Ok((status, body)),
                        Err(e) => last = format!("读取响应失败: {}", e),
                    }
                }
                Err(e) => last = format!("{}", e),
            }
            tokio::time::sleep(Duration::from_millis(150 + attempt * 250)).await;
        }
        Err(last)
    }

    async fn get_direct(&self, host: &str, path: &str, timeout: u64) -> Result<(u16, String), String> {
        let url = format!("https://{}{}", host, path);
        let resp = self
            .direct
            .get(&url)
            .timeout(Duration::from_secs(timeout))
            .send()
            .await
            .map_err(|e| format!("{}", e))?;
        let status = resp.status().as_u16();
        let body = resp.text().await.map_err(|e| format!("{}", e))?;
        Ok((status, body))
    }

    /// 合约 REST：能直连就直连，否则走代理
    pub async fn fapi_get(&self, path: &str, timeout: u64) -> Result<String, String> {
        if let Some(host) = self.fapi_direct_host() {
            match self.get_direct(&host, path, timeout).await {
                Ok((200, body)) => return Ok(body),
                Ok((st, _)) => {
                    let _ = st;
                }
                Err(e) => log(&format!("合约直连失败，回退代理: {}", e)),
            }
        }
        if self.socks.is_some() {
            let (status, body) = self.via_socks(FAPI_HOST, path, timeout).await?;
            if status == 451 {
                return Err("451 受限地区（代理节点被币安限制）".to_string());
            }
            if status != 200 {
                return Err(format!("HTTP {}", status));
            }
            return Ok(body);
        }
        Err("未检测到可用代理，无法访问币安合约接口".to_string())
    }

    /// 现货 REST（data-api.binance.vision 直连优先）
    pub async fn http_get(&self, path: &str, timeout: u64) -> Result<String, String> {
        let mut last = String::new();
        for host in [self.rest_host.as_str(), REST_HOST_ALT] {
            match self.get_direct(host, path, timeout).await {
                Ok((200, body)) => return Ok(body),
                Ok((st, _)) => last = format!("HTTP {}", st),
                Err(e) => last = e,
            }
        }
        // 直连都不通时再试代理
        if self.socks.is_some() {
            for host in [self.rest_host.as_str(), REST_HOST_ALT] {
                if let Ok((200, body)) = self.via_socks(host, path, timeout).await {
                    return Ok(body);
                }
            }
        }
        Err(last)
    }

    /// 合约 REST 缓存 + 同 key 去重
    pub async fn cached_fapi(&self, path: &str, ttl: f64, timeout: u64) -> Result<String, String> {
        let key = format!("f:{}", path);
        {
            let c = self.cache.lock().unwrap();
            if let Some((exp, body)) = c.get(&key) {
                if *exp > now_secs() {
                    return Ok(body.clone());
                }
            }
        }
        let lk = self.key_lock(&key).await;
        let _g = lk.lock().await;
        // 等锁期间别人可能已经拉好了
        {
            let c = self.cache.lock().unwrap();
            if let Some((exp, body)) = c.get(&key) {
                if *exp > now_secs() {
                    return Ok(body.clone());
                }
            }
        }
        let body = self.fapi_get(path, timeout).await?;
        let mut c = self.cache.lock().unwrap();
        c.insert(key, (now_secs() + ttl, body.clone()));
        Ok(body)
    }

    pub async fn cached_get(&self, path: &str, ttl: f64, timeout: u64) -> Result<String, String> {
        let key = path.to_string();
        {
            let c = self.cache.lock().unwrap();
            if let Some((exp, body)) = c.get(&key) {
                if *exp > now_secs() {
                    return Ok(body.clone());
                }
            }
        }
        let lk = self.key_lock(&key).await;
        let _g = lk.lock().await;
        {
            let c = self.cache.lock().unwrap();
            if let Some((exp, body)) = c.get(&key) {
                if *exp > now_secs() {
                    return Ok(body.clone());
                }
            }
        }
        let body = self.http_get(path, timeout).await?;
        let mut c = self.cache.lock().unwrap();
        if c.len() > 400 {
            let keys: Vec<String> = c.keys().take(100).cloned().collect();
            for k in keys {
                c.remove(&k);
            }
        }
        c.insert(key, (now_secs() + ttl, body.clone()));
        Ok(body)
    }

    /// 试一下合约接口能不能直连（成功则之后 fapi 请求不走代理）
    pub async fn probe_fapi_direct(self: &Arc<Self>) {
        for host in ["fapi.binance.com", "fapi1.binance.com", "fapi2.binance.com"] {
            let url = format!("https://{}/fapi/v1/ping", host);
            if let Ok(r) = self.direct.get(&url).timeout(Duration::from_secs(4)).send().await {
                if r.status().as_u16() == 200 {
                    *self.fapi_direct.write().unwrap() = Some(host.to_string());
                    log(&format!("合约接口可直连（{}），不走代理", host));
                    return;
                }
            }
        }
        log("合约接口无法直连，继续走代理");
    }
}
