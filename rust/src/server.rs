//! Local HTTP server. Serves the desktop UI (this PC only) and the phone
//! upload page (LAN, guarded by a random token that changes every launch).
//!
//! Security, same as the Python build:
//!   * desktop page: request from 127.0.0.1/::1 AND Host 127.0.0.1:<port> or
//!     localhost:<port> (DNS rebinding defence)
//!   * desktop API: the same, plus the per-launch key in the X-D2X-Key header
//!     (cross-site pages cannot add it without a CORS preflight, which is never
//!     approved) or, for GETs only (<img> tags), ?k=
//!   * phone routes: /m/<token>/..., unknown token -> 404
//!   * strict CSP and no-referrer on every response

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Multipart, Path as UrlPath, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use image::RgbImage;
use rand::Rng;
use serde_json::{json, Value};

use crate::exporter::{self, ExportDoc};
use crate::store::Store;
use crate::updater::Updater;
use crate::{config, edition, llm, ocr, pages, sources, structure, web};

pub struct AppState {
    pub store: Store,
    pub port: u16,
    pub token: String,
    pub api_key: String,
    pub phone_uploads: AtomicUsize,
    pub updater: Updater,
}

type S = Arc<AppState>;

fn token(n_bytes: usize) -> String {
    use base64::Engine as _;
    let mut b = vec![0u8; n_bytes];
    rand::rng().fill(&mut b[..]);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

/// Constant-time string comparison.
fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut diff = (a.len() ^ b.len()) as u8;
    for i in 0..a.len().max(b.len()) {
        diff |= a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(1);
    }
    diff == 0
}

