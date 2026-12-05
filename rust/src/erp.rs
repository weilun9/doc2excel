//! Client for the AI ERP scan inbox ("发送到 ERP"), Pro edition only.
//! Python counterpart: app/erp.py + app/destinations/erp.py.
//!
//! Contract (ERP side):
//!   GET  {ERP_URL}/api/v1/inbox/remote/ping   Authorization: Bearer <token>
//!        200 {"ok": true, "user", "company_id", "queue"}; 401 = token missing/revoked.
//!   POST {ERP_URL}/api/v1/inbox/remote        multipart: file (+ optional hint)
//!        201 queued inbox file; 200 {"already_uploaded": true, ...} = sent before.
//!        Errors: {"error": {"code", "message", "details"}}. Max 20 MB.
//!        Allowed: JPEG / PNG / WebP / PDF (magic-byte checked).
//! Only the original file is sent; the ERP runs its own OCR + AI on it. The
//! token never leaves this process.

use std::path::Path;
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::{config, llm, pages};

pub const MAX_BYTES: usize = 20 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ErpError {
    pub message: String,
    pub code: String,
}

impl ErpError {
    fn new(message: impl Into<String>, code: &str) -> ErpError {
        ErpError { message: message.into(), code: code.into() }
    }
}

impl std::fmt::Display for ErpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

pub fn configured() -> bool {
    !config::get("ERP_URL").is_empty() && !config::get("ERP_TOKEN").is_empty()
}

fn base() -> Result<String, ErpError> {
    let url = config::get("ERP_URL").trim().trim_end_matches('/').to_string();
    let low = url.to_lowercase();
    if !low.starts_with("http://") && !low.starts_with("https://") {
        return Err(ErpError::new("ERP address must start with http:// or https://", "bad_url"));
    }
    Ok(url)
}

fn as_object(raw: &[u8]) -> Map<String, Value> {
    match serde_json::from_slice::<Value>(raw) {
        Ok(Value::Object(o)) => o,
        Ok(v) => {
            let mut m = Map::new();
            m.insert("data".into(), v);
            m
        }
        Err(_) => Map::new(),
    }
}

/// One request to the ERP. Errors carry a code the page understands:
/// not_configured | bad_url | unauthorized | unreachable | <ERP's code> | http_<status>.
fn request(method: &str, path: &str, body: Option<(Vec<u8>, String)>, timeout: u64) -> Result<(u16, Map<String, Value>), ErpError> {
    if !configured() {
        return Err(ErpError::new("ERP address or token not set", "not_configured"));
    }
    let url = base()? + path;
    let client = llm::http_client(Duration::from_secs(timeout));
    let mut req = if method == "POST" { client.post(&url) } else { client.get(&url) }
        .header("Authorization", format!("Bearer {}", config::get("ERP_TOKEN")))
        .header("Accept", "application/json");
    if let Some((data, ctype)) = body {
        req = req.header("Content-Type", ctype).body(data);
    }
    let resp = req.send().map_err(|e| {
        ErpError::new(format!("Cannot reach the ERP at {}: {}", config::get("ERP_URL"), root_cause(&e)), "unreachable")
    })?;
    let status = resp.status().as_u16();
    let raw = resp.bytes().map(|b| b.to_vec()).unwrap_or_default();
    let data = as_object(&raw);
    if status == 401 {
        return Err(ErpError::new(
            "Token missing, revoked or not allowed. Make a new token in the ERP (Scan documents > Connect Doc2Excel).",
            "unauthorized",
        ));
    }
    if status >= 400 {
        let err = data.get("error").and_then(Value::as_object);
        let msg = err
            .and_then(|e| e.get("message"))
            .or_else(|| data.get("detail"))
            .filter(|v| !v.is_null() && v.as_str() != Some(""))
            .map(crate::table::pystr)
            .unwrap_or_else(|| format!("HTTP {status}"));
        let code = err
            .and_then(|e| e.get("code"))
            .filter(|v| !v.is_null() && v.as_str() != Some(""))
            .map(crate::table::pystr)
            .unwrap_or_else(|| format!("http_{status}"));
        return Err(ErpError::new(msg, &code));
    }
    Ok((status, data))
}

fn root_cause(e: &(dyn std::error::Error + 'static)) -> String {
    let mut cur: &dyn std::error::Error = e;
    while let Some(next) = cur.source() {
        cur = next;
    }
    cur.to_string()
}

pub fn ping() -> Result<Map<String, Value>, ErpError> {
    request("GET", "/api/v1/inbox/remote/ping", None, 10).map(|(_, d)| d)
}

fn direct_type(ext: &str) -> Option<&'static str> {
    Some(match ext {
        ".jpg" | ".jpeg" => "image/jpeg",
        ".png" => "image/png",
        ".webp" => "image/webp",
        ".pdf" => "application/pdf",
        _ => return None,
    })
}

