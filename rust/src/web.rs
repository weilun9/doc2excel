//! The page files (app/web), carried inside the exe. D2X_WEB_DIR serves them
//! from disk instead (development: edit and reload).

macro_rules! asset {
    ($name:literal) => {
        ($name, include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../app/web/", $name)) as &[u8])
    };
}

static FILES: &[(&str, &[u8])] = &[
    asset!("index.html"),
    asset!("mobile.html"),
    asset!("app.js"),
    asset!("i18n.js"),
    asset!("style.css"),
    asset!("fonts/atkinson-next-latin.woff2"),
    asset!("fonts/atkinson-next-latin-ext.woff2"),
    asset!("fonts/OFL.txt"),
    asset!("fonts/inter-latin.woff2"),
    asset!("fonts/Inter-OFL.txt"),
];

/// The file's bytes. Names are matched exactly; nothing outside the list
/// (and no "..") can be read.
pub fn get(name: &str) -> Option<Vec<u8>> {
    if let Some(dir) = std::env::var_os("D2X_WEB_DIR") {
        if FILES.iter().any(|(n, _)| *n == name) {
            return std::fs::read(std::path::Path::new(&dir).join(name)).ok();
        }
        return None;
    }
    FILES.iter().find(|(n, _)| *n == name).map(|(_, b)| b.to_vec())
}

pub fn mime(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}