/// Something answering on the port, or an exclusive bind failing, means it is taken.
fn port_taken(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

impl AppState {
    pub fn phone_urls(&self) -> Vec<String> {
        sources::lan_ips().iter().map(|ip| format!("http://{ip}:{}/m/{}", self.port, self.token)).collect()
    }
}

/// Bind the first free port from `start` (up to 20 tries) and serve in the background.
pub fn start(store: Store, start_port: u16, rt: &tokio::runtime::Runtime) -> anyhow::Result<Arc<AppState>> {
    let mut listener = None;
    let mut last_err = String::new();
    for p in start_port..start_port.saturating_add(20) {
        if port_taken(p) {
            continue;
        }
        match TcpListener::bind(("0.0.0.0", p)) {
            Ok(l) => {
                listener = Some((l, p));
                break;
            }
            Err(e) => last_err = e.to_string(),
        }
    }
    let Some((l, port)) = listener else { anyhow::bail!("No free port: {last_err}") };
    l.set_nonblocking(true)?;
    let state = Arc::new(AppState {
        store,
        port,
        token: token(9),    // phone page token (shown in the QR code)
        api_key: token(24), // desktop UI token, never leaves this PC
        phone_uploads: AtomicUsize::new(0),
        updater: Updater::new(),
    });
    let app = router(state.clone());
    rt.spawn(async move {
        let l = tokio::net::TcpListener::from_std(l).expect("listener");
        let _ = axum::serve(l, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });
    Ok(state)
}

fn is_local(addr: &SocketAddr) -> bool {
    match addr.ip() {
        IpAddr::V4(v) => v.is_loopback() && v.octets() == [127, 0, 0, 1],
        IpAddr::V6(v) => v.is_loopback() || v.to_ipv4_mapped().is_some_and(|m| m.octets() == [127, 0, 0, 1]),
    }
}

fn host_ok(st: &AppState, headers: &HeaderMap) -> bool {
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("").to_lowercase();
    host == format!("127.0.0.1:{}", st.port) || host == format!("localhost:{}", st.port)
}

fn forbidden() -> Response {
    (StatusCode::FORBIDDEN, "Forbidden").into_response()
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "Not Found").into_response()
}

/// The desktop page itself: this PC only, correct Host.
async fn local_page(State(st): State<S>, ConnectInfo(addr): ConnectInfo<SocketAddr>, req: Request, next: Next) -> Response {
    if !is_local(&addr) || !host_ok(&st, req.headers()) {
        return forbidden();
    }
    next.run(req).await
}

/// Desktop API: this PC only, correct Host, and the per-launch key.
async fn local_only(State(st): State<S>, ConnectInfo(addr): ConnectInfo<SocketAddr>, req: Request, next: Next) -> Response {
    if !is_local(&addr) || !host_ok(&st, req.headers()) {
        return forbidden();
    }
    let mut given = req.headers().get("X-D2X-Key").and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
    if given.is_empty() && req.method() == Method::GET {
        given = req
            .uri()
            .query()
            .and_then(|q| url::form_urlencoded::parse(q.as_bytes()).find(|(k, _)| k == "k").map(|(_, v)| v.into_owned()))
            .unwrap_or_default();
    }
    if !same(&given, &st.api_key) {
        return forbidden();
    }
    next.run(req).await
}

async fn harden(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    let set = |h: &mut HeaderMap, k: &'static str, v: &'static str| {
        h.insert(k, HeaderValue::from_static(v));
    };
    set(h, "Cache-Control", "no-store");
    set(h, "X-Content-Type-Options", "nosniff");
    set(h, "Referrer-Policy", "no-referrer"); // phone token must not leak
    set(
        h,
        "Content-Security-Policy",
        "default-src 'self'; img-src 'self' blob: data:; style-src 'self' 'unsafe-inline'; \
         script-src 'self' 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; \
         form-action 'none'; base-uri 'none'",
    );
    set(h, "X-Frame-Options", "DENY");
    resp
}

fn router(st: S) -> Router {
    let api = Router::new()
        .route("/api/state", get(api_state))
        .route("/api/destinations", get(list_destinations))
        .route("/api/destinations/{dest}/send", post(destination_send))
        .route("/api/destinations/{dest}/test", post(destination_test))
        .route("/api/export", post(export_route))
        .route("/api/update/check", get(update_check))
        .route("/api/update/install", post(update_install))
        .route("/api/update/status", get(update_status))
        .route("/api/qr.png", get(qr))
        .route("/api/upload", post(upload_local))
        .route("/api/add-paths", post(add_paths))
        .route("/api/doc/{id}", get(get_doc).delete(delete_doc))
        .route("/api/docs/delete", post(delete_docs))
        .route("/api/doc/{id}/page/{file}", get(page_img))
        .route("/api/doc/{id}/table", put(put_table))
        .route("/api/doc/{id}/text", put(put_text))
        .route("/api/doc/{id}/redo", post(redo))
        .route("/api/doc/{id}/rotate", post(rotate_doc))
        .route("/api/settings", get(get_settings).post(post_settings))
        .route("/api/scan", post(scan));
    // Pro destinations add their own flows (Python: Destination.register_routes).
    #[cfg(feature = "pro")]
    let api = api
        .route("/api/dynamod/export", post(pro::dm_export))
        .route("/api/dynamod/from_workbook", post(pro::dm_from_workbook))
        .route("/api/dynamod/stock", get(pro::dm_stock))
        .route("/api/dynamod/learned/clear", post(pro::dm_learned_clear))
        .route("/api/erp/ping", post(pro::erp_ping))
        .route("/api/doc/{id}/erp", post(pro::erp_send));
    let api = api.route_layer(middleware::from_fn_with_state(st.clone(), local_only));
    let page = Router::new()
        .route("/", get(index))
        .route("/static/{*name}", get(static_file))
        .route_layer(middleware::from_fn_with_state(st.clone(), local_page));
    let phone = Router::new()
        .route("/m/{token}", get(mobile))
        .route("/m/{token}/font/{name}", get(mobile_font))
        .route("/m/{token}/upload", post(mobile_upload));
    Router::new()
        .merge(api)
        .merge(page)
        .merge(phone)
        .fallback(|| async { not_found() })
        .layer(DefaultBodyLimit::max(80 * 1024 * 1024))
        .layer(middleware::from_fn(harden))
        .with_state(st)
}

fn body_json(b: &Bytes) -> Value {
    serde_json::from_slice::<Value>(b).ok().filter(Value::is_object).unwrap_or(json!({}))
}

fn bad(status: StatusCode, v: Value) -> Response {
    (status, Json(v)).into_response()
}

// ---------------------------------------------------------------- desktop UI
async fn index(State(st): State<S>) -> Response {
    let html = String::from_utf8(web::get("index.html").unwrap_or_default()).unwrap_or_default();
    let html = html.replace("__D2X_KEY__", &st.api_key);
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], html).into_response()
}

async fn static_file(UrlPath(name): UrlPath<String>) -> Response {
    match web::get(&name) {
        Some(b) => ([(header::CONTENT_TYPE, web::mime(&name))], b).into_response(),
        None => not_found(),
    }
}

/// Whether a destination is set up (Excel always is).
fn dest_ready(dest: &str) -> bool {
    match dest {
        #[cfg(feature = "pro")]
        "dynamod" => crate::dynamod::ready(),
        #[cfg(feature = "pro")]
        "erp" => crate::erp::configured(),
        _ => true,
    }
}

/// For the page: which destinations this edition ships and whether each is ready.
fn destinations() -> Value {
    Value::Array(
        edition::DESTINATIONS
            .iter()
            .map(|d| json!({"id": d, "needs_path": *d != "erp", "ready": dest_ready(d), "detail": ""}))
            .collect(),
    )
}

