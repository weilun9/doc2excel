// Windows resources for the exe: icon, version info, and a manifest that
// turns on per-monitor DPI awareness and modern common controls.
fn main() {
    println!("cargo:rerun-if-env-changed=D2X_VERSION");
    println!("cargo:rerun-if-env-changed=D2X_CHANNEL");
    println!("cargo:rerun-if-changed=../assets/icon.ico");
    println!("cargo:rerun-if-changed=vendor/pdfium/bin/pdfium.dll");
    if !std::path::Path::new("vendor/pdfium/bin/pdfium.dll").exists() {
        panic!("vendor/pdfium/bin/pdfium.dll is missing: run rust/fetch-pdfium.ps1 first");
    }
    println!("cargo:rerun-if-changed=vendor/onnxruntime/onnxruntime.dll");
    if !std::path::Path::new("vendor/onnxruntime/onnxruntime.dll").exists() {
        panic!("vendor/onnxruntime/onnxruntime.dll is missing: run rust/fetch-onnxruntime.ps1 first");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let version = std::env::var("D2X_VERSION").unwrap_or_else(|_| "0.0.0".into());
    // the edition's name, as the user sees it (cargo sets CARGO_FEATURE_PRO for --features pro)
    let name = if std::env::var_os("CARGO_FEATURE_PRO").is_some() { "Doc2Excel Pro" } else { "Doc2Excel" };
    let mut parts: Vec<u64> = version.split('.').filter_map(|p| p.parse().ok()).collect();
    parts.resize(4, 0);
    let packed = (parts[0] << 48) | (parts[1] << 32) | (parts[2] << 16) | parts[3];
    let mut res = winresource::WindowsResource::new();
    res.set_icon("../assets/icon.ico")
        .set("ProductName", name)
        .set("FileDescription", name)
        .set("CompanyName", "Doc2Excel")
        .set("LegalCopyright", "MIT License")
        .set("OriginalFilename", "Doc2Excel.exe")
        .set("ProductVersion", &version)
        .set("FileVersion", &version)
        .set_version_info(winresource::VersionInfo::PRODUCTVERSION, packed)
        .set_version_info(winresource::VersionInfo::FILEVERSION, packed)
        .set_manifest(
            r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency><dependentAssembly>
    <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0"
      processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
  </dependentAssembly></dependency>
  <application xmlns="urn:schemas-microsoft-com:asm.v3"><windowsSettings>
    <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
    <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    <activeCodePage xmlns="http://schemas.microsoft.com/SMI/2019/WindowsSettings">UTF-8</activeCodePage>
  </windowsSettings></application>
</assembly>"#,
        );
    res.compile().expect("windows resources");
}
