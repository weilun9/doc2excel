//! Doc2Excel, Rust build: the public edition, or "Doc2Excel Pro" with
//! `--features pro` (see edition.rs).
//!
//! GUI by default; `--process FILE... --out OUT.xlsx [--mode per_doc|combined|both]`
//! runs headless; `--server-only` serves the page without a window (development).
#![cfg_attr(not(test), windows_subsystem = "windows")]

#[cfg(feature = "pro")]
mod catalog;
mod cli;
mod config;
#[cfg(feature = "pro")]
mod dynamod;
mod edition;
mod enhance;
#[cfg(feature = "pro")]
mod erp;
mod exporter;
mod keystore;
mod layout;
mod llm;
mod ocr;
mod pages;
mod server;
mod sources;
mod store;
mod structure;
mod table;
mod updater;
mod web;
#[cfg(feature = "pro")]
mod xlsxedit;
#[cfg(windows)]
mod window;

use std::path::Path;

const USAGE: &str = "usage: Doc2Excel [--process FILE... [--out OUT.xlsx] [--mode per_doc|combined|both]] [--server-only]";

/// A windowed exe has no console: attach to the calling one (CLI mode), or
/// send output to a log file in the data folder.
fn setup_streams(cli: bool) {
    #[cfg(windows)]
    unsafe {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Console::{AttachConsole, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
        if cli && AttachConsole(ATTACH_PARENT_PROCESS).is_ok() {
            return;
        }
        if std::io::IsTerminal::is_terminal(&std::io::stdout()) {
            return; // started from a console that we already own (cargo run)
        }
        let dir = config::data_dir();
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("doc2excel.log")) {
            let h = HANDLE(f.as_raw_handle());
            let _ = SetStdHandle(STD_OUTPUT_HANDLE, h);
            let _ = SetStdHandle(STD_ERROR_HANDLE, h);
            std::mem::forget(f); // the handle stays open for the whole run
        }
    }
    #[cfg(not(windows))]
    let _ = cli;
}

/// Only one window may run per edition. A second launch focuses the first
/// window and exits, so there is only ever one server and one QR token.
#[cfg(windows)]
fn claim_single_instance() -> bool {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE};
    unsafe {
        let name = HSTRING::from(format!("Local\\{}.SingleInstance", edition::APP_ID));
        let m = CreateMutexW(None, false, &name);
        if GetLastError() != ERROR_ALREADY_EXISTS {
            std::mem::forget(m); // held until the process exits
            return true;
        }
        if let Ok(hwnd) = FindWindowW(None, &HSTRING::from(edition::title())) {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
    }
    false
}

fn start_services(rt: &tokio::runtime::Runtime) -> anyhow::Result<(std::sync::Arc<server::AppState>, sources::FolderWatcher)> {
    config::load();
    config::ensure_dirs();
    let store = store::Store::new();
    store.start_worker();
    let watcher = sources::FolderWatcher::start(store.clone());
    let port = config::get("SERVER_PORT").parse().unwrap_or(8765);
    let srv = server::start(store, port, rt)?;
    Ok((srv, watcher))
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().expect("tokio runtime")
}

fn dev_tools(args: &[String]) -> bool {
    match args.first().map(String::as_str) {
        // raw OCR boxes of one image as JSON lines (compare with RapidOCR)
        Some("--ocr-dump") => {
            let img = pages::load_pages(Path::new(&args[1]), false, 0, false).unwrap().remove(0);
            for (q, t, s) in ocr::rapid(&enhance::flatten_page(img)).unwrap() {
                println!("{}", serde_json::json!([q, t, (s * 1000.0).round() / 1000.0]));
            }
            true
        }
        // OCR rows of a file, one line each (tests/real_docs_eval.py --rust)
        Some("--ocr-lines") => {
            let enhance_on = args.iter().any(|a| a == "--enhance");
            for img in pages::load_pages(Path::new(&args[1]), false, 0, false).unwrap() {
                let img = if enhance_on { enhance::enhance(img, enhance::OCR_BLACK).0 } else { img };
                for r in ocr::rapid_page(&img).unwrap().0 {
                    println!("{}", r.join(" | "));
                }
            }
            true
        }
        _ => false,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    setup_streams(!args.is_empty());
    if dev_tools(&args) {
        return;
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{} {}\n{USAGE}", edition::NAME, edition::VERSION);
        return;
    }
    if args.iter().any(|a| a == "--version") {
        println!("{}", edition::VERSION);
        return;
    }
    if args.iter().any(|a| a == "--channel") {
        println!("{}", edition::channel()); // release | dev (build.ps1 checks it)
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--process") {
        let files: Vec<String> = args[i + 1..].iter().take_while(|a| !a.starts_with("--")).cloned().collect();
        let opt = |name: &str, default: &str| {
            args.iter().position(|a| a == name).and_then(|j| args.get(j + 1)).cloned().unwrap_or_else(|| default.into())
        };
        let mode = opt("--mode", "both");
        if !["per_doc", "combined", "both"].contains(&mode.as_str()) || files.is_empty() {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
        std::process::exit(cli::run(&files, &opt("--out", "Doc2Excel.xlsx"), &mode));
    }
    if args.iter().any(|a| a == "--server-only") {
        let rt = runtime();
        let (srv, _w) = start_services(&rt).expect("server");
        println!("serving on {} {:?}", srv.port, srv.phone_urls());
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }
    let selftest = args.first().map(String::as_str) == Some("--bridge-selftest");
    if let Some(bad) = args.first().filter(|_| !selftest) {
        eprintln!("unknown option {bad}\n{USAGE}");
        std::process::exit(2);
    }
    #[cfg(windows)]
    {
        if !claim_single_instance() {
            return;
        }
        let rt = runtime();
        let (srv, watcher) = match start_services(&rt) {
            Ok(x) => x,
            Err(e) => {
                eprintln!("cannot start: {e}");
                std::process::exit(1);
            }
        };
        if let Err(e) = window::run(srv.port, selftest) {
            eprintln!("window: {e}");
        }
        watcher.stop();
    }
}