async fn api_state(State(st): State<S>) -> Response {
    let st2 = st.clone();
    let v = tokio::task::spawn_blocking(move || {
        let s = config::public_settings();
        let g = |k: &str| s.get(k).cloned().unwrap_or(json!(""));
        json!({
            "docs": st2.store.summary(),
            "phone_urls": st2.phone_urls(),
            "phone_uploads": st2.phone_uploads.load(Ordering::Relaxed),
            "ui_lang": s.get("UI_LANG").cloned().unwrap_or(json!("zh")),
            "watch_dir": g("WATCH_DIR"),
            "ai_mode": structure::choose_mode(),
            "ocr_mode": s.get("OCR_MODE").cloned().unwrap_or(json!("auto")),
            "ai_mode_setting": s.get("AI_MODE").cloned().unwrap_or(json!("auto")),
            "ocr_engine": ocr::choose_engine(),
            "llm_ready": llm::text_llm_ready(),
            "llm_model": g("LLM_MODEL"),
            "vision_ready": llm::vision_ready(),
            "erp_ready": edition::has("erp") && dest_ready("erp"),
            "destinations": destinations(),
            "edition": edition::ID,
            "app_name": edition::NAME,
            "version": edition::VERSION,
            "channel": edition::channel(),
        })
    })
    .await
    .unwrap_or(json!({}));
    Json(v).into_response()
}

async fn list_destinations() -> Response {
    Json(destinations()).into_response()
}

/// Ready documents for these ids: (id, name, table).
fn ready_docs(store: &Store, ids: &Value) -> Vec<(String, String, crate::table::Table)> {
    ids.as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| i.as_str())
        .filter_map(|i| {
            let d = store.get(i)?;
            let t = store.table(i)?;
            Some((i.to_string(), d.get("name").and_then(Value::as_str).unwrap_or("").to_string(), t))
        })
        .collect()
}

fn export_docs(docs: &[(String, String, crate::table::Table)], path: &Path, mode: &str) -> Result<PathBuf, String> {
    let ed: Vec<ExportDoc> = docs.iter().map(|(_, n, t)| ExportDoc { name: n, table: t }).collect();
    exporter::export(&ed, path, mode).map_err(|e| e.to_string())
}

async fn destination_send(State(st): State<S>, UrlPath(dest): UrlPath<String>, b: Bytes) -> Response {
    if !edition::has(&dest) {
        return not_found();
    }
    let body = body_json(&b);
    let docs = ready_docs(&st.store, body.get("ids").unwrap_or(&Value::Null));
    if docs.is_empty() {
        return bad(StatusCode::BAD_REQUEST, json!({"ok": false, "error": "no_ready_docs"}));
    }
    let options = body.get("options").cloned().unwrap_or(json!({}));
    let options = if options.is_null() { json!({}) } else { options };
    if !options.is_object() {
        return bad(StatusCode::BAD_REQUEST, json!({"ok": false, "error": "bad_options"}));
    }
    #[cfg(feature = "pro")]
    if dest != "excel" {
        return pro::send(st, &dest, docs, options).await;
    }
    let Some(path) = options.get("path").and_then(Value::as_str).filter(|p| !p.is_empty()).map(PathBuf::from) else {
        return bad(StatusCode::BAD_REQUEST, json!({"ok": false, "error": "path_required"}));
    };
    let mode = options.get("mode").and_then(Value::as_str).unwrap_or("per_doc").to_string();
    if !["per_doc", "combined", "both"].contains(&mode.as_str()) {
        return bad(StatusCode::BAD_REQUEST, json!({"ok": false, "error": "bad_mode"}));
    }
    let out = match tokio::task::spawn_blocking(move || export_docs(&docs, &path, &mode).map(|p| (p, docs))).await.unwrap() {
        Ok(x) => x,
        Err(e) => return bad(StatusCode::INTERNAL_SERVER_ERROR, json!({"ok": false, "error": e})),
    };
    let (path, docs) = out;
    let results: Vec<Value> = docs
        .iter()
        .map(|(id, _, _)| {
            st.store.record_delivery(id, "excel", "exported", "");
            json!({"doc_id": id, "ok": true, "state": "exported", "message": ""})
        })
        .collect();
    Json(json!({"ok": true, "results": results, "path": path.to_string_lossy()})).into_response()
}

async fn destination_test(UrlPath(dest): UrlPath<String>) -> Response {
    if !edition::has(&dest) {
        return not_found();
    }
    #[cfg(feature = "pro")]
    if dest == "erp" {
        return Json(tokio::task::spawn_blocking(crate::erp::test).await.unwrap()).into_response();
    }
    Json(json!({"ok": dest_ready(&dest)})).into_response()
}

/// Routes and sends of the Pro destinations (SmartAcc DynaMod, AI ERP).
#[cfg(feature = "pro")]
mod pro {
    use super::*;
    use crate::{dynamod, erp};

    fn owned_docs(store: &Store, docs: Vec<(String, String, crate::table::Table)>) -> Vec<dynamod::OwnedDoc> {
        docs.into_iter()
            .map(|(id, name, table)| {
                let text = store.get(&id).and_then(|d| d.get("text").and_then(Value::as_str).map(str::to_string)).unwrap_or_default();
                dynamod::OwnedDoc { id, name, text, table }
            })
            .collect()
    }

    /// One ERP send, as a destination result.
    fn erp_result(id: &str, r: &erp::SendResult) -> Value {
        let mut v = json!({"doc_id": id, "ok": r.ok, "state": r.state, "message": r.message});
        for (k, x) in &r.extra {
            v[k] = x.clone();
        }
        v
    }

