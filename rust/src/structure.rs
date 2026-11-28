//! Turn OCR rows into a table: header fields + column headers + data rows.
//!
//! Online: an OpenAI-compatible text LLM (DeepSeek by default).
//! Offline: layout rules over the OCR boxes, else over the OCR rows.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{json, Value};

use crate::layout::{self, Item};
use crate::table::{merge_tables, normalize, Field, Table};
use crate::{config, llm};

pub const MAX_CHARS: usize = 14000;

const SYSTEM_PROMPT_HEAD: &str = "You convert OCR text of a scanned business document into a structured table.
The OCR text keeps the printed lines; ' | ' separates columns that were apart on the page.
OCR may contain small errors: fix obvious ones only when certain (e.g. O vs 0 in amounts),
and restore spaces OCR dropped between words (\"CopierPaper\" -> \"Copier Paper\",
\"19/11/202614:32\" -> \"19/11/2026 14:32\").

";

/// Output schema and rules, shared with the one-step vision prompt in ocr.rs.
pub const SCHEMA_RULES: &str = r#"Return ONLY a JSON object with this shape:
{
  "doc_type": "invoice | receipt | statement | quotation | delivery_order | purchase_order | form | other",
  "title": "short title, e.g. 'Invoice INV-001 - ABC Sdn Bhd'",
  "fields": [{"key": "Invoice No", "value": "INV-001"}],
  "columns": ["Description", "Qty", "Unit Price", "Amount"],
  "rows": [["Item A", "2", "10.00", "20.00"]]
}
Rules:
- fields: document-level facts (supplier, customer, document no., dates, currency,
  subtotal, tax, discount, total, payment terms, account no., period...). Keep the
  original wording of labels; translate nothing.
- columns/rows: the repeating records (invoice line items, receipt items,
  statement transactions). Every row has exactly len(columns) cells; use "" when empty.
- Keep values as printed (numbers without thousands separators are fine; keep
  decimals). Dates as printed. Item codes and barcodes: every digit, as text.
- When printed, keep these as separate columns: item code, barcode, description,
  UOM (CTN/PCS/PKT...), quantity, free/FOC quantity, unit price, discount, and the
  line amount after discount (name that column "Nett Amount" if the document shows
  both a gross and a nett amount).
- Put subtotal, tax (SST), rounding and the grand total in fields as separate keys.
- If the document has no repeating records, put everything in fields and return
  columns ["Item", "Value"] with rows copied from fields.
- Never invent data that is not in the text."#;

pub fn choose_mode() -> &'static str {
    let mode = config::get("AI_MODE").to_lowercase();
    if mode == "offline" || !llm::text_llm_ready() {
        return "offline";
    }
    if mode == "online" {
        return "online";
    }
    if llm::is_reachable(&config::get("LLM_BASE_URL")) {
        "online"
    } else {
        "offline"
    }
}

/// The JSON object in a model reply (first "{" to last "}").
pub fn extract_json(text: &str) -> Result<Value, String> {
    let t = text.trim();
    let (Some(a), Some(b)) = (t.find('{'), t.rfind('}')) else {
        return Err("no JSON object in reply".into());
    };
    if b < a {
        return Err("no JSON object in reply".into());
    }
    serde_json::from_str(&t[a..=b]).map_err(|e| e.to_string())
}

