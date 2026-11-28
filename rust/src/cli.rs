//! Headless mode: `--process FILE... --out OUT.xlsx [--mode both]`.

use std::path::Path;

use serde_json::Value;

use crate::exporter::{self, ExportDoc};
use crate::store::Store;
use crate::{config, table};

pub fn run(files: &[String], out: &str, mode: &str) -> i32 {
    let tmp = std::env::temp_dir().join(format!("doc2excel_cli_{}", uuid::Uuid::new_v4().simple()));
    config::use_temp_data(&tmp);
    config::load();
    let _ = std::fs::create_dir_all(config::inbox_dir());
    let store = Store::new();
    store.start_worker();
    for f in files {
        if store.add_file(Path::new(f), None, "local", false).is_none() {
            println!("skip (unsupported): {f}");
        }
    }
    store.wait_idle(600.0);
    let mut ids = store.ids();
    ids.reverse();
    let docs: Vec<_> = ids.iter().filter_map(|i| store.get(i)).collect();
    let s = |d: &serde_json::Map<String, Value>, k: &str| d.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let mut ready = vec![];
    for d in &docs {
        println!("== {}: status={} ocr={} table={}", s(d, "name"), s(d, "status"), s(d, "engine"), s(d, "mode"));
        if !s(d, "warning").is_empty() {
            println!("   warning: {}", s(d, "warning"));
        }
        if !s(d, "error").is_empty() {
            println!("   error: {}", s(d, "error"));
        }
        if let Some(t) = d.get("table").filter(|t| t.is_object()).map(table::normalize) {
            println!("   title={:?} fields={} columns={:?} rows={}", t.title, t.fields.len(), t.columns, t.rows.len());
            ready.push((s(d, "name"), t));
        }
    }
    let _ = std::fs::remove_dir_all(&tmp);
    if ready.is_empty() {
        return 1;
    }
    let ed: Vec<ExportDoc> = ready.iter().map(|(n, t)| ExportDoc { name: n, table: t }).collect();
    match exporter::export(&ed, Path::new(out), mode) {
        Ok(p) => {
            println!("exported: {}", p.display());
            0
        }
        Err(e) => {
            println!("export failed: {e}");
            1
        }
    }
}