    pub async fn send(st: S, dest: &str, docs: Vec<(String, String, crate::table::Table)>, options: Value) -> Response {
        match dest {
            "dynamod" => {
                if !dynamod::ready() {
                    return bad(StatusCode::BAD_REQUEST, json!({"ok": false, "error": "dm_workbook_missing"}));
                }
                let Some(path) = options.get("path").and_then(Value::as_str).filter(|p| !p.is_empty()).map(PathBuf::from) else {
                    return bad(StatusCode::BAD_REQUEST, json!({"ok": false, "error": "path_required"}));
                };
                let docs = owned_docs(&st.store, docs);
                match tokio::task::spawn_blocking(move || dynamod::export(&docs, &path)).await.unwrap() {
                    Ok((results, info)) => {
                        for r in &results {
                            st.store.record_delivery(r["doc_id"].as_str().unwrap_or(""), "dynamod", r["state"].as_str().unwrap_or(""), r["message"].as_str().unwrap_or(""));
                        }
                        let mut out = json!({"ok": true, "results": results});
                        for (k, v) in info.as_object().into_iter().flatten() {
                            out[k] = v.clone();
                        }
                        Json(out).into_response()
                    }
                    Err(e) => dm_error(e),
                }
            }
            "erp" => {
                let store = st.store.clone();
                let results = tokio::task::spawn_blocking(move || {
                    let mut out = vec![];
                    for (id, _, _) in docs {
                        let Some(d) = store.get(&id) else { continue };
                        let r = erp::send_one(&d);
                        store.record_delivery(&id, "erp", &r.state, &r.message);
                        let stop = r.extra.get("code").and_then(Value::as_str).is_some_and(|c| ["unauthorized", "unreachable", "not_configured"].contains(&c));
                        out.push(erp_result(&id, &r));
                        if stop {
                            break; // the same error for every remaining file
                        }
                    }
                    out
                })
                .await
                .unwrap();
                Json(json!({"ok": true, "results": results})).into_response()
            }
            _ => not_found(),
        }
    }

    fn dm_error(e: String) -> Response {
        let code = if ["dm_workbook_missing", "dm_not_workbook", "path_required"].contains(&e.as_str()) { e } else { format!("dm_failed: {e}") };
        let status = if code.starts_with("dm_failed") { StatusCode::INTERNAL_SERVER_ERROR } else { StatusCode::BAD_REQUEST };
        bad(status, json!({"ok": false, "error": code}))
    }

    /// Selected docs -> 进单整理表 (copy of the user's template) + one import
    /// file per bill that passes every check.
    pub async fn dm_export(State(st): State<S>, b: Bytes) -> Response {
        let body = body_json(&b);
        let docs = ready_docs(&st.store, body.get("ids").unwrap_or(&Value::Null));
        if !dynamod::ready() {
            return bad(StatusCode::BAD_REQUEST, json!({"ok": false, "error": "dm_workbook_missing"}));
        }
        if docs.is_empty() {
            return bad(StatusCode::BAD_REQUEST, json!({"ok": false, "error": "no_ready_docs"}));
        }
        let Some(path) = body.get("path").and_then(Value::as_str).filter(|p| !p.is_empty()).map(PathBuf::from) else {
            return bad(StatusCode::BAD_REQUEST, json!({"ok": false, "error": "path_required"}));
        };
        let docs = owned_docs(&st.store, docs);
        match tokio::task::spawn_blocking(move || dynamod::export(&docs, &path)).await.unwrap() {
            Ok((results, info)) => {
                for r in &results {
                    st.store.record_delivery(r["doc_id"].as_str().unwrap_or(""), "dynamod", r["state"].as_str().unwrap_or(""), r["message"].as_str().unwrap_or(""));
                }
                let mut out = json!({"ok": true});
                for (k, v) in info.as_object().into_iter().flatten() {
                    out[k] = v.clone();
                }
                Json(out).into_response()
            }
            Err(e) => dm_error(e),
        }
    }

    /// Edited 整理表 (saved by Excel) -> import files from 明细 A:E.
    pub async fn dm_from_workbook(b: Bytes) -> Response {
        let body = body_json(&b);
        let path = body.get("path").and_then(Value::as_str).unwrap_or("").to_string();
        let p = PathBuf::from(&path);
        if path.is_empty() || !p.is_file() || pages::ext_of(&p) != ".xlsx" {
            return bad(StatusCode::BAD_REQUEST, json!({"ok": false, "error": "bad_path"}));
        }
        match tokio::task::spawn_blocking(move || dynamod::from_workbook(&p)).await.unwrap() {
            Ok(v) => Json(v).into_response(),
            Err(e) => dm_error(e),
        }
    }

    /// What was read from the DynaMod stock export (Settings).
    pub async fn dm_stock() -> Response {
        Json(tokio::task::spawn_blocking(crate::catalog::stock_status).await.unwrap()).into_response()
    }

