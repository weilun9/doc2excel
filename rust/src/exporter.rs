//! Write documents to a formatted .xlsx workbook.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use rust_xlsxwriter::{Color, Format, FormatBorder, Workbook, Worksheet, XlsxError};

use crate::table::Table;

/// A document as the exporter needs it.
pub struct ExportDoc<'a> {
    pub name: &'a str,
    pub table: &'a Table,
}

static NUM_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\(?-?(RM|\$|USD|MYR|€|£|¥|S\$)?\s*-?\d{1,3}(,\d{3})*(\.\d+)?\)?$|^\(?-?\d+(\.\d+)?\)?$").unwrap()
});

#[derive(Debug, PartialEq, Clone)]
pub enum Cell {
    Text(String),
    Int(i64),
    Float(f64),
}

/// Number-looking strings become numbers so Excel can sum them. Codes with
/// leading zeros (00123), long reference numbers and anything ambiguous stay text.
pub fn to_cell_value(v: &str) -> Cell {
    let s = v.trim();
    if s.is_empty() || !NUM_RE.is_match(&s.replace(' ', "")) {
        return Cell::Text(s.to_string());
    }
    let neg = (s.starts_with('(') && s.ends_with(')')) || s.trim_start_matches('(').starts_with('-');
    let digits: String = s.chars().filter(|c| c.is_ascii_digit() || *c == '.' || (c.is_numeric() && !c.is_ascii())).collect();
    let text = || Cell::Text(s.to_string());
    if digits.is_empty() || digits.matches('.').count() > 1 {
        return text();
    }
    if digits.len() > 1 && digits.starts_with('0') && !digits.starts_with("0.") {
        return text();
    }
    if digits.replace('.', "").chars().count() > 15 {
        return text();
    }
    if !digits.contains('.') && !s.contains(',') && digits.chars().count() >= 10 {
        return text(); // account / phone / reference numbers stay text
    }
    if digits.contains('.') {
        match digits.parse::<f64>() {
            Ok(f) => Cell::Float(if neg { -f } else { f }),
            Err(_) => text(),
        }
    } else {
        match digits.parse::<i64>() {
            Ok(i) => Cell::Int(if neg { -i } else { i }),
            Err(_) => text(),
        }
    }
}

struct Styles {
    head: Format,
    key: Format,
    boxed: Format,
    money: Format,
    title: Format,
    source: Format,
}

fn styles() -> Styles {
    let line = Color::RGB(0xB4C6E7);
    let boxed = Format::new().set_border(FormatBorder::Thin).set_border_color(line);
    Styles {
        head: boxed.clone().set_background_color(Color::RGB(0x1F4E79)).set_bold().set_font_color(Color::White).set_text_wrap().set_align(rust_xlsxwriter::FormatAlign::VerticalCenter),
        key: boxed.clone().set_background_color(Color::RGB(0xDDEBF7)).set_bold(),
        money: boxed.clone().set_num_format("#,##0.00"),
        boxed,
        title: Format::new().set_bold().set_font_size(14),
        source: Format::new().set_italic().set_font_color(Color::RGB(0x808080)),
    }
}

/// Widths per column, measured like the Python build (CJK counts double).
#[derive(Default)]
struct Widths(HashMap<u16, usize>);
impl Widths {
    fn note(&mut self, col: u16, text: &str) {
        let w = text.chars().map(|c| if c as u32 > 0x2E80 { 2 } else { 1 }).sum();
        let e = self.0.entry(col).or_insert(0);
        *e = (*e).max(w);
    }
    fn apply(&self, ws: &mut Worksheet) -> Result<(), XlsxError> {
        for (&c, &w) in &self.0 {
            ws.set_column_width(c, (w + 2).clamp(8, 60) as f64)?;
        }
        Ok(())
    }
}

fn cell_text(c: &Cell) -> String {
    match c {
        Cell::Text(s) => s.clone(),
        Cell::Int(i) => i.to_string(),
        Cell::Float(f) => {
            let s = f.to_string();
            if s.contains('.') { s } else { format!("{s}.0") }
        }
    }
}