/// Split OCR text into pieces under `limit`, cutting only at line ends.
pub fn chunks(text: &str, limit: usize) -> Vec<String> {
    if text.chars().count() <= limit {
        return vec![text.to_string()];
    }
    let mut out = vec![];
    let mut cur = String::new();
    for line in text.split('\n') {
        let line: String = line.chars().take(limit).collect();
        if !cur.is_empty() && cur.chars().count() + line.chars().count() + 1 > limit {
            out.push(std::mem::take(&mut cur));
        }
        if cur.is_empty() {
            cur = line;
        } else {
            cur.push('\n');
            cur.push_str(&line);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub fn ai_structure(text: &str) -> Result<Table, String> {
    let parts_text = chunks(text, MAX_CHARS);
    let mut parts: Vec<Table> = vec![];
    let system = format!("{SYSTEM_PROMPT_HEAD}{SCHEMA_RULES}");
    for (n, chunk) in parts_text.iter().enumerate() {
        let mut user = format!("OCR text:\n{chunk}");
        if parts_text.len() > 1 {
            let mut note = format!("This is part {} of {} of ONE document.", n + 1, parts_text.len());
            if parts.first().is_some_and(|p| !p.rows.is_empty()) {
                note += &format!(
                    " If its records continue the same table, use exactly these columns: {}.",
                    py_json_list(&parts[0].columns)
                );
            }
            user = format!("{note}\n{user}");
        }
        let reply = llm::chat(
            &config::get("LLM_BASE_URL"),
            &config::get("LLM_API_KEY"),
            &config::get("LLM_MODEL"),
            json!([{"role": "system", "content": system}, {"role": "user", "content": user}]),
            true,
            120,
            8000,
        )
        .map_err(|e| e.0)?;
        parts.push(normalize(&extract_json(&reply)?));
    }
    Ok(merge_tables(&parts))
}

/// json.dumps(list, ensure_ascii=False): `["a", "b"]`.
fn py_json_list(items: &[String]) -> String {
    let inner: Vec<String> = items.iter().map(|s| serde_json::to_string(s).unwrap()).collect();
    format!("[{}]", inner.join(", "))
}

static KV: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*([^:：|]{1,30}?)\s*[:：]\s*(.+?)\s*$").unwrap());
static NUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[-+]?\(?[$€£¥RM]*\s*\d[\d,]*(\.\d+)?\)?%?$").unwrap());
static TOTALISH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)total|tax|sst|gst|subtotal|amount|合计|总计|税|金额|小计").unwrap());

fn num(s: &str) -> bool {
    NUM.is_match(s)
}

fn kv_fields(rows: &[Vec<String>]) -> (Vec<Field>, std::collections::HashSet<usize>) {
    let mut fields = vec![];
    let mut used = std::collections::HashSet::new();
    // Label: value pairs, either in one cell ("Date: 1/1") or two cells.
    for (i, r) in rows.iter().enumerate() {
        if r.len() == 1 {
            if let Some(m) = KV.captures(&r[0]) {
                fields.push(Field { key: m[1].trim().to_string(), value: m[2].trim().to_string() });
                used.insert(i);
            }
        } else if r.len() == 2 {
            let label_colon = r[0].trim_end().ends_with([':', '：']);
            let totals = r[0].chars().count() <= 25
                && !num(&r[0])
                && num(&r[1].replace(' ', ""))
                && TOTALISH.is_match(&r[0]);
            if label_colon || totals {
                fields.push(Field {
                    key: r[0].trim_end_matches([':', '：', ' ']).to_string(),
                    value: r[1].clone(),
                });
                used.insert(i);
            }
        }
    }
    (fields, used)
}

/// Offline table from OCR box positions. Tables on several pages with the
/// same columns are joined. None when no header row is found.
pub fn layout_structure(pages: &[Vec<Vec<String>>], boxes: &[Vec<Item>]) -> Option<Table> {
    let all: Vec<Vec<String>> = pages.iter().flatten().cloned().collect();
    let fields = kv_fields(&all).0;
    let mut columns: Option<Vec<String>> = None;
    let mut rows = vec![];
    for items in boxes {
        if items.is_empty() {
            continue;
        }
        let Some(t) = layout::build_table(items) else { continue };
        match &columns {
            None => columns = Some(t.columns),
            Some(c) if c.len() != t.columns.len() => continue,
            _ => {}
        }
        rows.extend(t.rows);
    }
    let columns = columns?;
    Some(normalize(&json!({"doc_type": "other", "fields": fields, "columns": columns, "rows": rows})))
}

pub fn rule_structure(pages: &[Vec<Vec<String>>]) -> Table {
    let rows: Vec<Vec<String>> = pages.iter().flatten().cloned().collect();
    let (fields, used) = kv_fields(&rows);

    // Largest block of consecutive rows with the same (>=3) column count.
    let mut best: Option<(usize, usize, usize)> = None;
    let mut i = 0;
    while i < rows.len() {
        let n = rows[i].len();
        let mut j = i;
        while j + 1 < rows.len() && rows[j + 1].len() == n {
            j += 1;
        }
        if n >= 3 && best.is_none_or(|(s, e, _)| (j - i) > (e - s)) {
            best = Some((i, j, n));
        }
        i = j + 1;
    }
    let Some((s, e, n)) = best else {
        // Counter.most_common: highest count, first seen on a tie.
        let mut counts: Vec<(usize, usize)> = vec![];
        for r in rows.iter().filter(|r| r.len() >= 2) {
            match counts.iter_mut().find(|(len, _)| *len == r.len()) {
                Some(c) => c.1 += 1,
                None => counts.push((r.len(), 1)),
            }
        }
        if let Some(&(n, _)) = counts.iter().fold(None::<&(usize, usize)>, |b, c| match b {
            Some(b) if b.1 >= c.1 => Some(b),
            _ => Some(c),
        }) {
            let block: Vec<&Vec<String>> = rows.iter().filter(|r| r.len() == n).collect();
            let cols: Vec<String> = (1..=n).map(|k| format!("Col {k}")).collect();
            return normalize(&json!({"doc_type": "other", "fields": fields, "columns": cols, "rows": block}));
        }
        let text_rows: Vec<Vec<String>> =
            rows.iter().enumerate().filter(|(k, _)| !used.contains(k)).map(|(_, r)| vec![r.join(" ")]).collect();
        return normalize(&json!({"doc_type": "other", "fields": fields, "columns": ["Text"], "rows": text_rows}));
    };
    let header = &rows[s];
    let has_header = header.iter().filter(|c| num(&c.replace(' ', ""))).count() == 0 && e > s;
    let cols: Vec<String> = if has_header { header.clone() } else { (1..=n).map(|k| format!("Col {k}")).collect() };
    let body = if has_header { &rows[s + 1..=e] } else { &rows[s..=e] };
    normalize(&json!({"doc_type": "other", "fields": fields, "columns": cols, "rows": body}))
}

/// What OCR produced for one document.
#[derive(Default, Clone)]
pub struct OcrResult {
    pub text: String,
    pub pages: Vec<Vec<Vec<String>>>,
    pub boxes: Option<Vec<Vec<Item>>>,
    /// Tables the vision model already built, one per page.
    pub vision_tables: Option<Vec<Table>>,
}

pub fn offline(r: &OcrResult) -> Table {
    if let Some(boxes) = r.boxes.as_ref().filter(|b| !b.is_empty()) {
        if let Some(t) = layout_structure(&r.pages, boxes) {
            return t;
        }
    }
    rule_structure(&r.pages)
}

/// (table, mode used, warning)
pub fn run(r: &OcrResult) -> (Table, &'static str, Option<String>) {
    if let Some(vt) = r.vision_tables.as_ref().filter(|v| !v.is_empty()) {
        return (merge_tables(vt), "ai", None);
    }
    if choose_mode() == "online" {
        return match ai_structure(&r.text) {
            Ok(t) => (t, "ai", None),
            Err(e) => (offline(r), "rules", Some(format!("AI failed, used offline rules: {e}"))),
        };
    }
    (offline(r), "rules", None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(v: &[&[&str]]) -> Vec<Vec<String>> {
        v.iter().map(|r| r.iter().map(|s| s.to_string()).collect()).collect()
    }

    #[test]
    fn rules_find_fields_and_the_largest_block() {
        let page = rows(&[
            &["Invoice No: INV-001"],
            &["Item", "Qty", "Amount"],
            &["Paper", "2", "20.00"],
            &["Pens", "10", "5.00"],
            &["Total", "25.00"],
        ]);
        let t = rule_structure(&[page]);
        assert_eq!(t.columns, vec!["Item", "Qty", "Amount"]);
        assert_eq!(t.rows.len(), 2);
        assert_eq!(t.fields[0], Field { key: "Invoice No".into(), value: "INV-001".into() });
        assert_eq!(t.fields[1], Field { key: "Total".into(), value: "25.00".into() });
    }

    #[test]
    fn chunks_cut_at_line_ends() {
        let text = (0..10).map(|i| format!("line {i} xxxxxxxx")).collect::<Vec<_>>().join("\n");
        let parts = chunks(&text, 40);
        assert!(parts.len() > 1 && parts.iter().all(|p| p.chars().count() <= 40));
        assert_eq!(parts.join("\n"), text);
    }

    #[test]
    fn normalize_pads_and_folds_rows() {
        let t = normalize(&json!({"columns": ["A", "B"], "rows": [["1"], ["1", "2", "3"], ["", ""]], "fields": [["k", 5]]}));
        assert_eq!(t.rows, rows(&[&["1", ""], &["1", "2 3"]]));
        assert_eq!(t.fields[0].value, "5");
        assert_eq!(t.doc_type, "other");
    }
}