    /// Settings: forget every confirmed barcode.
    pub async fn dm_learned_clear() -> Response {
        let n = tokio::task::spawn_blocking(crate::catalog::clear_learned).await.unwrap();
        Json(json!({"ok": true, "cleared": n})).into_response()
    }

    pub async fn erp_ping() -> Response {
        Json(tokio::task::spawn_blocking(erp::test).await.unwrap()).into_response()
    }

    pub async fn erp_send(State(st): State<S>, UrlPath(id): UrlPath<String>) -> Response {
        let Some(d) = st.store.get(&id) else { return not_found() };
        let store = st.store.clone();
        let r = tokio::task::spawn_blocking(move || {
            let r = erp::send_one(&d);
            store.set_erp(&id, &r.state, &r.message, r.extra.get("erp_id").cloned());
            store.record_delivery(&id, "erp", &r.state, &r.message);
            r
        })
        .await
        .unwrap();
        if !r.ok {
            let mut v = json!({"ok": false, "state": "failed", "error": r.message});
            if let Some(c) = r.extra.get("code") {
                v["code"] = c.clone();
            }
            return Json(v).into_response();
        }
        let mut v = json!({"ok": true, "state": r.state});
        for (k, x) in &r.extra {
            v[k] = x.clone();
        }
        Json(v).into_response()
    }
}