/// Write one cell. Text is always written as text, so a scanned "=SUM(...)"
/// never becomes a live formula.
fn put(ws: &mut Worksheet, w: &mut Widths, row: u32, col: u16, v: &Cell, fmt: Option<&Format>, money: Option<&Format>) -> Result<(), XlsxError> {
    w.note(col, &cell_text(v));
    match (v, fmt) {
        (Cell::Text(s), Some(f)) => ws.write_string_with_format(row, col, s, f).map(|_| ()),
        (Cell::Text(s), None) => ws.write_string(row, col, s).map(|_| ()),
        (Cell::Int(i), Some(f)) => ws.write_number_with_format(row, col, *i as f64, f).map(|_| ()),
        (Cell::Int(i), None) => ws.write_number(row, col, *i as f64).map(|_| ()),
        (Cell::Float(x), _) => {
            let f = money.or(fmt);
            match f {
                Some(f) => ws.write_number_with_format(row, col, *x, f).map(|_| ()),
                None => ws.write_number(row, col, *x).map(|_| ()),
            }
        }
    }
}

fn write_table(ws: &mut Worksheet, w: &mut Widths, st: &Styles, start: u32, columns: &[String], rows: &[Vec<String>]) -> Result<u32, XlsxError> {
    for (j, name) in columns.iter().enumerate() {
        put(ws, w, start, j as u16, &Cell::Text(name.clone()), Some(&st.head), None)?;
    }
    for (i, r) in rows.iter().enumerate() {
        for (j, v) in r.iter().enumerate() {
            put(ws, w, start + 1 + i as u32, j as u16, &to_cell_value(v), Some(&st.boxed), Some(&st.money))?;
        }
    }
    Ok(start + rows.len() as u32)
}

fn safe_sheet(name: &str, used: &mut HashSet<String>) -> String {
    let cleaned: String = name.chars().map(|c| if "[]:*?/\\".contains(c) { '_' } else { c }).collect();
    let mut base: String = cleaned.trim_matches('\'').chars().take(31).collect();
    if base.is_empty() {
        base = "Sheet".into();
    }
    let mut cand = base.clone();
    let mut n = 2;
    while used.contains(&cand.to_lowercase()) {
        let suffix = format!(" ({n})");
        cand = base.chars().take(31 - suffix.chars().count()).collect::<String>() + &suffix;
        n += 1;
    }
    used.insert(cand.to_lowercase());
    cand
}

fn label<'a>(d: &'a ExportDoc) -> &'a str {
    if d.table.title.is_empty() { d.name } else { &d.table.title }
}

fn doc_sheet(ws: &mut Worksheet, st: &Styles, d: &ExportDoc) -> Result<(), XlsxError> {
    let t = d.table;
    let mut w = Widths::default();
    let mut r = 0u32;
    put(ws, &mut w, r, 0, &Cell::Text(label(d).to_string()), Some(&st.title), None)?;
    r += 1;
    put(ws, &mut w, r, 0, &Cell::Text(format!("Source: {}", d.name)), Some(&st.source), None)?;
    r += 2;
    if !t.fields.is_empty() {
        for f in &t.fields {
            put(ws, &mut w, r, 0, &Cell::Text(f.key.clone()), Some(&st.key), None)?;
            put(ws, &mut w, r, 1, &to_cell_value(&f.value), Some(&st.boxed), None)?;
            r += 1;
        }
        r += 1;
    }
    let header = r;
    let last = write_table(ws, &mut w, st, header, &t.columns, &t.rows)?;
    if !t.rows.is_empty() {
        ws.autofilter(header, 0, last, t.columns.len() as u16 - 1)?;
    }
    ws.set_freeze_panes(header + 1, 0)?;
    w.apply(ws)
}

