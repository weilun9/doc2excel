//! The desktop window: Edge WebView2 (via wry) showing the local page, plus
//! the native helpers the page calls as `window.pywebview.api.*` (the same
//! names the Python build's pywebview bridge exposes, so app.js is shared).

use std::path::Path;

use serde_json::{json, Value};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use wry::{NewWindowResponse, WebContext, WebViewBuilder};

use crate::{config, edition};

/// Page side of the bridge: each call posts {id, fn, args} and waits for
/// window.__d2xDone(id, result).
const BRIDGE: &str = r#"
(() => {
  const waiting = new Map();
  let next = 1;
  const call = (fn, ...args) => new Promise((resolve) => {
    const id = next++;
    waiting.set(id, resolve);
    window.ipc.postMessage(JSON.stringify({ id, fn, args }));
  });
  window.__d2xDone = (id, result) => { const r = waiting.get(id); waiting.delete(id); if (r) r(result); };
  const api = {};
  for (const fn of ["save_dialog", "open_files", "open_xlsx", "open_stock", "pick_folder", "save_text", "copy_text", "open_path"]) {
    api[fn] = (...args) => call(fn, ...args);
  }
  window.pywebview = { api };
})();
"#;

enum UserEvent {
    Call { id: u64, func: String, args: Vec<Value> },
}

fn arg(args: &[Value], i: usize) -> String {
    args.get(i).and_then(Value::as_str).unwrap_or("").to_string()
}

fn dialog(parent: &tao::window::Window) -> rfd::FileDialog {
    rfd::FileDialog::new().set_parent(parent)
}

/// Run one native helper on the UI thread (dialogs are modal to the window).
fn handle(win: &tao::window::Window, func: &str, args: &[Value]) -> Value {
    let docs = config::docs_home();
    let _ = std::fs::create_dir_all(&docs);
    match func {
        "save_dialog" => {
            let name = if arg(args, 0).is_empty() { "Doc2Excel.xlsx".into() } else { arg(args, 0) };
            dialog(win)
                .set_directory(&docs)
                .set_file_name(name)
                .add_filter("Excel workbook", &["xlsx", "xls"])
                .save_file()
                .map_or(Value::Null, |p| json!(p.to_string_lossy()))
        }
        "open_files" => {
            let files = dialog(win)
                .add_filter("Documents", &["jpg", "jpeg", "png", "bmp", "tif", "tiff", "webp", "heic", "pdf"])
                .add_filter("All files", &["*"])
                .pick_files()
                .unwrap_or_default();
            json!(files.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>())
        }
        "open_xlsx" => dialog(win)
            .set_directory(&docs)
            .add_filter("Excel workbook", &["xlsx", "xls"])
            .pick_file()
            .map_or(Value::Null, |p| json!(p.to_string_lossy())),
        // the DynaMod barcode export: Excel, or CSV straight from DynaMod
        "open_stock" => dialog(win)
            .set_directory(&docs)
            .add_filter("Excel or CSV", &["xlsx", "xls", "csv"])
            .pick_file()
            .map_or(Value::Null, |p| json!(p.to_string_lossy())),
        "pick_folder" => dialog(win).pick_folder().map_or(Value::Null, |p| json!(p.to_string_lossy())),
        "save_text" => save_text(win, &arg(args, 0), &arg(args, 1)),
        "copy_text" => json!(arboard::Clipboard::new().and_then(|mut c| c.set_text(arg(args, 0))).is_ok()),
        "open_path" => {
            let p = arg(args, 0);
            if !p.is_empty() && Path::new(&p).exists() {
                open_path(&p); // the user's own exported file or folder
            }
            json!(true)
        }
        _ => Value::Null,
    }
}

