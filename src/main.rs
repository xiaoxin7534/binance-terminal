#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod app;
mod config;
mod desktop;
mod fvgscan;
mod http;
mod hub;
mod klines;
mod meta;
mod ws;

use config::log;
use std::net::TcpListener;

async fn run_server(listener: std::net::TcpListener, addr: String) {
    let a = app::init_app();
    app::spawn_all(&a);
    listener.set_nonblocking(true).ok();
    let l = match tokio::net::TcpListener::from_std(listener) {
        Ok(l) => l,
        Err(e) => {
            log(&format!("监听失败: {}", e));
            return;
        }
    };
    log(&format!("看盘终端已启动 -> http://{}", addr));
    if let Err(e) = axum::serve(l, api::router()).await {
        log(&format!("服务退出: {}", e));
    }
}

fn bind(host: &str, port: u16) -> (TcpListener, u16) {
    for p in port..port + 10 {
        let addr = format!("{}:{}", host, p);
        if let Ok(l) = TcpListener::bind(&addr) {
            return (l, p);
        }
    }
    panic!("没有可用端口（{} 起试了 10 个）", port);
}

fn main() {
    // rustls 0.23 要求显式指定加密提供者（reqwest 与 WS 两条 TLS 栈共用）
    let _ = rustls::crypto::ring::default_provider().install_default();
    let _ = config::LOG_FILE.set(config::paths().data_dir.join("app.log"));
    let args: Vec<String> = std::env::args().collect();
    let mut port: u16 = 8848;
    let mut host = "127.0.0.1".to_string();
    let mut server_only = false;
    let mut open = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--port" => {
                if i + 1 < args.len() {
                    port = args[i + 1].parse().unwrap_or(8848);
                    i += 1;
                }
            }
            "--host" => {
                if i + 1 < args.len() {
                    host = args[i + 1].clone();
                    i += 1;
                }
            }
            "--server" => server_only = true,
            "--open" => open = true,
            _ => {}
        }
        i += 1;
    }

    if server_only {
        let (listener, p) = bind(&host, port);
        let addr = format!("{}:{}", host, p);
        if open {
            let url = format!("http://{}/", addr);
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(1));
                let _ = std::process::Command::new("cmd").args(["/C", "start", "", &url]).spawn();
            });
        }
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("runtime");
        rt.block_on(async move { run_server(listener, addr).await });
        return;
    }

    // 桌面模式：后台线程跑服务，主线程开窗口（tao 要求事件循环在主线程）
    let (listener, p) = bind(&host, port);
    let addr = format!("{}:{}", host, p);
    let url = format!("http://{}/", addr);
    let addr2 = addr.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("runtime");
        rt.block_on(async move { run_server(listener, addr2).await });
    });
    // 等端口可连（服务初始化很快，给 3 秒）
    for _ in 0..60 {
        if std::net::TcpStream::connect(("127.0.0.1", p)).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    desktop::run_window(&url, &config::paths().data_dir);
}
