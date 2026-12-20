fn main() {
    println!("cargo::rerun-if-changed=assets/icon.ico");
    println!("cargo::rerun-if-changed=assets/dotcue.exe.manifest");
    // Give dotcue.exe its icon (File Explorer, the taskbar), its manifest (DPI, UTF-8, common controls)
    // and its version info (Properties > Details).
    // Only when building on Windows for Windows: cross builds have no resource compiler.
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set_manifest_file("assets/dotcue.exe.manifest");
        res.set("ProductName", "DotCue");
        res.set("FileDescription", "DotCue");
        res.set("LegalCopyright", "Copyright (c) 2026 mosesmoon");
        res.set("OriginalFilename", "dotcue.exe");
        if let Err(e) = res.compile() {
            println!("cargo::warning=could not embed the icon: {e}");
        }
    }
}