/// Save OCR text (.txt) or a table (.csv) where the user chooses.
fn save_text(win: &tao::window::Window, content: &str, default_name: &str) -> Value {
    let name = if default_name.is_empty() { "document.txt" } else { default_name };
    let is_csv = name.to_lowercase().ends_with(".csv");
    let d = dialog(win).set_directory(config::docs_home()).set_file_name(name);
    let d = if is_csv { d.add_filter("CSV", &["csv"]) } else { d.add_filter("Text file", &["txt"]) };
    let Some(mut path) = d.save_file() else { return Value::Null };
    if path.extension().is_none() {
        path.set_extension(if is_csv { "csv" } else { "txt" });
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // BOM so Excel and older Notepad read Chinese correctly.
    let mut bytes = "\u{feff}".as_bytes().to_vec();
    bytes.extend_from_slice(content.as_bytes());
    match std::fs::write(&path, bytes) {
        Ok(()) => json!(path.to_string_lossy()),
        Err(_) => Value::Null,
    }
}

#[cfg(windows)]
fn open_path(p: &str) {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    unsafe {
        ShellExecuteW(None, &HSTRING::from("open"), &HSTRING::from(p), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

#[cfg(not(windows))]
fn open_path(_: &str) {}

/// Links that leave the app (e.g. a release page) open in the default browser.
fn open_external(url: &str) {
    if url.starts_with("https://") {
        open_path(url);
    }
}

/// `--bridge-selftest` (development): the page calls a harmless native helper
/// through the bridge and reports the answer in its title; the app prints it
/// and exits (0 = the round trip works).
const SELFTEST: &str = r#"
window.addEventListener("load", () => setTimeout(() =>
  window.pywebview.api.open_path("").then((r) => { document.title = "bridge:" + JSON.stringify(r); }), 500));
"#;

pub fn run(port: u16, selftest: bool) -> anyhow::Result<()> {
    let origin = format!("http://127.0.0.1:{port}");
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let window = WindowBuilder::new()
        .with_title(edition::title())
        .with_inner_size(LogicalSize::new(1440.0, 900.0))
        .with_min_inner_size(LogicalSize::new(1000.0, 640.0))
        .with_window_icon(icon())
        .build(&event_loop)?;
    let mut ctx = WebContext::new(Some(config::data_dir().join("WebView2")));
    let nav_origin = origin.clone();
    let ipc_origin = origin.clone();
    let webview = WebViewBuilder::new_with_web_context(&mut ctx)
        .with_url(format!("{origin}/"))
        .with_incognito(true)
        .with_initialization_script(BRIDGE)
        .with_initialization_script(if selftest { SELFTEST } else { "" })
        .with_document_title_changed_handler(move |title| {
            if selftest && title.starts_with("bridge:") {
                println!("{title}");
                std::process::exit(if title == "bridge:true" { 0 } else { 1 });
            }
        })
        .with_navigation_handler(move |url| {
            if url.starts_with(&format!("{nav_origin}/")) || url == nav_origin {
                return true;
            }
            open_external(&url);
            false
        })
        .with_new_window_req_handler(|url, _| {
            open_external(&url);
            NewWindowResponse::Deny
        })
        .with_ipc_handler(move |req| {
            // Only our own page may call the native helpers.
            if !req.uri().to_string().starts_with(&ipc_origin) {
                return;
            }
            let Ok(msg) = serde_json::from_str::<Value>(req.body()) else { return };
            let id = msg.get("id").and_then(Value::as_u64).unwrap_or(0);
            let func = msg.get("fn").and_then(Value::as_str).unwrap_or("").to_string();
            let args = msg.get("args").and_then(Value::as_array).cloned().unwrap_or_default();
            let _ = proxy.send_event(UserEvent::Call { id, func, args });
        })
        .build(&window)?;

    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(UserEvent::Call { id, func, args }) => {
                let result = handle(&window, &func, &args);
                let _ = webview.evaluate_script(&format!("window.__d2xDone({id}, {result})"));
            }
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                // Nothing keeps running after the window closes.
                std::process::exit(0);
            }
            _ => {}
        }
    });
}

fn icon() -> Option<tao::window::Icon> {
    let img = image::load_from_memory(include_bytes!("../../assets/icon.ico")).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    tao::window::Icon::from_rgba(img.into_raw(), w, h).ok()
}
