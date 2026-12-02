fn main() {
    slint_build::compile("ui/panel.slint").expect("ui/panel.slint");
    // The mouse icon on the .exe (Explorer, taskbar, Alt+Tab).
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../packaging/icon/winseat.ico");
        res.compile().expect("compiling the icon resource");
    }
}
