//! The table every document becomes: header fields, column names, rows.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Field {
    pub key: String,
    pub value: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Table {
    pub doc_type: String,
    pub title: String,
    pub fields: Vec<Field>,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

/// Python's str() for JSON values coming from an AI reply or the page.
pub fn pystr(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "None".into(),
        Value::Bool(b) => if *b { "True".into() } else { "False".into() },
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn cell(v: &Value) -> String {
    if v.is_null() { String::new() } else { pystr(v).trim().to_string() }
}

fn truthy(v: Option<&Value>) -> Option<&Value> {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(Value::Array(a)) if a.is_empty() => None,
        Some(Value::Object(o)) if o.is_empty() => None,
        Some(Value::Number(n)) if n.as_f64() == Some(0.0) => None,
        other => other,
    }
}

/// Clean any table-like JSON: every row exactly as wide as the columns,
/// fields as key/value strings, empty rows dropped.
pub fn normalize(t: &Value) -> Table {
    let mut cols: Vec<String> = match truthy(t.get("columns")) {
        Some(Value::Array(a)) => a.iter().map(|c| pystr(c).trim().to_string()).filter(|c| !c.is_empty()).collect(),
        _ => vec![],
    };
    if cols.is_empty() {
        cols = vec!["Text".into()];
    }
    let n = cols.len();
    let mut rows = vec![];
    if let Some(Value::Array(rs)) = truthy(t.get("rows")) {
        for r in rs {
            let mut cells: Vec<String> = match r {
                Value::Array(a) => a.iter().map(cell).collect(),
                Value::Object(o) => o.values().map(cell).collect(),
                other => vec![cell(other)],
            };
            if cells.len() < n {
                cells.resize(n, String::new());
            } else if cells.len() > n {
                let tail = cells[n - 1..].join(" ");
                cells.truncate(n - 1);
                cells.push(tail);
            }
            if cells.iter().any(|c| !c.is_empty()) {
                rows.push(cells);
            }
        }
    }
    let mut fields = vec![];
    if let Some(Value::Array(fs)) = truthy(t.get("fields")) {
        for f in fs {
            let (k, v) = match f {
                Value::Object(o) => (
                    o.get("key").map(|k| pystr(k).trim().to_string()).unwrap_or_default(),
                    o.get("value").cloned().unwrap_or(Value::String(String::new())),
                ),
                Value::Array(a) if a.len() >= 2 => (pystr(&a[0]).trim().to_string(), a[1].clone()),
                _ => continue,
            };
            if !k.is_empty() {
                fields.push(Field { key: k, value: cell(&v) });
            }
        }
    }
    Table {
        doc_type: truthy(t.get("doc_type")).map(pystr).unwrap_or_else(|| "other".into()),
        title: truthy(t.get("title")).map(|v| pystr(v).trim().to_string()).unwrap_or_default(),
        fields,
        columns: cols,
        rows,
    }
}

impl Table {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap()
    }
}

/// Join tables from consecutive chunks/pages of one document. Columns come
/// from the first part that has rows; later rows are matched by column name
/// (or by position when the names differ but the count is the same).
pub fn merge_tables(parts: &[Table]) -> Table {
    if parts.is_empty() {
        return normalize(&Value::Object(Default::default()));
    }
    let base = parts.iter().find(|p| !p.rows.is_empty()).unwrap_or(&parts[0]);
    let cols = base.columns.clone();
    let mut fields: Vec<Field> = vec![];
    let mut seen = std::collections::HashSet::new();
    let mut rows = vec![];
    for p in parts {
        for f in &p.fields {
            if seen.insert(f.key.to_lowercase()) {
                fields.push(f.clone());
            }
        }
        if p.rows.is_empty() {
            continue;
        }
        if p.columns == cols || p.columns.len() == cols.len() {
            rows.extend(p.rows.iter().cloned());
            continue;
        }
        let idx: std::collections::HashMap<String, usize> =
            p.columns.iter().enumerate().map(|(k, c)| (c.to_lowercase(), k)).collect();
        for r in &p.rows {
            rows.push(cols.iter().map(|c| idx.get(&c.to_lowercase()).map(|&k| r[k].clone()).unwrap_or_default()).collect());
        }
    }
    let first = &parts[0];
    let title = if first.title.is_empty() { base.title.clone() } else { first.title.clone() };
    let v = serde_json::json!({"doc_type": first.doc_type, "title": title, "fields": fields, "columns": cols, "rows": rows});
    normalize(&v)
}
