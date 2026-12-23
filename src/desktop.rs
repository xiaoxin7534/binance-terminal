//! 桌面窗口：wry (WebView2) + tao
//! 替代原版 desktop.py 的「起本地服务 + Chrome --app 开窗」

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::window::WindowBuilder;
use wry::WebViewBuilder;

/// 从内嵌的 app.ico 里挑最大的那张，转成 tao 的窗口图标（标题栏 / 任务栏用）
fn load_icon() -> Option<tao::window::Icon> {
    let bytes = include_bytes!("../app.ico");
    let dir = ico::IconDir::read(std::io::Cursor::new(bytes.as_slice())).ok()?;
    let entry = dir.entries().iter().max_by_key(|e| e.width())?;
    let img = entry.decode().ok()?;
    tao::window::Icon::from_rgba(img.rgba_data().to_vec(), img.width(), img.height()).ok()
}

pub fn run_window(url: &str, data_dir: &std::path::Path) {
    let event_loop = EventLoop::new();
    let mut wb = WindowBuilder::new()
        .with_title("币安看盘终端 · Rust")
        .with_inner_size(LogicalSize::new(1600.0, 940.0))
        .with_min_inner_size(LogicalSize::new(960.0, 600.0));
    match load_icon() {
        Some(icon) => {
            wb = wb.with_window_icon(Some(icon));
            crate::config::log("窗口图标已设置");
        }
        None => crate::config::log("窗口图标加载失败（app.ico 解码失败）"),
    }
    let window = wb.build(&event_loop).expect("创建窗口失败");

    let profile_dir = data_dir.join("webview");
    let _ = std::fs::create_dir_all(&profile_dir);

    let mut ctx = wry::WebContext::new(Some(profile_dir.clone()));
    let builder = WebViewBuilder::new_with_web_context(&mut ctx)
        .with_url(url)
        .with_devtools(true);
    let webview = builder.build(&window);
    match &webview {
        Ok(_) => crate::config::log("WebView2 窗口已创建"),
        Err(e) => crate::config::log(&format!("WebView2 初始化失败: {}", e)),
    }

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            *control_flow = ControlFlow::Exit;
        }
    });
}
