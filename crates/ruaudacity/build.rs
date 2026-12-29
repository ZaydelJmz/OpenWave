fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/icon.ico");
        res.set("ProductName", "OpenWave");
        res.set("FileDescription", "OpenWave Multitrack Audio Editor");
        res.set("OriginalFilename", "openwave.exe");
        if let Err(e) = res.compile() {
            println!("cargo:warning=failed to embed Windows icon: {e}");
        }
    }
    println!("cargo:rerun-if-changed=../../assets/icon.ico");
}
