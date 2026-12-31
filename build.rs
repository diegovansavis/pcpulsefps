fn main() {
    if std::env::var("CARGO_CFG_WINDOWS").is_err() {
        return;
    }
    println!("cargo:rerun-if-changed=Assets/app.ico");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("Assets/app.ico")
        .set("ProductName", "PCPulse FPS")
        .set("FileDescription", "Monitor de CPU/GPU/temperatura/FPS com overlay")
        .set("CompanyName", "PCPulse")
        .set("LegalCopyright", "PCPulse");
    let v: u64 = {
        let p: Vec<u64> = env!("CARGO_PKG_VERSION").split('.').filter_map(|s| s.parse().ok()).collect();
        (p.first().copied().unwrap_or(0) << 48)
            | (p.get(1).copied().unwrap_or(0) << 32)
            | (p.get(2).copied().unwrap_or(0) << 16)
    };
    res.set_version_info(winresource::VersionInfo::PRODUCTVERSION, v)
        .set_version_info(winresource::VersionInfo::FILEVERSION, v);
    if let Err(e) = res.compile() {
        println!("cargo:warning=winresource: {e}");
    }
}