async fn export_route(State(st): State<S>, b: Bytes) -> Response {
    let body = body_json(&b);
    let docs = ready_docs(&st.store, body.get("ids").unwrap_or(&Value::Null));
    if docs.is_empty() {
        return bad(StatusCode::BAD_REQUEST, json!({"ok": false, "error": "no_ready_docs"}));
    }
    let mode = body.get("mode").and_then(Value::as_str).unwrap_or("per_doc").to_string();
    let path = body.get("path").and_then(Value::as_str).filter(|p| !p.is_empty()).map(PathBuf::from);
    let streamed = path.is_none();
    let target = path.unwrap_or_else(|| std::env::temp_dir().join(format!("doc2excel_{}.xlsx", crate::store::now() as u64)));
    let ids: Vec<String> = docs.iter().map(|d| d.0.clone()).collect();
    let out = match tokio::task::spawn_blocking(move || export_docs(&docs, &target, &mode)).await.unwrap() {
        Ok(p) => p,
        Err(e) => return bad(StatusCode::INTERNAL_SERVER_ERROR, json!({"ok": false, "error": e})),
    };
    for id in &ids {
        st.store.record_delivery(id, "excel", "exported", "");
    }
    if !streamed {
        return Json(json!({"ok": true, "path": out.to_string_lossy()})).into_response();
    }
    // Browser fallback (dev mode): stream the file.
    let bytes = std::fs::read(&out).unwrap_or_default();
    let _ = std::fs::remove_file(&out);
    (
        [
            (header::CONTENT_TYPE, "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
            (header::CONTENT_DISPOSITION, "attachment; filename=Doc2Excel.xlsx"),
        ],
        bytes,
    )
        .into_response()
}

// ---------------------------------------------------------------- self-update
async fn update_check(State(st): State<S>) -> Response {
    let up = st.updater.clone();
    let res = tokio::task::spawn_blocking(move || up.check()).await.unwrap();
    match res {
        Ok(info) => {
            let mut out = json!({"ok": true});
            for k in ["current", "latest", "update", "dev", "page"] {
                if let Some(v) = info.get(k) {
                    out[k] = v.clone();
                }
            }
            Json(out).into_response()
        }
        Err(e) => Json(json!({"ok": false, "current": st.updater.current, "error": e})).into_response(),
    }
}

async fn update_install(State(st): State<S>) -> Response {
    if !st.updater.install() {
        return bad(StatusCode::BAD_REQUEST, json!({"ok": false, "error": "no_update"}));
    }
    Json(json!({"ok": true})).into_response()
}

async fn update_status(State(st): State<S>) -> Response {
    Json(st.updater.status()).into_response()
}

// ---------------------------------------------------------------- QR code
pub fn qr_png(text: &str) -> Option<Vec<u8>> {
    let code = qrcode::QrCode::new(text.as_bytes()).ok()?;
    let n = code.width();
    let (box_size, border) = (8u32, 2u32);
    let side = (n as u32 + 2 * border) * box_size;
    let colors = code.to_colors();
    let img = image::GrayImage::from_fn(side, side, |x, y| {
        let (mx, my) = ((x / box_size) as i64 - border as i64, (y / box_size) as i64 - border as i64);
        let dark = mx >= 0 && my >= 0 && (mx as usize) < n && (my as usize) < n && colors[my as usize * n + mx as usize] == qrcode::Color::Dark;
        image::Luma([if dark { 0 } else { 255 }])
    });
    let mut out = std::io::Cursor::new(vec![]);
    img.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

async fn qr(State(st): State<S>, Query(q): Query<BTreeMap<String, String>>) -> Response {
    let url = match q.get("u").filter(|u| !u.is_empty()) {
        Some(u) => u.clone(),
        None => st.phone_urls().first().cloned().unwrap_or_default(),
    };
    if !url.contains(&st.token) {
        return (StatusCode::BAD_REQUEST, "Bad Request").into_response();
    }
    match qr_png(&url) {
        Some(png) => ([(header::CONTENT_TYPE, "image/png")], png).into_response(),
        None => (StatusCode::BAD_REQUEST, "Bad Request").into_response(),
    }
}

// ---------------------------------------------------------------- documents
async fn add_paths(State(st): State<S>, b: Bytes) -> Response {
    let body = body_json(&b);
    let paths: Vec<String> =
        body.get("paths").and_then(Value::as_array).into_iter().flatten().filter_map(|p| p.as_str().map(str::to_string)).collect();
    let store = st.store.clone();
    let added = tokio::task::spawn_blocking(move || {
        paths
            .iter()
            .map(PathBuf::from)
            .filter(|p| p.is_file())
            .filter_map(|p| store.add_file(&p, None, "local", false))
            .filter_map(|d| d.get("id").cloned())
            .collect::<Vec<_>>()
    })
    .await
    .unwrap();
    Json(json!({"added": added})).into_response()
}

async fn get_doc(State(st): State<S>, UrlPath(id): UrlPath<String>) -> Response {
    match st.store.get(&id) {
        Some(mut d) => {
            d.remove("ocr_pages");
            Json(Value::Object(d)).into_response()
        }
        None => not_found(),
    }
}

async fn page_img(State(st): State<S>, UrlPath((id, file)): UrlPath<(String, String)>) -> Response {
    let Some(n) = file.strip_suffix(".jpg").and_then(|n| n.parse::<usize>().ok()) else { return not_found() };
    let Some(d) = st.store.get(&id) else { return not_found() };
    let cache = Store::preview_dir().join(format!("{id}_{n}.jpg"));
    let res = tokio::task::spawn_blocking(move || -> Option<Vec<u8>> {
        if !cache.exists() {
            let file = PathBuf::from(d.get("file").and_then(Value::as_str).unwrap_or(""));
            let enhanced = d.get("enhanced").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
            let rotate = d.get("rotate").and_then(Value::as_i64).unwrap_or(0);
            let mut imgs = pages::load_pages(&file, enhanced, rotate, true).ok()?;
            if n >= imgs.len() {
                return None;
            }
            let img = thumbnail(imgs.swap_remove(n), 1800);
            std::fs::create_dir_all(cache.parent()?).ok()?;
            let mut buf = std::io::Cursor::new(vec![]);
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 85).encode_image(&img).ok()?;
            std::fs::write(&cache, buf.get_ref()).ok()?;
        }
        std::fs::read(&cache).ok()
    })
    .await
    .unwrap();
    match res {
        Some(b) => ([(header::CONTENT_TYPE, "image/jpeg")], b).into_response(),
        None => not_found(),
    }
}

fn thumbnail(img: RgbImage, side: u32) -> RgbImage {
    let (w, h) = img.dimensions();
    if w <= side && h <= side {
        return img;
    }
    let r = side as f64 / w.max(h) as f64;
    image::imageops::resize(&img, ((w as f64 * r).round() as u32).max(1), ((h as f64 * r).round() as u32).max(1), image::imageops::FilterType::Lanczos3)
}

async fn put_table(State(st): State<S>, UrlPath(id): UrlPath<String>, b: Bytes) -> Response {
    let body = body_json(&b);
    let table = body.get("table").cloned().filter(|t| !t.is_null()).unwrap_or(json!({}));
    let confirmed = body.get("confirmed").is_some_and(|c| c.as_bool().unwrap_or(false) || c.as_i64().is_some_and(|i| i != 0));
    let store = st.store.clone();
    match tokio::task::spawn_blocking(move || store.update_table(&id, &table, confirmed)).await.unwrap() {
        Some(t) => Json(json!({"ok": true, "table": t})).into_response(),
        None => not_found(),
    }
}

/// Save the user's corrected OCR text.
async fn put_text(State(st): State<S>, UrlPath(id): UrlPath<String>, b: Bytes) -> Response {
    let body = body_json(&b);
    let Some(text) = body.get("text").and_then(Value::as_str).map(str::to_string) else {
        return bad(StatusCode::BAD_REQUEST, json!({"ok": false, "error": "bad_text"}));
    };
    let store = st.store.clone();
    match tokio::task::spawn_blocking(move || store.update_text(&id, &text)).await.unwrap() {
        Some(t) => Json(json!({"ok": true, "text": t})).into_response(),
        None => not_found(),
    }
}

async fn redo(State(st): State<S>, UrlPath(id): UrlPath<String>, b: Bytes) -> Response {
    let body = body_json(&b);
    let kind = if body.get("kind").and_then(Value::as_str) == Some("full") { "full" } else { "ai" };
    if !st.store.requeue(&id, kind) {
        return not_found();
    }
    Json(json!({"ok": true})).into_response()
}

async fn rotate_doc(State(st): State<S>, UrlPath(id): UrlPath<String>, b: Bytes) -> Response {
    let body = body_json(&b);
    let deg = body.get("deg").and_then(Value::as_i64).filter(|_| body.get("deg").is_some_and(Value::is_i64));
    let Some(deg) = deg.filter(|d| [90, -90, 180].contains(d)) else {
        return bad(StatusCode::BAD_REQUEST, json!({"ok": false, "error": "bad_angle"}));
    };
    match st.store.rotate(&id, deg) {
        Some(r) => Json(json!({"ok": true, "rotate": r})).into_response(),
        None => not_found(),
    }
}

async fn delete_doc(State(st): State<S>, UrlPath(id): UrlPath<String>) -> Response {
    Json(json!({"ok": st.store.delete(&id)})).into_response()
}

/// Bulk delete: {"ids": [...]} -> {"deleted": [...], "failed": [{"id", "error"}]}.
async fn delete_docs(State(st): State<S>, b: Bytes) -> Response {
    let body = body_json(&b);
    let Some(list) = body.get("ids").and_then(Value::as_array) else {
        return bad(StatusCode::BAD_REQUEST, json!({"ok": false, "error": "bad_ids"}));
    };
    let mut ids = vec![];
    let mut failed = vec![];
    for v in list {
        match v.as_str() {
            Some(id) => ids.push(id.to_string()),
            None => failed.push(json!({"id": v, "error": "bad_id"})),
        }
    }
    let store = st.store.clone();
    let (deleted, missing) = tokio::task::spawn_blocking(move || store.delete_many(&ids)).await.unwrap();
    failed.extend(missing.into_iter().map(|(id, e)| json!({"id": id, "error": e})));
    Json(json!({"ok": true, "deleted": deleted, "failed": failed})).into_response()
}

// ---------------------------------------------------------------- settings
async fn get_settings() -> Response {
    Json(tokio::task::spawn_blocking(config::public_settings).await.unwrap()).into_response()
}

fn host_of(u: &str) -> Option<String> {
    url::Url::parse(u).ok().and_then(|u| u.host_str().map(|h| h.to_lowercase()))
}

fn model_ok(m: &str) -> bool {
    let mut chars = m.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || "._:/@+-".contains(c))
}

