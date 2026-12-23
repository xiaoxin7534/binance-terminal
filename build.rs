//! 把 app.ico 嵌进 Windows exe 资源（资源管理器 / 任务栏 / 快捷方式显示的图标）

fn main() {
    println!("cargo:rerun-if-changed=app.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("app.ico");
        if let Err(e) = res.compile() {
            panic!("嵌入图标失败（windres 是否在 PATH 里？）: {}", e);
        }
    }
}
