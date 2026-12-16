fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("res/tray.ico");
        res.set_language(0x0419); // русский
        res.set("FileDescription", "Tray Battery Monitor");
        res.set("ProductName", "Tray Battery Monitor");
        res.compile().expect("не удалось скомпилировать ресурсы");
    }
}