/// File bytes ready for the ERP: allowed types as-is; anything else (HEIC,
/// TIFF, BMP, GIF) or an over-size image is re-encoded as JPEG.
fn payload(path: &Path, name: &str) -> Result<(Vec<u8>, String, String), ErpError> {
    let ext = pages::ext_of(path);
    let raw = std::fs::read(path).map_err(|e| ErpError::new(format!("File error: {e}"), "file_error"))?;
    if let Some(t) = direct_type(&ext) {
        if raw.len() <= MAX_BYTES {
            return Ok((raw, name.to_string(), t.to_string()));
        }
    }
    if ext == ".pdf" {
        return Err(ErpError::new("PDF is larger than the ERP's 20 MB limit", "too_large"));
    }
    let img = pages::load_pages(path, false, 0, false)
        .ok()
        .and_then(|mut p| if p.is_empty() { None } else { Some(p.swap_remove(0)) })
        .ok_or_else(|| ErpError::new("File error: the image could not be read", "file_error"))?;
    let stem = Path::new(name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "document".into());
    for (side, quality) in [(0u32, 90u8), (4000, 85), (3000, 82), (2200, 80)] {
        let (w, h) = img.dimensions();
        let im = if side > 0 && w.max(h) > side {
            let r = side as f64 / w.max(h) as f64;
            image::imageops::resize(&img, ((w as f64 * r).round() as u32).max(1), ((h as f64 * r).round() as u32).max(1), image::imageops::FilterType::Lanczos3)
        } else {
            img.clone()
        };
        let mut buf = std::io::Cursor::new(vec![]);
        if image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality).encode_image(&im).is_ok() && buf.get_ref().len() <= MAX_BYTES {
            return Ok((buf.into_inner(), format!("{stem}.jpg"), "image/jpeg".into()));
        }
    }
    Err(ErpError::new("Image is too large to send even after compression", "too_large"))
}

/// Only send a hint when Doc2Excel's type maps cleanly; otherwise let the ERP decide.
fn hint(doc_type: &str) -> Option<&'static str> {
    Some(match doc_type.to_lowercase().as_str() {
        "invoice" => "INVOICE",
        "statement" => "BANK",
        "credit_note" => "CN",
        "return_note" => "RETURN_NOTE",
        _ => return None,
    })
}

/// Send one document's original file. Returns {"state": "sent"|"already", "erp_id", "hint", ...}.
pub fn send(doc: &Map<String, Value>) -> Result<Map<String, Value>, ErpError> {
    let file = doc.get("file").and_then(Value::as_str).ok_or_else(|| ErpError::new("File error: no file recorded", "file_error"))?;
    let path = Path::new(file);
    let name = doc
        .get("name")
        .and_then(Value::as_str)
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    let (data, filename, ctype) = payload(path, &name)?;
    let doc_type = doc.get("table").and_then(|t| t.get("doc_type")).and_then(Value::as_str).unwrap_or("");
    let hint = hint(doc_type);
    let boundary = format!("----d2x{}", uuid::Uuid::new_v4().simple());
    let safe_name = filename.replace('"', "_").replace(['\r', '\n'], "");
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{safe_name}\"\r\nContent-Type: {ctype}\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(&data);
    body.extend_from_slice(b"\r\n");
    if let Some(h) = hint {
        body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"hint\"\r\n\r\n{h}\r\n").as_bytes());
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    let (status, res) = match request("POST", "/api/v1/inbox/remote", Some((body, format!("multipart/form-data; boundary={boundary}"))), 120) {
        Ok(x) => x,
        Err(e) if e.code == "unreachable" => {
            // A server may refuse a bad token with 401 before it has read the
            // upload and close the socket; we then see "connection aborted"
            // instead of the 401. Ask the cheap ping (no body) what is wrong.
            if let Err(why) = ping() {
                if why.code == "unauthorized" {
                    return Err(why);
                }
            }
            return Err(e);
        }
        Err(e) => return Err(e),
    };
    let erp_id = res.get("id").cloned().unwrap_or(Value::Null);
    let mut out = Map::new();
    if res.get("already_uploaded").is_some_and(|v| v.as_bool().unwrap_or(false)) {
        out.insert("state".into(), json!("already"));
        out.insert("erp_id".into(), erp_id);
        out.insert("hint".into(), json!(hint));
    } else {
        out.insert("state".into(), json!("sent"));
        out.insert("erp_id".into(), erp_id);
        out.insert("hint".into(), json!(hint));
        out.insert("status".into(), json!(status));
    }
    Ok(out)
}

/// Result for one document, in the destination contract's shape.
pub struct SendResult {
    pub ok: bool,
    pub state: String,
    pub message: String,
    pub extra: Map<String, Value>,
}

pub fn send_one(doc: &Map<String, Value>) -> SendResult {
    match send(doc) {
        Ok(mut res) => {
            let state = res.remove("state").and_then(|s| s.as_str().map(str::to_string)).unwrap_or_else(|| "sent".into());
            SendResult { ok: true, state, message: String::new(), extra: res }
        }
        Err(e) => {
            let mut extra = Map::new();
            // a file error has no code, like the Python build
            if e.code != "file_error" {
                extra.insert("code".into(), json!(e.code));
            }
            SendResult { ok: false, state: "failed".into(), message: e.message, extra }
        }
    }
}

/// Connection test for the settings screen.
pub fn test() -> Value {
    match ping() {
        Ok(info) => json!({
            "ok": true,
            "user": info.get("user").cloned().unwrap_or(Value::Null),
            "queue": info.get("queue").cloned().unwrap_or(Value::Null),
            "company_id": info.get("company_id").cloned().unwrap_or(Value::Null),
        }),
        Err(e) => json!({"ok": false, "code": e.code, "error": e.message}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_map_cleanly_or_not_at_all() {
        assert_eq!(hint("Invoice"), Some("INVOICE"));
        assert_eq!(hint("credit_note"), Some("CN"));
        assert_eq!(hint("receipt"), None);
    }

    #[test]
    fn direct_types() {
        assert_eq!(direct_type(".jpeg"), Some("image/jpeg"));
        assert_eq!(direct_type(".heic"), None);
    }
}
