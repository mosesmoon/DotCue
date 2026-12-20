fn main() {
    println!("cargo::rerun-if-changed=assets/icon.ico");
    // Give dotcue.exe its icon (File Explorer, the taskbar).
    // Only when building on Windows for Windows: cross builds have no resource compiler.
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        if let Err(e) = res.compile() {
            println!("cargo::warning=could not embed the icon: {e}");
        }
    }
}