/// mode: per_doc (one sheet each) | combined (all rows in one sheet) | both.
pub fn export(docs: &[ExportDoc], path: &Path, mode: &str) -> Result<PathBuf, XlsxError> {
    let path = if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("xlsx")) {
        path.to_path_buf()
    } else {
        path.with_extension("xlsx")
    };
    let st = styles();
    let mut wb = Workbook::new();
    let mut used = HashSet::new();

    if mode == "combined" || mode == "both" {
        let mut cols: Vec<String> = vec![];
        for d in docs {
            for c in &d.table.columns {
                if !cols.contains(c) {
                    cols.push(c.clone());
                }
            }
        }
        let mut out_rows = vec![];
        for d in docs {
            let idx: HashMap<&String, usize> = d.table.columns.iter().enumerate().map(|(k, c)| (c, k)).collect();
            for r in &d.table.rows {
                let mut row = vec![label(d).to_string()];
                row.extend(cols.iter().map(|c| idx.get(c).map(|&k| r[k].clone()).unwrap_or_default()));
                out_rows.push(row);
            }
        }
        let ws = wb.add_worksheet().set_name(safe_sheet("All rows", &mut used))?;
        let mut w = Widths::default();
        let mut head = vec!["Document".to_string()];
        head.extend(cols.iter().cloned());
        let last = write_table(ws, &mut w, &st, 0, &head, &out_rows)?;
        if !out_rows.is_empty() {
            ws.autofilter(0, 0, last, cols.len() as u16)?;
        }
        ws.set_freeze_panes(1, 1)?;
        w.apply(ws)?;

        let mut keys: Vec<String> = vec![];
        for d in docs {
            for f in &d.table.fields {
                if !keys.contains(&f.key) {
                    keys.push(f.key.clone());
                }
            }
        }
        let srows: Vec<Vec<String>> = docs
            .iter()
            .map(|d| {
                let fm: HashMap<&String, &String> = d.table.fields.iter().map(|f| (&f.key, &f.value)).collect();
                let mut row = vec![label(d).to_string(), d.name.to_string(), d.table.doc_type.clone()];
                row.extend(keys.iter().map(|k| fm.get(k).map(|v| v.to_string()).unwrap_or_default()));
                row
            })
            .collect();
        let ws2 = wb.add_worksheet().set_name(safe_sheet("Summary", &mut used))?;
        let mut w2 = Widths::default();
        let mut head2: Vec<String> = vec!["Document".into(), "File".into(), "Type".into()];
        head2.extend(keys);
        write_table(ws2, &mut w2, &st, 0, &head2, &srows)?;
        ws2.set_freeze_panes(1, 1)?;
        w2.apply(ws2)?;
    }

    if mode == "per_doc" || mode == "both" {
        for d in docs {
            let stem = Path::new(d.name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let name = if d.table.title.is_empty() { stem } else { d.table.title.clone() };
            let ws = wb.add_worksheet().set_name(safe_sheet(&name, &mut used))?;
            doc_sheet(ws, &st, d)?;
        }
    }

    if wb.worksheets().is_empty() {
        wb.add_worksheet().set_name("Empty")?;
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    wb.save(&path)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_become_numbers_codes_stay_text() {
        assert_eq!(to_cell_value("1,234.50"), Cell::Float(1234.5));
        assert_eq!(to_cell_value("RM 20.00"), Cell::Float(20.0));
        assert_eq!(to_cell_value("(5.00)"), Cell::Float(-5.0));
        assert_eq!(to_cell_value("12"), Cell::Int(12));
        assert_eq!(to_cell_value("00123"), Cell::Text("00123".into()));
        assert_eq!(to_cell_value("0123456789"), Cell::Text("0123456789".into()));
        assert_eq!(to_cell_value("=SUM(A1)"), Cell::Text("=SUM(A1)".into()));
    }

    #[test]
    fn sheet_names_are_safe_and_unique() {
        let mut used = HashSet::new();
        assert_eq!(safe_sheet("a/b", &mut used), "a_b");
        assert_eq!(safe_sheet("A_B", &mut used), "A_B (2)");
        assert_eq!(safe_sheet(&"x".repeat(40), &mut used).chars().count(), 31);
    }
}