async fn post_settings(b: Bytes) -> Response {
    let body = body_json(&b);
    let res = tokio::task::spawn_blocking(move || -> Result<Value, Value> {
        let s = |k: &str| body.get(k).filter(|v| !v.is_null()).map(crate::table::pystr).unwrap_or_default();
        // A saved key is only ever sent to the host it was entered for: moving
        // an endpoint to another host requires typing the key again.
        for (url_k, key_k) in [("LLM_BASE_URL", "LLM_API_KEY"), ("VISION_BASE_URL", "VISION_API_KEY"), ("ERP_URL", "ERP_TOKEN")] {
            if !config::is_key(url_k) {
                continue; // a destination this edition does not ship
            }
            let new_url = s(url_k).trim().to_string();
            let old_host = host_of(&config::get(url_k));
            if !new_url.is_empty()
                && !config::get(key_k).is_empty()
                && s(key_k).is_empty()
                && old_host.is_some()
                && host_of(&new_url) != old_host
            {
                return Err(json!({"error": "key_required", "field": key_k}));
            }
        }
        // Model IDs: no spaces or display names ("Gemini 2.5 Flash"); Gemini
        // also rejects upper case ("unexpected model name format").
        for (model_k, url_k) in [("LLM_MODEL", "LLM_BASE_URL"), ("VISION_MODEL", "VISION_BASE_URL")] {
            let m = s(model_k).trim().to_string();
            let u = if s(url_k).is_empty() { config::get(url_k) } else { s(url_k) };
            let host = host_of(&u).unwrap_or_default();
            if !m.is_empty() && (!model_ok(&m) || (host.ends_with("googleapis.com") && m != m.to_lowercase())) {
                return Err(json!({"error": "bad_model", "field": model_k}));
            }
        }
        let mut updates = BTreeMap::new();
        for (k, v) in body.as_object().into_iter().flatten() {
            if !config::is_key(k) {
                continue;
            }
            let falsy = v.is_null() || v.as_str() == Some("") || v == &json!(false) || v == &json!(0);
            if config::is_secret(k) && falsy {
                continue; // blank secret field = keep the current key
            }
            updates.insert(k.clone(), crate::table::pystr(v).trim().to_string());
        }
        config::save(&updates);
        config::ensure_dirs();
        Ok(config::public_settings())
    })
    .await
    .unwrap();
    match res {
        Ok(v) => Json(v).into_response(),
        Err(e) => bad(StatusCode::BAD_REQUEST, e),
    }
}

