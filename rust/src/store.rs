//! Document store and the background worker that runs OCR + table building.
//! The worker only exists while the app runs. Documents are JSON objects with
//! the same keys as the Python build, so state.json carries over both ways.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{json, Map, Value};

use crate::table::{normalize, Table};
use crate::{config, ocr, pages, structure};

pub type Doc = Map<String, Value>;

static REF_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(invoice|bill|receipt|doc(ument)?|inv|ref)\b.*\b(no|number|#)|^no\.?$|单号|发票号|编号|no\.?\s*invois").unwrap()
});
static TOTAL_KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)total|amount\s*due|jumlah|合计|总计|总额|金额").unwrap());
/// "--- page 2 ---", the line ocr::rows_to_text puts between pages.
static PAGE_MARK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^\s*-{2,}\s*page\s+\d+\s*-{2,}\s*$").unwrap());
static SUBTOTAL_KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)sub\s*-?\s*total|小计|tax|gst|sst|discount").unwrap());

pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Header fields the inbox shows next to each document (display only).
pub fn ref_and_total(fields: &Value) -> (String, String) {
    let (mut r, mut total) = (String::new(), String::new());
    for f in fields.as_array().into_iter().flatten() {
        let Some(o) = f.as_object() else { continue };
        // str(f.get(k) or ""): a missing, null or empty value is ""
        let s = |k: &str| if is_truthy(o.get(k)) { crate::table::pystr(&o[k]) } else { String::new() };
        let (key, val) = (s("key"), s("value").trim().to_string());
        if val.is_empty() {
            continue;
        }
        if r.is_empty() && REF_KEY.is_match(&key) {
            r = val.clone();
        }
        if TOTAL_KEY.is_match(&key) && !SUBTOTAL_KEY.is_match(&key) {
            total = val; // the last total-like field is usually the grand total
        }
    }
    (r.chars().take(40).collect(), total.chars().take(24).collect())
}

struct Inner {
    docs: HashMap<String, Doc>,
    order: Vec<String>,
}

#[derive(Clone)]
pub struct Store {
    inner: Arc<Mutex<Inner>>,
    tx: Sender<(String, String)>,
    rx: Arc<Mutex<Option<Receiver<(String, String)>>>>,
}

fn is_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        _ => true,
    }
}

fn int(v: Option<&Value>) -> i64 {
    v.and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))).unwrap_or(0)
}

impl Store {
    pub fn new() -> Store {
        let (tx, rx) = channel();
        let s = Store {
            inner: Arc::new(Mutex::new(Inner { docs: HashMap::new(), order: vec![] })),
            tx,
            rx: Arc::new(Mutex::new(Some(rx))),
        };
        s.load();
        s
    }

    // ---------- persistence ----------
    fn load(&self) {
        let Ok(text) = std::fs::read_to_string(config::state_path()) else { return };
        let Ok(data) = serde_json::from_str::<Value>(&text) else { return };
        let mut inner = self.inner.lock().unwrap();
        for d in data.get("docs").and_then(Value::as_array).into_iter().flatten() {
            let Some(mut d) = d.as_object().cloned() else { continue };
            let file = d.get("file").and_then(Value::as_str).unwrap_or("");
            if file.is_empty() || !Path::new(file).exists() {
                continue;
            }
            let Some(id) = d.get("id").and_then(Value::as_str).map(str::to_string) else { continue };
            let st = d.get("status").and_then(Value::as_str).unwrap_or("");
            if st != "ready" && st != "error" {
                d.insert("status".into(), json!("queued"));
                let _ = self.tx.send((id.clone(), "full".into()));
            }
            inner.docs.insert(id.clone(), d);
            inner.order.push(id);
        }
    }

    pub fn save(&self) {
        let text = {
            let inner = self.inner.lock().unwrap();
            let docs: Vec<&Doc> = inner.order.iter().filter_map(|i| inner.docs.get(i)).collect();
            serde_json::to_string(&json!({ "docs": docs })).unwrap()
        };
        let path = config::state_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }

    // ---------- documents ----------
    pub fn add_file(&self, src: &Path, name: Option<&str>, source: &str, move_file: bool) -> Option<Doc> {
        let ext = pages::ext_of(src);
        if !pages::is_supported_ext(&ext) {
            return None;
        }
        let id: String = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
        let inbox = config::inbox_dir();
        let _ = std::fs::create_dir_all(&inbox);
        let dest = inbox.join(format!("{id}{ext}"));
        let ok = if move_file {
            std::fs::rename(src, &dest).is_ok() || (std::fs::copy(src, &dest).is_ok() && std::fs::remove_file(src).map(|_| true).unwrap_or(true))
        } else {
            std::fs::copy(src, &dest).is_ok()
        };
        if !ok {
            return None;
        }
        let name = name.map(str::to_string).unwrap_or_else(|| src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        let doc: Doc = json!({
            "id": id, "name": name, "file": dest.to_string_lossy(), "source": source,
            "added": now(), "status": "queued", "progress": "", "pages": 0,
            "engine": "", "mode": "", "warning": null, "error": null,
            "text": "", "table": null, "ai_table": null, "confirmed": false,
        })
        .as_object()
        .unwrap()
        .clone();
        {
            let mut inner = self.inner.lock().unwrap();
            inner.docs.insert(id.clone(), doc.clone());
            inner.order.insert(0, id.clone());
        }
        self.save();
        let _ = self.tx.send((id, "full".into()));
        Some(doc)
    }

    pub fn get(&self, id: &str) -> Option<Doc> {
        self.inner.lock().unwrap().docs.get(id).cloned()
    }

    /// Documents in inbox order, newest first.
    pub fn ids(&self) -> Vec<String> {
        self.inner.lock().unwrap().order.clone()
    }

    pub fn table(&self, id: &str) -> Option<Table> {
        self.get(id).and_then(|d| d.get("table").filter(|t| t.is_object()).map(normalize))
    }

    pub fn summary(&self) -> Vec<Value> {
        const KEEP: &[&str] = &[
            "id", "name", "source", "added", "status", "progress", "pages", "engine", "mode", "warning", "error",
            "confirmed", "erp_state", "erp_message", "enhanced", "rotate", "img_ver", "exported_at", "deliveries",
        ];
        let inner = self.inner.lock().unwrap();
        inner
            .order
            .iter()
            .filter_map(|i| inner.docs.get(i))
            .map(|d| {
                let mut s = Map::new();
                for k in KEEP {
                    s.insert(k.to_string(), d.get(*k).cloned().unwrap_or(Value::Null));
                }
                let t = d.get("table").filter(|t| t.is_object()).cloned().unwrap_or(json!({}));
                s.insert("title".into(), t.get("title").cloned().unwrap_or(json!("")));
                s.insert("doc_type".into(), t.get("doc_type").cloned().unwrap_or(json!("")));
                s.insert("n_rows".into(), json!(t.get("rows").and_then(Value::as_array).map_or(0, Vec::len)));
                let (r, total) = ref_and_total(t.get("fields").unwrap_or(&Value::Null));
                s.insert("ref".into(), json!(r));
                s.insert("total".into(), json!(total));
                Value::Object(s)
            })
            .collect()
    }

    pub fn update_table(&self, id: &str, table: &Value, confirmed: bool) -> Option<Table> {
        let t = normalize(table);
        #[allow(unused_variables)]
        let text = {
            let mut inner = self.inner.lock().unwrap();
            let d = inner.docs.get_mut(id)?;
            d.insert("table".into(), t.to_value());
            d.insert("confirmed".into(), json!(confirmed));
            d.get("text").and_then(Value::as_str).unwrap_or("").to_string()
        };
        self.save();
        // the barcodes the user just confirmed are used first next time
        #[cfg(feature = "pro")]
        if confirmed {
            crate::catalog::learn(&t, &text);
        }
        Some(t)
    }

    /// Keep the user's corrected OCR text. The rows the offline rules read are
    /// rebuilt from it, and the read positions / vision tables are dropped (they
    /// describe the old text), so a re-run of the table step uses this text.
    /// Returns the stored text.
    pub fn update_text(&self, id: &str, text: &str) -> Option<String> {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let (mut pages, mut rows): (Vec<Vec<Vec<String>>>, Vec<Vec<String>>) = (vec![], vec![]);
        for line in text.split('\n') {
            if PAGE_MARK.is_match(line) {
                if !rows.is_empty() {
                    pages.push(std::mem::take(&mut rows));
                }
                continue;
            }
            let cells: Vec<String> = line.split('|').map(|c| c.trim().to_string()).filter(|c| !c.is_empty()).collect();
            if !cells.is_empty() {
                rows.push(cells);
            }
        }
        if !rows.is_empty() || pages.is_empty() {
            pages.push(rows);
        }
        let text = text.trim_matches('\n').to_string();
        {
            let mut inner = self.inner.lock().unwrap();
            let d = inner.docs.get_mut(id)?;
            d.insert("text".into(), json!(text));
            d.insert("ocr_pages".into(), json!(pages));
            d.insert("ocr_boxes".into(), Value::Null);
            d.insert("vision_tables".into(), Value::Null);
            d.insert("text_edited".into(), json!(true));
        }
        self.save();
        Some(text)
    }

    /// Remember the last "send to ERP" result: sent | already | failed.
    #[cfg(feature = "pro")]
    pub fn set_erp(&self, id: &str, state: &str, message: &str, erp_id: Option<Value>) {
        {
            let mut inner = self.inner.lock().unwrap();
            let Some(d) = inner.docs.get_mut(id) else { return };
            d.insert("erp_state".into(), json!(state));
            d.insert("erp_message".into(), json!(message));
            d.insert("erp_id".into(), erp_id.unwrap_or(Value::Null));
        }
        self.save();
    }

    /// Last result per destination: {"excel": {"state", "at", "message"}, ...}.
    pub fn record_delivery(&self, id: &str, dest: &str, state: &str, message: &str) {
        {
            let mut inner = self.inner.lock().unwrap();
            let Some(d) = inner.docs.get_mut(id) else { return };
            let at = now();
            let msg: String = message.chars().take(300).collect();
            let del = d.entry("deliveries").or_insert_with(|| json!({}));
            if !del.is_object() {
                *del = json!({});
            }
            del[dest] = json!({"state": state, "at": at, "message": msg});
            if dest == "excel" && state == "exported" {
                d.insert("exported_at".into(), json!(at));
            }
        }
        self.save();
    }

    pub fn delete(&self, id: &str) -> bool {
        let ok = self.remove_doc(id);
        if ok {
            self.save();
        }
        ok
    }

    /// Delete several documents, saving the inbox once. A document still
    /// waiting or being read is cancelled: once it is out of the inbox the
    /// worker skips it, or drops what it was reading.
    /// Returns (deleted ids, [(id, reason)]).
    pub fn delete_many(&self, ids: &[String]) -> (Vec<String>, Vec<(String, String)>) {
        let (mut deleted, mut failed) = (vec![], vec![]);
        for id in ids {
            if deleted.contains(id) || failed.iter().any(|(f, _)| f == id) {
                continue;
            }
            if self.remove_doc(id) {
                deleted.push(id.clone());
            } else {
                failed.push((id.clone(), "not_found".to_string()));
            }
        }
        if !deleted.is_empty() {
            self.save();
        }
        (deleted, failed)
    }

    /// Take a document out of the inbox and remove its file and page images.
    fn remove_doc(&self, id: &str) -> bool {
        let d = {
            let mut inner = self.inner.lock().unwrap();
            let Some(d) = inner.docs.remove(id) else { return false };
            inner.order.retain(|i| i != id);
            d
        };
        if let Some(f) = d.get("file").and_then(Value::as_str) {
            let f = PathBuf::from(f);
            if std::fs::remove_file(&f).is_err() && f.exists() {
                // the worker may still have it open (Windows refuses then): try again shortly
                std::thread::spawn(move || {
                    for _ in 0..20 {
                        std::thread::sleep(std::time::Duration::from_millis(500));
                        if std::fs::remove_file(&f).is_ok() || !f.exists() {
                            break;
                        }
                    }
                });
            }
        }
        self.clear_previews(id);
        true
    }

    /// Turn the document's pages by `deg` (+ = clockwise) and read it again:
    /// a sideways photo gives no usable OCR.
    pub fn rotate(&self, id: &str, deg: i64) -> Option<i64> {
        let r = {
            let mut inner = self.inner.lock().unwrap();
            let d = inner.docs.get_mut(id)?;
            let r = (int(d.get("rotate")) + deg).rem_euclid(360);
            d.insert("rotate".into(), json!(r));
            d.insert("img_ver".into(), json!(int(d.get("img_ver")) + 1));
            r
        };
        self.clear_previews(id);
        self.requeue(id, "full");
        self.save();
        Some(r)
    }

    pub fn preview_dir() -> PathBuf {
        config::inbox_dir().join("preview")
    }

    fn clear_previews(&self, id: &str) {
        if let Ok(rd) = std::fs::read_dir(Self::preview_dir()) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if n.starts_with(&format!("{id}_")) && n.ends_with(".jpg") {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    }

    pub fn requeue(&self, id: &str, kind: &str) -> bool {
        let kind = {
            let mut inner = self.inner.lock().unwrap();
            let Some(d) = inner.docs.get_mut(id) else { return false };
            let mut kind = kind.to_string();
            if kind == "ai" && (!is_truthy(d.get("text")) || is_truthy(d.get("vision_tables"))) {
                kind = "full".into(); // the vision model builds the table while reading the image
            }
            d.insert("status".into(), json!("queued"));
            d.insert("error".into(), Value::Null);
            d.insert("warning".into(), Value::Null);
            kind
        };
        let _ = self.tx.send((id.to_string(), kind));
        true
    }

    // ---------- worker ----------
    pub fn start_worker(&self) {
        let rx = self.rx.lock().unwrap().take();
        if let Some(rx) = rx {
            let me = self.clone();
            std::thread::Builder::new().name("worker".into()).spawn(move || me.work(rx)).unwrap();
        }
        std::thread::Builder::new().name("ocr-warmup".into()).spawn(ocr::warm_up).unwrap();
    }

    fn set(&self, id: &str, kv: Vec<(&str, Value)>) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(d) = inner.docs.get_mut(id) {
            for (k, v) in kv {
                d.insert(k.to_string(), v);
            }
        }
    }

    fn work(&self, rx: Receiver<(String, String)>) {
        while let Ok((id, kind)) = rx.recv() {
            let Some(d) = self.get(&id) else { continue };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.process(&id, &d, &kind)));
            match result {
                Ok(Ok(())) => {}
                Ok(Err(e)) => self.set(&id, vec![("status", json!("error")), ("error", json!(e))]),
                Err(p) => {
                    let msg = p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()));
                    self.set(&id, vec![("status", json!("error")), ("error", json!(format!("Error: {}", msg.unwrap_or_default())))]);
                }
            }
            self.save();
        }
    }

    fn process(&self, id: &str, d: &Doc, kind: &str) -> Result<(), String> {
        let path = PathBuf::from(d.get("file").and_then(Value::as_str).unwrap_or(""));
        let mut cur = d.clone();
        if kind == "full" || !is_truthy(d.get("ocr_pages")) {
            self.set(id, vec![("status", json!("ocr")), ("progress", json!(""))]);
            let mut imgs = pages::load_pages(&path, false, int(d.get("rotate")), false).map_err(|e| format!("Error: {e}"))?;
            let mut steps: Vec<String> = vec![];
            // A vision model gets the cropped photo with its real ink colours;
            // local OCR gets the full clean-up (crop + lighting).
            let vision = ocr::choose_engine() == "vision";
            let enhance_on = pages::should_enhance(&path);
            if enhance_on {
                let mut out = vec![];
                for p in imgs {
                    let (img, s) = if vision {
                        crate::enhance::crop_only(p)
                    } else {
                        crate::enhance::enhance(p, crate::enhance::OCR_BLACK)
                    };
                    for st in s {
                        if !steps.contains(&st) {
                            steps.push(st);
                        }
                    }
                    out.push(img);
                }
                imgs = out;
            }
            let img_ver = int(self.get(id).as_ref().and_then(|d| d.get("img_ver"))) + 1;
            self.set(id, vec![("pages", json!(imgs.len())), ("enhanced", json!(steps)), ("img_ver", json!(img_ver))]);
            self.clear_previews(id); // preview must show the image that was read
            let (engine, res) = ocr::run(&path, &imgs, vision && enhance_on, |i, n, e| {
                self.set(id, vec![("progress", json!(format!("{i}/{n}"))), ("engine", json!(e))]);
            })
            .map_err(|e| format!("Error: {e}"))?;
            let boxes = res.boxes.as_ref().map(|b| serde_json::to_value(b).unwrap()).unwrap_or(Value::Null);
            let vt = res.vision_tables.as_ref().map(|v| serde_json::to_value(v).unwrap()).unwrap_or(Value::Null);
            self.set(id, vec![
                ("engine", json!(engine)),
                ("text", json!(res.text)),
                ("ocr_pages", json!(res.pages)),
                ("ocr_boxes", boxes),
                ("vision_tables", vt),
            ]);
            cur = self.get(id).ok_or("document deleted")?;
        }
        self.set(id, vec![("status", json!("ai")), ("progress", json!(""))]);
        let r = structure::OcrResult {
            text: cur.get("text").and_then(Value::as_str).unwrap_or("").to_string(),
            pages: serde_json::from_value(cur.get("ocr_pages").cloned().unwrap_or(json!([]))).unwrap_or_default(),
            boxes: cur.get("ocr_boxes").and_then(|b| serde_json::from_value(b.clone()).ok()),
            vision_tables: cur
                .get("vision_tables")
                .and_then(Value::as_array)
                .map(|v| v.iter().map(normalize).collect::<Vec<_>>())
                .filter(|v| !v.is_empty()),
        };
        #[allow(unused_mut)]
        let (mut table, mode, warn) = structure::run(&r);
        // suppliers with a built-in barcode catalog: Barcode + Match columns
        #[cfg(feature = "pro")]
        crate::catalog::annotate(&mut table, &r.text);
        let tv = table.to_value();
        self.set(id, vec![
            ("table", tv.clone()),
            ("ai_table", tv),
            ("mode", json!(mode)),
            ("warning", json!(warn)),
            ("status", json!("ready")),
            ("confirmed", json!(false)),
            ("progress", json!("")),
        ]);
        Ok(())
    }

    /// Block until no document is queued or processing (CLI mode).
    pub fn wait_idle(&self, timeout_s: f64) {
        let end = now() + timeout_s;
        while now() < end {
            let busy = {
                let inner = self.inner.lock().unwrap();
                inner.docs.values().any(|d| matches!(d.get("status").and_then(Value::as_str), Some("queued" | "ocr" | "ai")))
            };
            if !busy {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ref_and_total_pick_the_grand_total() {
        let f = json!([
            {"key": "Invoice No", "value": "INV-9"},
            {"key": "Sub Total", "value": "10.00"},
            {"key": "Total", "value": "10.60"},
        ]);
        assert_eq!(ref_and_total(&f), ("INV-9".to_string(), "10.60".to_string()));
    }
}