async fn scan(State(st): State<S>) -> Response {
    let store = st.store.clone();
    let res = tokio::task::spawn_blocking(move || match sources::scan_with_wia() {
        Err(e) => Err(e),
        Ok(None) => Ok(None),
        Ok(Some(p)) => {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
            Ok(Some(store.add_file(&p, name.as_deref(), "scanner", true).and_then(|d| d.get("id").cloned())))
        }
    })
    .await
    .unwrap();
    match res {
        Err(e) => bad(StatusCode::BAD_REQUEST, json!({"ok": false, "error": e})),
        Ok(None) => Json(json!({"ok": false, "error": "cancelled"})).into_response(),
        Ok(Some(id)) => Json(json!({"ok": true, "id": id})).into_response(),
    }
}

// ---------------------------------------------------------------- uploads
/// Like werkzeug's secure_filename: ASCII letters, digits, "_", "-", "." only.
fn secure_filename(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c == '/' || c == '\\' || c.is_whitespace() { '_' } else { c })
        .filter(|c| c.is_ascii_alphanumeric() || "_.-".contains(*c))
        .collect();
    s.trim_matches(['.', '_']).to_string()
}

async fn save_uploads(st: &AppState, mut mp: Multipart, source: &str) -> Result<Value, Response> {
    let (mut added, mut rejected) = (vec![], vec![]);
    while let Some(field) = mp.next_field().await.map_err(|_| (StatusCode::BAD_REQUEST, "Bad Request").into_response())? {
        if field.name() != Some("files") {
            continue;
        }
        let mut name = field.file_name().filter(|n| !n.is_empty()).unwrap_or("upload").to_string();
        let mime = field.content_type().unwrap_or("").to_string();
        let mut ext = pages::ext_of(Path::new(&name));
        if ext.is_empty() {
            ext = match mime.as_str() {
                "image/jpeg" => ".jpg",
                "image/png" => ".png",
                "application/pdf" => ".pdf",
                "image/webp" => ".webp",
                "image/heic" => ".heic",
                _ => "",
            }
            .into();
        }
        if !pages::is_supported_ext(&ext) {
            rejected.push(name);
            continue;
        }
        let data = field.bytes().await.map_err(|_| (StatusCode::PAYLOAD_TOO_LARGE, "Payload Too Large").into_response())?;
        let dir = std::env::temp_dir().join(format!("d2x_{}", uuid::Uuid::new_v4().simple()));
        let stem = Path::new(&name).file_stem().map(|s| secure_filename(&s.to_string_lossy())).unwrap_or_default();
        let tmp = dir.join(format!("{}{ext}", if stem.is_empty() { "file".into() } else { stem }));
        if source == "phone" && name.to_lowercase().starts_with("image") {
            name = format!("{}{ext}", chrono::Local::now().format("phone_%H%M%S"));
        }
        let store = st.store.clone();
        let src = source.to_string();
        let id = tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&dir).ok()?;
            std::fs::write(&tmp, &data).ok()?;
            let d = store.add_file(&tmp, Some(&name), &src, true);
            let _ = std::fs::remove_dir_all(&dir);
            d.and_then(|d| d.get("id").cloned())
        })
        .await
        .unwrap();
        if let Some(id) = id {
            added.push(id);
        }
    }
    Ok(json!({"added": added, "rejected": rejected}))
}

async fn upload_local(State(st): State<S>, mp: Multipart) -> Response {
    match save_uploads(&st, mp, "local").await {
        Ok(v) => Json(v).into_response(),
        Err(r) => r,
    }
}

// ---------------------------------------------------------------- phone
async fn mobile(State(st): State<S>, UrlPath(t): UrlPath<String>) -> Response {
    if !same(&t, &st.token) {
        return not_found();
    }
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], web::get("mobile.html").unwrap_or_default()).into_response()
}

/// The phone cannot reach /static (this PC only); give it just the UI font.
async fn mobile_font(State(st): State<S>, UrlPath((t, name)): UrlPath<(String, String)>) -> Response {
    if !same(&t, &st.token) || !name.ends_with(".woff2") {
        return not_found();
    }
    match web::get(&format!("fonts/{name}")) {
        Some(b) => ([(header::CONTENT_TYPE, "font/woff2")], b).into_response(),
        None => not_found(),
    }
}

async fn mobile_upload(State(st): State<S>, UrlPath(t): UrlPath<String>, req: Request) -> Response {
    if !same(&t, &st.token) {
        // Read (and drop) the upload before answering, so the phone gets a
        // clean 404 instead of a reset connection.
        let _ = axum::body::to_bytes(req.into_body(), 80 * 1024 * 1024).await;
        return not_found();
    }
    let Ok(mp) = <Multipart as axum::extract::FromRequest<()>>::from_request(req, &()).await else {
        return (StatusCode::BAD_REQUEST, "Bad Request").into_response();
    };
    match save_uploads(&st, mp, "phone").await {
        Ok(v) => {
            let n = v["added"].as_array().map_or(0, Vec::len);
            st.phone_uploads.fetch_add(n, Ordering::Relaxed);
            Json(v).into_response()
        }
        Err(r) => r,
    }
}
