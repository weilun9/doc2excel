//! SmartAcc DynaMod supplier bills: OCR table -> 进单整理表 + import files.
//! Pro edition only. Python counterpart: app/dynamod.py (same rules, same
//! messages), app/destinations/dynamod.py (the routes' logic).
//!
//! DynaMod's Supplier Invoice / Supplier Credit Note import takes ONE table with
//! five columns: Supplier ID | Location ID | Barcode | Unit Price | Quantity.
//! Quantity is in PCS and Unit Price = line nett amount / PCS (max 4 decimals).
//!
//! This module
//!   * reads the user's own 进单整理模板 (sheets 供应商 + 条码对照) for supplier
//!     codes and the barcode/PCS-per-unit lookup. That workbook holds business
//!     data, so it stays on the user's PC (path in settings), never in the app;
//!   * turns a confirmed table into a bill (header + lines) with the same rules
//!     as the template's formulas: barcode = system > handwritten > first 12
//!     digits of the printed EAN, PCS = qty x PCS-per-unit, price =
//!     ROUND(nett / PCS, 4), and checks 差额 / Cent Adjustment;
//!   * fills a copy of the template (formulas kept) so the user reviews the
//!     bills the way they already do;
//!   * writes one import file per bill into a copy of DynaMod's own blank
//!     template, cells only (no whole-column formats, no extra sheets);
//!   * reads an edited 整理表 back and writes the import files from its green
//!     A:E columns, replacing the manual filter / copy / paste-values step.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use calamine::{Data, Reader};
use chrono::NaiveDate;
use regex::Regex;
use serde_json::{json, Value};

use crate::config;
use crate::table::Table;
use crate::xlsxedit::{self, Book, CellVal, Put};

pub const DEFAULT_LOCATION: &str = "HQ";

/// DynaMod's blank import templates (Sheet1 + Table1 A1:E1048576, header
/// only), used when the user's own copy is not in DYNAMOD_TEMPLATE_DIR.
const INVOICE_TEMPLATE: &[u8] = include_bytes!("../../assets/dynamod/SupplierInvoice.xlsx");
const CN_TEMPLATE: &[u8] = include_bytes!("../../assets/dynamod/SupplierCreditNote.xlsx");

/// PCS per unit when the barcode table has no entry. None = must be filled in;
/// a unit not in this list also must be filled in.
fn unit_pcs(unit: &str) -> Option<f64> {
    Some(match unit {
        "" | "PCS" | "PC" | "PCE" | "UNIT" | "UNITS" | "UNT" | "EA" | "EACH" | "PKT" | "PK" | "PACK" | "PAC" | "BAG" | "BTL"
        | "BOTTLE" | "TIN" | "CAN" | "JAR" | "KG" | "KGS" | "包" | "瓶" | "罐" | "个" | "条" => 1.0,
        "DOZ" | "DOZEN" | "DZ" | "DZN" | "打" => 12.0,
        _ => return None, // BOX, CTN, CARTON, OTR, BUNDLE, CASE, 箱 ... and unknown units
    })
}

// ---------------------------------------------------------------- helpers
/// Python's round(x, n) (correctly rounded from the binary value).
pub fn pyround(x: f64, n: usize) -> f64 {
    format!("{x:.n$}").parse().unwrap_or(x)
}

/// A number the way Python's str() / repr() writes it: 48 for 48.0.
pub fn fmt_num(v: f64) -> String {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 1e16 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// Python's f"{v:g}" for the quantities shown in remarks.
fn fmt_g(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e6 {
        return format!("{}", v as i64);
    }
    let s = format!("{:.*}", 5usize.saturating_sub(v.abs().log10().floor().max(0.0) as usize), v);
    if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s }
}

pub fn norm_key(s: &str) -> String {
    static WS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
    WS.replace_all(s, " ").trim().to_uppercase()
}

/// For matching names: OCR often drops or adds spaces.
pub fn loose_key(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_uppercase()
}

pub fn to_num(s: &str) -> Option<f64> {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"-?\d[\d,]*(\.\d+)?").unwrap());
    if s.is_empty() {
        return None;
    }
    let s = s.replace(' ', "");
    let neg = (s.starts_with('(') && s.ends_with(')')) || s.starts_with('-');
    let cleaned = s.replace("RM", "").replace('$', "");
    let m = NUMBER.find(&cleaned)?;
    let n: f64 = m.as_str().replace(',', "").trim_start_matches('-').parse().ok()?;
    Some(if neg { -n } else { n })
}

/// A workbook cell as text (str() in Python, with whole numbers as integers).
fn data_str(d: &Data) -> String {
    match d {
        Data::Empty => String::new(),
        Data::String(s) => s.clone(),
        Data::Float(f) => fmt_num(*f),
        Data::Int(i) => i.to_string(),
        Data::Bool(b) => if *b { "True".into() } else { "False".into() },
        Data::DateTime(dt) => dt.as_f64().to_string(),
        Data::DateTimeIso(s) | Data::DurationIso(s) => s.clone(),
        Data::Error(e) => format!("{e}"),
    }
}

fn data_num(d: &Data) -> Option<f64> {
    match d {
        Data::Float(f) => Some(*f),
        Data::Int(i) => Some(*i as f64),
        Data::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Data::String(s) => to_num(s),
        _ => None,
    }
}

/// Barcode / Stock ID as text. A number Excel stored (e.g. 955643988207.0)
/// becomes its digits again; text is kept exactly (trimmed).
fn text_barcode(d: &Data) -> String {
    match d {
        Data::String(s) => s.trim().to_string(),
        other => data_str(other),
    }
}

fn truthy(d: &Data) -> bool {
    match d {
        Data::Empty => false,
        Data::String(s) => !s.is_empty(),
        Data::Float(f) => *f != 0.0,
        Data::Int(i) => *i != 0,
        Data::Bool(b) => *b,
        _ => true,
    }
}

pub fn parse_date(s: &str) -> Option<NaiveDate> {
    static YMD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|\D)(\d{4})[/\-.年](\d{1,2})[/\-.月](\d{1,2})").unwrap());
    static DMY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|\D)(\d{1,2})[/\-.](\d{1,2})[/\-.](\d{2,4})(?:\D|$)").unwrap());
    static DMONY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d{1,2})[\s\-/]*([A-Za-z]{3})[A-Za-z]*[\s\-/,]*(\d{2,4})").unwrap());
    let s = s.trim();
    let n = |m: &str| m.parse::<i32>().unwrap_or(0);
    if let Some(c) = YMD.captures(s) {
        return NaiveDate::from_ymd_opt(n(&c[1]), n(&c[2]) as u32, n(&c[3]) as u32);
    }
    if let Some(c) = DMY.captures(s) {
        let (d, mo, mut y) = (n(&c[1]), n(&c[2]), n(&c[3]));
        if y < 100 {
            y += 2000;
        }
        return NaiveDate::from_ymd_opt(y, mo as u32, d as u32);
    }
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    if let Some(c) = DMONY.captures(s) {
        if let Some(mi) = MONTHS.iter().position(|m| *m == c[2].to_lowercase()) {
            let mut y = n(&c[3]);
            if y < 100 {
                y += 2000;
            }
            return NaiveDate::from_ymd_opt(y, mi as u32 + 1, n(&c[1]) as u32);
        }
    }
    None
}

/// Excel's date serial (1900 system).
fn excel_serial(d: NaiveDate) -> f64 {
    (d - NaiveDate::from_ymd_opt(1899, 12, 30).unwrap()).num_days() as f64
}

// ---------------------------------------------------------------- lookups
#[derive(Clone, Debug)]
pub struct Entry {
    pub sid: String,
    pub code: String,
    pub name: String,
    pub barcode: String,
    pub ppu: Option<f64>,
}

/// Supplier keywords and the barcode table from the user's 整理模板.
#[derive(Default)]
pub struct Lookups {
    pub suppliers: Vec<(String, String)>, // (KEYWORD, ID)
    pub barcodes: HashMap<String, Entry>, // "ID|KEY" -> entry
    by_name: HashMap<String, String>,     // "ID|NAME" -> "ID|KEY"
    order: Vec<String>,
}

fn sheet_rows(path: &Path, name: &str) -> Option<Vec<Vec<Data>>> {
    let mut wb = calamine::open_workbook_auto(path).ok()?;
    if !wb.sheet_names().iter().any(|n| n == name) {
        return None;
    }
    let range = wb.worksheet_range(name).ok()?;
    let Some((_, end_c)) = range.end() else { return Some(vec![]) };
    let end_r = range.end().map_or(0, |e| e.0);
    // absolute rows from row 1 (index 0), so row numbers match the sheet
    Some(
        (0..=end_r)
            .map(|r| (0..=end_c.max(19)).map(|c| range.get_value((r, c)).cloned().unwrap_or(Data::Empty)).collect())
            .collect(),
    )
}

impl Lookups {
    pub fn new(suppliers: Vec<(String, String)>, entries: Vec<(String, Entry)>) -> Lookups {
        let mut lk = Lookups { suppliers, ..Default::default() };
        for (k, e) in entries {
            if !lk.barcodes.contains_key(&k) {
                lk.order.push(k.clone());
            }
            lk.barcodes.insert(k, e);
        }
        for k in lk.order.clone() {
            let e = &lk.barcodes[&k];
            if !e.name.is_empty() {
                lk.by_name.entry(format!("{}|{}", e.sid, loose_key(&e.name))).or_insert(k);
            }
        }
        lk
    }

    pub fn from_workbook(path: &Path) -> Lookups {
        if !path.exists() {
            return Lookups::default();
        }
        let mut sup = vec![];
        for r in sheet_rows(path, "供应商").unwrap_or_default().into_iter().skip(1) {
            if truthy(&r[0]) && truthy(&r[1]) {
                sup.push((norm_key(&data_str(&r[0])), data_str(&r[1]).trim().to_string()));
            }
        }
        let mut entries = vec![];
        for r in sheet_rows(path, "条码对照").unwrap_or_default().into_iter().skip(1) {
            let (sid, code, name, bc, ppu) = (&r[1], &r[2], &r[3], &r[4], &r[6]);
            if !truthy(sid) || !(truthy(code) || truthy(name)) || matches!(bc, Data::Empty) || matches!(bc, Data::String(s) if s.is_empty()) {
                continue;
            }
            let sid = data_str(sid).trim().to_string();
            let entry = Entry {
                sid: sid.clone(),
                code: if matches!(code, Data::Empty) { String::new() } else { text_barcode(code) },
                name: if truthy(name) { data_str(name) } else { String::new() },
                barcode: text_barcode(bc),
                ppu: data_num(ppu),
            };
            let key = format!("{sid}|{}", norm_key(if entry.code.is_empty() { &entry.name } else { &entry.code }));
            entries.push((key, entry));
        }
        Lookups::new(sup, entries)
    }

    /// (Supplier ID, matched keyword): the longest keyword found wins, so
    /// 'ABC TRADING' beats 'ABC'.
    pub fn supplier(&self, text: &str) -> (String, String) {
        let up = norm_key(text).replace(' ', ""); // OCR often drops spaces
        let mut best = (String::new(), String::new());
        for (kw, sid) in &self.suppliers {
            let k = kw.replace(' ', "");
            if !k.is_empty() && up.contains(&k) && k.chars().count() > best.1.replace(' ', "").chars().count() {
                best = (sid.clone(), kw.clone());
            }
        }
        best
    }

    /// (mapping key as written in 条码对照 col C, entry) or None.
    pub fn find(&self, sid: &str, code: &str, name: &str, printed: &str) -> Option<(String, Entry)> {
        let key_of = |e: &Entry| if e.code.is_empty() { e.name.clone() } else { e.code.clone() };
        for k in [code, printed, name] {
            if !k.is_empty() {
                if let Some(e) = self.barcodes.get(&format!("{sid}|{}", norm_key(k))) {
                    return Some((key_of(e), e.clone()));
                }
            }
        }
        if !name.is_empty() {
            if let Some(k) = self.by_name.get(&format!("{sid}|{}", loose_key(name))) {
                let e = &self.barcodes[k];
                return Some((key_of(e), e.clone()));
            }
        }
        None
    }
}

// ---------------------------------------------------------------- doc -> bill
fn rx(p: &str) -> Regex {
    Regex::new(&format!("(?i){p}")).unwrap()
}

/// (field, regex on the column name); first match per column wins.
static COL_RULES: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    vec![
        ("barcode_hw", rx(r"hand.*(bar|code)|手写.*条码")),
        ("price_hw", rx(r"hand.*(price|sell)|手写.*(售价|价)")),
        ("mark", rx(r"^(mark|remark|note|标记|备注)s?$")),
        ("barcode", rx(r"bar\s*code|barcode|ean|upc|条码")),
        ("foc", rx(r"\bfoc\b|free|bonus|赠|免费")),
        ("unit", rx(r"^(uom|u/?m|unit|units|单位|pack(ing)?)$")),
        ("qty", rx(r"qty|quantity|数量|q'?ty")),
        ("nett", rx(r"\bnett?(\b|\s*(amt|amount|value))|折后")),
        ("amount", rx(r"amount|amt|total|value|金额|总额")),
        ("code", rx(r"code|item\s*no|art(icle)?\s*no|sku|stock|货号|编号|代码|^no\.?\s*barang")),
        ("name", rx(r"desc|particular|item|product|品名|名称|货品|商品|description")),
    ]
});
static SKIP_COL: LazyLock<Regex> = LazyLock::new(|| rx(r"unit\s*price|price|rate|disc|tax|sst|gst|单价|折扣|税"));

static FIELD_RULES: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    vec![
        ("invoice_no", rx(r"(invoice|inv|bill|credit\s*note|c/?n|doc(ument)?|receipt)\s*(no|number|#)|单号|发票号|^no\.?$")),
        ("date", rx(r"^(invoice\s*|doc(ument)?\s*|c/?n\s*)?date$|^日期$|^date\b")),
        ("terms", rx(r"term|付款")),
        ("subtotal", rx(r"sub\s*-?\s*total|total\s*(excl|before|b4)|小计|gross\s*total|^total\s*amount\s*excl")),
        ("sst", rx(r"\bsst\b|service\s*tax|sales\s*tax|\bgst\b|\btax\b|税")),
        ("rounding", rx(r"round")),
        ("total", rx(r"total|amount\s*(due|payable)|合计|总计|总额|应付")),
    ]
});

pub(crate) fn classify_columns(columns: &[String], rows: &[Vec<String>]) -> HashMap<&'static str, usize> {
    static NETT_TOTAL: LazyLock<Regex> = LazyLock::new(|| rx(r"nett?\b|total|amount"));
    static UNIT_PRICE: LazyLock<Regex> = LazyLock::new(|| rx(r"unit|price"));
    let mut found: HashMap<&'static str, usize> = HashMap::new();
    for (j, c) in columns.iter().enumerate() {
        let name = c.trim();
        for (field, re) in COL_RULES.iter() {
            if found.contains_key(field) {
                continue;
            }
            if ["amount", "nett", "qty", "name", "code", "unit"].contains(field) && SKIP_COL.is_match(name) && !NETT_TOTAL.is_match(name) {
                continue;
            }
            if *field == "amount" && UNIT_PRICE.is_match(name) {
                continue;
            }
            if re.is_match(name) {
                found.insert(field, j);
                break;
            }
        }
    }
    if let Some(j) = found.remove("nett") {
        found.insert("amount", j);
    } else if !found.contains_key("amount") && !rows.is_empty() {
        // No amount heading: the rightmost mostly-numeric column is the line amount.
        for j in (0..columns.len()).rev() {
            let vals: Vec<&String> = rows.iter().filter(|r| j < r.len() && !r[j].trim().is_empty()).map(|r| &r[j]).collect();
            let numeric = vals.iter().filter(|v| to_num(v).is_some()).count();
            if !vals.is_empty() && numeric as f64 >= 0.8 * vals.len() as f64 && !found.values().any(|v| *v == j) {
                found.insert("amount", j);
                break;
            }
        }
    }
    found
}

fn split_qty_unit(v: &str) -> (Option<f64>, String) {
    static QU: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*(-?\d[\d,]*(?:\.\d+)?)\s*([A-Za-z一-鿿]*)").unwrap());
    match QU.captures(v) {
        Some(c) => (c[1].replace(',', "").parse().ok(), c[2].to_uppercase()),
        None => (to_num(v), String::new()),
    }
}

fn header_fields(table: &Table) -> HashMap<&'static str, String> {
    static NOT_TOTAL: LazyLock<Regex> = LazyLock::new(|| rx(r"sub|excl|before|小计"));
    static DUE: LazyLock<Regex> = LazyLock::new(|| rx(r"due|到期"));
    let mut out = HashMap::new();
    for f in &table.fields {
        let k = f.key.as_str();
        for (field, re) in FIELD_RULES.iter() {
            if *field == "total" && NOT_TOTAL.is_match(k) {
                continue;
            }
            if *field == "date" && DUE.is_match(k) {
                continue;
            }
            if re.is_match(k) && !out.contains_key(field) {
                out.insert(*field, f.value.clone());
                break;
            }
        }
    }
    out
}

pub fn doc_type(text: &str) -> &'static str {
    static CN: LazyLock<Regex> = LazyLock::new(|| rx(r"credit\s*note|\bC/?N\s*(no|number)|贷项|退货单"));
    if CN.is_match(text) { "CN" } else { "Invoice" }
}

/// An EAN printed inside a cell: a run of exactly 12-14 digits.
fn find_ean(s: &str) -> Option<(usize, usize)> {
    static DIGITS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+").unwrap());
    DIGITS.find_iter(s).find(|m| (12..=14).contains(&m.as_str().len())).map(|m| (m.start(), m.end()))
}

#[derive(Clone, Debug, Default)]
pub struct Line {
    pub line: usize,
    pub code: String,
    pub name: String,
    pub printed: String,
    pub hand: String,
    pub unit: String,
    pub qty: f64,
    pub amount: Option<f64>,
    pub sell: Option<f64>,
    pub mark: String,
    pub key: String,
    pub system: String,
    pub ppu: Option<f64>,
    pub barcode: String,
    pub pcs: Option<f64>,
    pub unit_price: Option<f64>,
    pub problems: Vec<String>,
}

/// One import row: Supplier ID, Location ID, Barcode, Unit Price, Quantity (PCS).
pub type ImportRow = (String, String, String, f64, f64);

#[derive(Clone, Debug, Default)]
#[allow(dead_code)] // lines_total / diff / cent_adj: kept like the Python bill, for checks and debugging
pub struct Bill {
    pub doc_id: String,
    pub kind: String, // Invoice | CN
    pub supplier_name: String,
    pub supplier_id: String,
    pub invoice_no: String,
    pub date: Option<NaiveDate>,
    pub date_text: String,
    pub terms: String,
    pub subtotal: Option<f64>,
    pub sst: Option<f64>,
    pub rounding: Option<f64>,
    pub total: Option<f64>,
    pub lines: Vec<Line>,
    pub lines_total: f64,
    pub diff: Option<f64>,
    pub cent_adj: Option<f64>,
    pub location: String,
    pub problems: Vec<String>,
    pub ready: bool,
    pub source: String,
    /// Rows read back from an edited 整理表 (instead of the lines).
    pub rows: Option<Vec<ImportRow>>,
}

/// The parts of a document a bill is built from.
pub struct DocIn<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub text: &'a str,
    pub table: &'a Table,
}

pub fn bill_from_doc(doc: &DocIn, lk: &Lookups, location: &str) -> Bill {
    let table = doc.table;
    let mut parts = vec![doc.text.to_string(), table.title.clone()];
    parts.extend(table.fields.iter().map(|f| format!("{}: {}", f.key, f.value)));
    let text = parts.join("\n");
    let (sid, kw) = lk.supplier(&text);
    let mut sup_name = String::new();
    if !kw.is_empty() {
        let k = kw.replace(' ', "");
        for line in text.lines() {
            if norm_key(line).replace(' ', "").contains(&k) {
                sup_name = line.split('|').next().unwrap_or("").trim().to_string();
                if !norm_key(&sup_name).contains(&kw) {
                    sup_name = format!("{kw} / {sup_name}"); // keep the template's SEARCH() working
                }
                break;
            }
        }
    }
    let f = header_fields(table);
    let fget = |k: &str| f.get(k).cloned().unwrap_or_default();
    let inv_no: String = fget("invoice_no").chars().filter(|c| !c.is_whitespace()).collect();
    let cols = classify_columns(&table.columns, &table.rows);
    let cell = |row: &Vec<String>, key: &str| -> String { cols.get(key).and_then(|j| row.get(*j)).cloned().unwrap_or_default() };

    let mut raw: Vec<Line> = vec![];
    for row in &table.rows {
        let (mut name, mut code) = (cell(row, "name").trim().to_string(), cell(row, "code").trim().to_string());
        let mut printed = cell(row, "barcode").trim().to_string();
        if printed.is_empty() {
            // an EAN printed inside the code/description cell
            if let Some((s, e)) = find_ean(&code) {
                printed = code[s..e].to_string();
            } else if let Some((s, e)) = find_ean(&name) {
                printed = name[s..e].to_string();
                name = format!("{}{}", &name[..s], &name[e..]).trim_matches([' ', '-']).to_string();
            }
        }
        if !printed.is_empty() && code == printed {
            code.clear();
        }
        let (qty, mut unit) = split_qty_unit(&cell(row, "qty"));
        let u = cell(row, "unit");
        if !u.is_empty() {
            unit = u.trim().to_uppercase();
        }
        let foc = to_num(&cell(row, "foc")).unwrap_or(0.0);
        let amount = to_num(&cell(row, "amount"));
        if qty.is_none() && amount.is_none() && name.is_empty() && code.is_empty() {
            continue;
        }
        let digits: String = printed.chars().filter(char::is_ascii_digit).collect();
        if (12..=14).contains(&digits.len()) {
            printed = digits;
        }
        raw.push(Line {
            code,
            name,
            printed,
            hand: cell(row, "barcode_hw").trim().to_string(),
            unit,
            qty: qty.unwrap_or(0.0) + foc,
            amount,
            sell: to_num(&cell(row, "price_hw")),
            mark: cell(row, "mark").trim().to_string(),
            ..Default::default()
        });
    }

    // FOC lines (amount 0) for an item that also has a paid line: add the
    // quantity to the paid line, amount unchanged.
    let mut lines: Vec<Line> = vec![];
    for r in raw {
        if r.amount.unwrap_or(0.0) == 0.0 && r.qty != 0.0 {
            let twin = lines.iter_mut().find(|x| {
                x.amount.unwrap_or(0.0) != 0.0
                    && ((!r.code.is_empty() && x.code == r.code)
                        || (!r.printed.is_empty() && x.printed == r.printed)
                        || (!r.name.is_empty() && norm_key(&x.name) == norm_key(&r.name)))
            });
            if let Some(t) = twin {
                t.qty += r.qty;
                t.mark = format!("{} FOC+{}", t.mark, fmt_g(r.qty)).trim().to_string();
                continue;
            }
        }
        lines.push(r);
    }

    // built-in barcode catalog of the supplier (catalog.rs), after the user's 条码对照
    let cat = crate::catalog::for_text(&text);
    let mut out_lines = vec![];
    for (n, mut r) in lines.into_iter().enumerate() {
        let hit = if sid.is_empty() { None } else { lk.find(&sid, &r.code, &r.name, &r.printed) };
        let (key, entry) = match hit {
            Some((k, e)) => (k, Some(e)),
            None => (r.code.clone(), None),
        };
        let system = entry.as_ref().map(|e| e.barcode.clone()).unwrap_or_default();
        // PCS per unit: the barcode table's value, else the unit's usual size.
        // A carton-type unit (CTN/OTR/BOX...) with no size > 1 in the table must
        // be filled in by hand - guessing 1 would import a carton as one piece.
        let unit_ppu = unit_pcs(&r.unit);
        let mut ppu = match entry.as_ref().and_then(|e| e.ppu).filter(|p| *p != 0.0) {
            Some(p) => Some(p),
            None => unit_ppu,
        };
        if unit_ppu.is_none() && ppu.unwrap_or(0.0) <= 1.0 {
            ppu = None;
        }
        let printed = r.printed.clone();
        let mut barcode = if !system.is_empty() {
            system.clone()
        } else if !r.hand.is_empty() {
            r.hand.clone()
        } else if printed.chars().count() == 13 && printed.chars().all(|c| c.is_ascii_digit()) {
            printed[..12].to_string()
        } else {
            printed
        };
        let pcs = match ppu {
            Some(p) if p != 0.0 && r.qty != 0.0 => Some(r.qty * p),
            _ => None,
        };
        let price = match (pcs, r.amount) {
            (Some(p), Some(a)) if p != 0.0 => Some(pyround(a / p, 4)),
            _ => None,
        };
        let mut problems = vec![];
        // Not in the user's 条码对照 and nothing handwritten: the supplier's
        // built-in catalog. A barcode found only by a similar name is a guess
        // the user must confirm (by correcting or keeping it in the table).
        // packaging under a fixed DynaMod code (PVC crate, empty beer bottle)
        let fixed = if barcode.is_empty() { crate::catalog::fixed_code(&r.name) } else { None };
        if let Some(code) = fixed {
            barcode = code.to_string();
        }
        // a barcode written beside the line, glued to the name by OCR
        let written = if barcode.is_empty() { crate::catalog::barcode_in_name(&r.name) } else { None };
        if let Some(f) = &written {
            barcode = f.barcode.clone();
            if f.kind != crate::catalog::Written::InDynamod {
                problems.push(format!("条码 {} 是从单上写的字读出来的，请核对", f.barcode));
            }
        }
        if let (Some(cat), true) = (cat.as_ref(), written.is_none() && fixed.is_none() && system.is_empty() && r.hand.is_empty()) {
            let unit = r.amount.filter(|_| r.qty != 0.0).map(|a| a / r.qty);
            if let Some(hit) = cat.lookup(&r.name, unit) {
                let m = &hit.m;
                if barcode.is_empty() {
                    barcode = m.product.barcode.clone();
                }
                if barcode == m.product.barcode && !m.product.in_dynamod() {
                    problems.push(format!("{} {} 不在 DynaMod 资料库，先在 DynaMod 建这个货品", m.product.barcode, m.product.desc));
                }
                if hit.elsewhere && barcode == m.product.barcode {
                    problems.push(format!("{} {} 不在这个供应商的货品里，是从 DynaMod 全部货品中找到的，请核对", m.product.barcode, m.product.desc));
                } else if m.kind == crate::catalog::Kind::Similar && barcode == m.product.barcode {
                    problems.push(format!("条码按相似商品推测（{} {}），请核对", m.product.barcode, m.product.desc));
                }
            }
        }
        if barcode.is_empty() {
            problems.push("缺条码".to_string());
        }
        if ppu.is_none() {
            problems.push(format!("{} 要填每单位几 PCS", if r.unit.is_empty() { "单位" } else { &r.unit }));
        }
        if r.amount.is_none() {
            problems.push("缺金额".into());
        }
        if r.qty == 0.0 {
            problems.push("缺数量".into());
        }
        if r.amount.unwrap_or(0.0) == 0.0 && r.qty != 0.0 {
            problems.push("FOC 没有对应的货品".into());
        }
        r.line = n + 1;
        r.key = key;
        r.system = system;
        r.ppu = ppu;
        r.barcode = barcode;
        r.pcs = pcs;
        r.unit_price = price;
        r.problems = problems;
        out_lines.push(r);
    }

    let lines_total = pyround(out_lines.iter().map(|l| l.amount.unwrap_or(0.0)).sum(), 2);
    let (mut subtotal, sst, rnd, total) = (to_num(&fget("subtotal")), to_num(&fget("sst")), to_num(&fget("rounding")), to_num(&fget("total")));
    if subtotal.is_none() {
        if let Some(t) = total {
            subtotal = Some(pyround(t - sst.unwrap_or(0.0) - rnd.unwrap_or(0.0), 2));
        }
    }
    let diff = subtotal.map(|s| pyround(s - lines_total, 2));
    let cent = total.map(|t| pyround(t - lines_total, 2));
    let mut problems = vec![];
    if sid.is_empty() {
        problems.push("找不到供应商（在 整理模板 的 供应商 表加关键字）".to_string());
    }
    if inv_no.is_empty() {
        problems.push("缺供应商单号".into());
    }
    match diff {
        None => problems.push("单上没有读到小计/总额，无法对账".into()),
        Some(d) if d.abs() >= 0.01 => problems.push(format!("差额 {d:.2}：明细跟纸本小计对不上（漏行或读错）")),
        _ => {}
    }
    let bad_lines = out_lines.iter().filter(|l| !l.problems.is_empty()).count();
    if bad_lines > 0 {
        problems.push(format!("{bad_lines} 行要检查"));
    }
    if out_lines.is_empty() {
        problems.push("没有明细行".into());
    }
    let date_text = fget("date");
    Bill {
        doc_id: format!("{}-{}", if sid.is_empty() { "XXXX" } else { &sid }, if inv_no.is_empty() { doc.id } else { &inv_no }),
        kind: doc_type(&text).into(),
        supplier_name: sup_name,
        supplier_id: sid,
        invoice_no: inv_no,
        date: parse_date(&date_text),
        date_text,
        terms: fget("terms"),
        subtotal,
        sst,
        rounding: rnd,
        total,
        lines: out_lines,
        lines_total,
        diff,
        cent_adj: cent,
        location: location.into(),
        ready: problems.is_empty(),
        problems,
        source: doc.name.into(),
        rows: None,
    }
}

pub fn import_rows(bill: &Bill) -> Vec<ImportRow> {
    bill.lines
        .iter()
        .map(|l| (bill.supplier_id.clone(), bill.location.clone(), l.barcode.clone(), l.unit_price.unwrap_or(0.0), l.pcs.unwrap_or(0.0)))
        .collect()
}

// ---------------------------------------------------------------- import file
fn template_bytes(kind: &str) -> Vec<u8> {
    let name = if kind == "CN" { "SupplierCreditNote.xlsx" } else { "SupplierInvoice.xlsx" };
    let dir = config::get("DYNAMOD_TEMPLATE_DIR");
    if !dir.is_empty() {
        if let Ok(b) = std::fs::read(Path::new(&dir).join(name)) {
            return b;
        }
    }
    if kind == "CN" { CN_TEMPLATE.to_vec() } else { INVOICE_TEMPLATE.to_vec() }
}

/// Copy the blank template and put the rows into Sheet1 from A2, the way
/// "paste values" would: values only, text cells for the three ID columns,
/// the template's own styles for price/qty. Nothing else in the file changes.
pub fn write_import_file(rows: &[ImportRow], kind: &str, out_path: &Path) -> Result<PathBuf, String> {
    write_import_file_from(rows, &template_bytes(kind), out_path)
}

fn write_import_file_from(rows: &[ImportRow], template: &[u8], out_path: &Path) -> Result<PathBuf, String> {
    static SI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<si>(.*?)</si>").unwrap());
    static SI_ALL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<si>.*</si>").unwrap());
    static COUNT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"count="(\d+)""#).unwrap());
    static UCOUNT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"uniqueCount="\d+""#).unwrap());
    static SHEETDATA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)(<sheetData>.*?)(</sheetData>)").unwrap());
    static DIM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"<dimension ref="[^"]*"/>"#).unwrap());
    static COLS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"<col [^>]*min="(\d+)"[^>]*max="(\d+)"[^>]*style="(\d+)""#).unwrap());

    let book = Book::from_bytes(template)?;
    let sheet_name = first_sheet_path(&book)?;
    let sheet = String::from_utf8_lossy(book.file(&sheet_name).ok_or("template has no sheet")?).into_owned();
    let sst = String::from_utf8_lossy(book.file("xl/sharedStrings.xml").ok_or("template has no shared strings")?).into_owned();
    let mut strings: Vec<String> = SI.captures_iter(&sst).map(|c| c[1].to_string()).collect();
    let mut index: HashMap<String, usize> = strings.iter().enumerate().map(|(i, s)| (s.clone(), i)).collect();
    let mut count: usize = COUNT.captures(&sst).and_then(|c| c[1].parse().ok()).unwrap_or(strings.len());
    let mut styles: HashMap<char, String> = HashMap::new();
    for c in COLS.captures_iter(&sheet) {
        let (lo, hi): (u32, u32) = (c[1].parse().unwrap_or(0), c[2].parse().unwrap_or(0));
        for col in lo..=hi.min(5) {
            if (1..=5).contains(&col) {
                styles.insert(b"ABCDE"[col as usize - 1] as char, c[3].to_string());
            }
        }
    }
    let st = |c: char, d: &str| styles.get(&c).cloned().unwrap_or_else(|| d.to_string());
    let mut sidx = |text: &str| -> usize {
        let esc = xlsxedit::xml_escape(text).replace("&quot;", "\"");
        let item = if text != text.trim() { format!("<t xml:space=\"preserve\">{esc}</t>") } else { format!("<t>{esc}</t>") };
        if let Some(i) = index.get(&item) {
            return *i;
        }
        strings.push(item.clone());
        index.insert(item, strings.len() - 1);
        strings.len() - 1
    };
    let mut xml_rows = String::new();
    for (i, (sid, loc, bc, price, qty)) in rows.iter().enumerate() {
        let r = i + 2;
        let mut cells = String::new();
        for (col, val) in [('A', sid), ('B', loc), ('C', bc)] {
            cells.push_str(&format!("<c r=\"{col}{r}\" s=\"{}\" t=\"s\"><v>{}</v></c>", st(col, "1"), sidx(val)));
            count += 1;
        }
        cells.push_str(&format!("<c r=\"D{r}\" s=\"{}\"><v>{}</v></c>", st('D', "0"), fmt_num(pyround(*price, 4))));
        cells.push_str(&format!("<c r=\"E{r}\" s=\"{}\"><v>{}</v></c>", st('E', "0"), fmt_num(pyround(*qty, 4))));
        xml_rows.push_str(&format!("<row r=\"{r}\" spans=\"1:5\">{cells}</row>"));
    }
    let sheet = if sheet.contains("<sheetData/>") {
        sheet.replacen("<sheetData/>", &format!("<sheetData>{xml_rows}</sheetData>"), 1)
    } else {
        SHEETDATA.replace(&sheet, |c: &regex::Captures| format!("{}{xml_rows}{}", &c[1], &c[2])).into_owned()
    };
    let sheet = DIM.replace(&sheet, format!(r#"<dimension ref="A1:E{}"/>"#, (rows.len() + 1).max(1)).as_str()).into_owned();
    let all: String = strings.iter().map(|s| format!("<si>{s}</si>")).collect();
    let sst = if SI_ALL.is_match(&sst) {
        SI_ALL.replace(&sst, regex::NoExpand(&all)).into_owned()
    } else {
        sst.replacen("</sst>", &format!("{all}</sst>"), 1)
    };
    let sst = COUNT.replace(&sst, format!("count=\"{count}\"").as_str()).into_owned();
    let sst = UCOUNT.replace(&sst, format!("uniqueCount=\"{}\"", strings.len()).as_str()).into_owned();
    let mut files: Vec<(String, Vec<u8>)> = vec![];
    for name in book.file_names() {
        let data = if name == sheet_name {
            sheet.clone().into_bytes()
        } else if name == "xl/sharedStrings.xml" {
            sst.clone().into_bytes()
        } else {
            book.file(&name).unwrap().to_vec()
        };
        files.push((name, data));
    }
    xlsxedit::write_zip(&files, out_path)?;
    Ok(out_path.to_path_buf())
}

fn first_sheet_path(book: &Book) -> Result<String, String> {
    let rels = String::from_utf8_lossy(book.file("xl/_rels/workbook.xml.rels").ok_or("not a workbook")?).into_owned();
    let wbx = String::from_utf8_lossy(book.file("xl/workbook.xml").ok_or("not a workbook")?).into_owned();
    let rid = Regex::new(r#"<sheet [^>]*r:id="([^"]+)""#).unwrap().captures(&wbx).ok_or("no sheet")?[1].to_string();
    let rid = regex::escape(&rid);
    let t = Regex::new(&format!(r#"<Relationship [^>]*Id="{rid}"[^>]*Target="([^"]+)""#))
        .unwrap()
        .captures(&rels)
        .or_else(|| Regex::new(&format!(r#"<Relationship [^>]*Target="([^"]+)"[^>]*Id="{rid}""#)).unwrap().captures(&rels))
        .ok_or("no sheet target")?[1]
        .trim_start_matches('/')
        .to_string();
    Ok(if t.starts_with("xl/") { t } else { format!("xl/{t}") })
}

pub fn safe_name(s: &str) -> String {
    static BAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"[\\/:*?"<>|]+"#).unwrap());
    let s = BAD.replace_all(s, "_");
    let s = s.trim_matches([' ', '.']);
    if s.is_empty() { "bill".into() } else { s.into() }
}

// ---------------------------------------------------------------- 整理表
const YELLOW: &str = "FFFFF2CC";

fn put_val(book: &mut Book, ws: usize, reference: &str, v: Option<f64>) {
    match v {
        Some(n) => book.ws(ws).put(reference, Put::Num(n)),
        None => book.ws(ws).put(reference, Put::Clear),
    }
}

/// A text cell: stored as text with the "@" format, like openpyxl's data_type "s".
fn put_text(book: &mut Book, ws: usize, reference: &str, s: &str) {
    book.ws(ws).put(reference, Put::Str(s));
    if !s.is_empty() {
        book.number_format(ws, reference, "@");
    }
}

/// The template has formulas down to a fixed row; copy row 2's formulas
/// further down if the bills need more rows.
fn ensure_formula_rows(book: &mut Book, ws: usize, upto: u32, formula_cols: &str) {
    for col in formula_cols.chars() {
        let src = format!("{col}2");
        let Some(f) = book.ws_ref(ws).formula_at(&src) else { continue };
        let style = book.ws_ref(ws).style(&src);
        for r in 3..=upto {
            let at = format!("{col}{r}");
            if book.ws_ref(ws).get(&at).is_empty() {
                let moved = xlsxedit::move_formula(&f, r as i64 - 2, 0);
                book.ws(ws).put_formula(&at, &moved, &style);
            }
        }
    }
}

/// Copy the user's 进单整理模板 and fill 表头 / 明细 input cells only; the
/// template's formulas (Supplier ID, system barcode, PCS, price, 差额,
/// Cent Adjustment, 检查) do the rest when Excel opens it.
pub fn write_workbook(bills: &[Bill], template: &Path, out_path: &Path) -> Result<PathBuf, String> {
    let mut book = Book::open(template)?;
    if !book.has_sheet("表头") || !book.has_sheet("明细") {
        return Err("dm_not_workbook".into());
    }
    let head = book.sheet("表头")?;
    let det = book.sheet("明细")?;

    // Drop the template's example bill (状态 = 例子) - input cells only.
    let mut examples: HashSet<String> = HashSet::new();
    for r in 2..=book.ws_ref(head).max_row() {
        if book.ws_ref(head).get(&format!("O{r}")).text().trim() == "例子" {
            examples.insert(book.ws_ref(head).get(&format!("A{r}")).text());
            for col in "ABCEFGHIJKOP".chars() {
                book.ws(head).put(&format!("{col}{r}"), Put::Clear);
            }
        }
    }
    for r in 2..=book.ws_ref(det).max_row() {
        let v = book.ws_ref(det).get(&format!("F{r}"));
        if !matches!(v, CellVal::Empty) && examples.contains(&v.text()) {
            for col in "FGHIJKMNOQRS".chars() {
                book.ws(det).put(&format!("{col}{r}"), Put::Clear);
            }
        }
    }
    let next_free = |book: &Book, ws: usize, col: char| -> u32 {
        let mut r = 2;
        while !book.ws_ref(ws).get(&format!("{col}{r}")).is_empty() {
            r += 1;
        }
        r
    };
    let mut hr = next_free(&book, head, 'A');
    let mut dr = next_free(&book, det, 'F');
    ensure_formula_rows(&mut book, head, hr + bills.len() as u32, "DLMN");
    ensure_formula_rows(&mut book, det, dr + bills.iter().map(|b| b.lines.len() as u32).sum::<u32>(), "ABCDELPT");
    for b in bills {
        let h = |c: char| format!("{c}{hr}");
        book.ws(head).put(&h('A'), Put::Str(&b.doc_id));
        book.ws(head).put(&h('B'), Put::Str(&b.kind));
        book.ws(head).put(&h('C'), Put::Str(if b.supplier_name.is_empty() { &b.supplier_id } else { &b.supplier_name }));
        if b.supplier_id.is_empty() {
            book.fill(head, &h('D'), YELLOW);
        }
        put_text(&mut book, head, &h('E'), &b.invoice_no);
        match b.date {
            Some(d) => {
                book.ws(head).put(&h('F'), Put::Num(excel_serial(d)));
                book.number_format(head, &h('F'), "dd/mm/yyyy");
            }
            None => book.ws(head).put(&h('F'), Put::Str(&b.date_text)),
        }
        book.ws(head).put(&h('G'), Put::Str(&b.terms));
        for (col, v) in [('H', b.subtotal), ('I', b.sst), ('J', b.rounding), ('K', b.total)] {
            put_val(&mut book, head, &h(col), v);
            book.number_format(head, &h(col), "#,##0.00");
        }
        book.ws(head).put(&h('O'), Put::Str(if b.ready { "可以导入" } else { "要检查" }));
        let note: Vec<String> = std::iter::once(format!("来源 {}", b.source)).chain(b.problems.iter().cloned()).collect();
        book.ws(head).put(&h('P'), Put::Str(&note.join("；")));
        hr += 1;
        for l in &b.lines {
            let d = |c: char| format!("{c}{dr}");
            book.ws(det).put(&d('F'), Put::Str(&b.doc_id));
            book.ws(det).put(&d('G'), Put::Num(l.line as f64));
            put_text(&mut book, det, &d('H'), if l.system.is_empty() { &l.code } else { &l.key });
            put_text(&mut book, det, &d('I'), &l.name);
            put_text(&mut book, det, &d('J'), &l.printed);
            put_text(&mut book, det, &d('K'), &l.hand);
            book.ws(det).put(&d('M'), Put::Str(&l.unit));
            book.ws(det).put(&d('N'), Put::Num(l.qty));
            match l.ppu {
                Some(p) if p != 1.0 => book.ws(det).put(&d('O'), Put::Num(p)),
                Some(_) => {}
                None => book.fill(det, &d('O'), YELLOW), // template treats blank as 1: must be filled
            }
            put_val(&mut book, det, &d('Q'), l.amount);
            book.number_format(det, &d('Q'), "#,##0.00");
            put_val(&mut book, det, &d('R'), l.sell);
            let marks: Vec<&str> = std::iter::once(l.mark.as_str()).chain(l.problems.iter().map(String::as_str)).filter(|x| !x.is_empty()).collect();
            book.ws(det).put(&d('S'), Put::Str(&marks.join("；")));
            dr += 1;
        }
    }
    book.save(out_path)?;
    Ok(out_path.to_path_buf())
}

/// Read an edited 整理表 (saved by Excel, so formula results are stored)
/// and return bills built from 明细 A:E. Returns (bills, notes).
pub fn bills_from_workbook(path: &Path) -> Result<(Vec<Bill>, Vec<String>), String> {
    let (Some(head), Some(det)) = (sheet_rows(path, "表头"), sheet_rows(path, "明细")) else {
        return Err("dm_not_workbook".into());
    };
    struct Info {
        kind: String,
        diff: Data,
    }
    let mut info: HashMap<String, Info> = HashMap::new();
    for r in head.iter().skip(1) {
        if truthy(&r[0]) {
            let kind = if truthy(&r[1]) { data_str(&r[1]) } else { "Invoice".into() };
            info.insert(data_str(&r[0]).trim().to_string(), Info { kind, diff: r[12].clone() });
        }
    }
    let mut order: Vec<String> = vec![];
    let mut bills: HashMap<String, Bill> = HashMap::new();
    let mut notes = vec![];
    let mut uncached = 0;
    for r in det.iter().skip(1) {
        let doc_id = if truthy(&r[5]) { data_str(&r[5]).trim().to_string() } else { String::new() };
        if doc_id.is_empty() {
            continue;
        }
        if matches!(r[0], Data::Empty) && matches!(r[2], Data::Empty) && !matches!(&r[13], Data::Empty) && !matches!(&r[13], Data::String(s) if s.is_empty()) {
            uncached += 1;
        }
        let b = bills.entry(doc_id.clone()).or_insert_with(|| {
            order.push(doc_id.clone());
            Bill {
                doc_id: doc_id.clone(),
                kind: info.get(&doc_id).map_or("Invoice".into(), |i| i.kind.clone()),
                rows: Some(vec![]),
                ..Default::default()
            }
        });
        let rows = b.rows.as_mut().unwrap();
        let (sid, loc, bc, price, qty, check) = (&r[0], &r[1], text_barcode(&r[2]), data_num(&r[3]), data_num(&r[4]), &r[19]);
        let line = if truthy(&r[6]) { data_str(&r[6]) } else { (rows.len() + 1).to_string() };
        let check_s = match check {
            Data::String(s) => Some(s.clone()),
            _ => None,
        };
        if !truthy(sid) || !truthy(loc) || bc.is_empty() || price.is_none() || qty.is_none_or(|q| q == 0.0) {
            let why = if truthy(check) { data_str(check) } else { "五栏不完整".into() };
            b.problems.push(format!("第 {line} 行：{why}"));
            continue;
        }
        let unit = norm_key(&data_str(&r[12]));
        if !unit.is_empty() && unit_pcs(&unit).is_none() && data_num(&r[14]).unwrap_or(0.0) <= 1.0 {
            // the template's PCS formula counts a blank size as 1
            b.problems.push(format!("第 {line} 行：{unit} 没有填每单位几 PCS"));
            continue;
        }
        if let Some(c) = check_s {
            if c != "OK" && !c.starts_with("四舍五入差") {
                b.problems.push(format!("第 {line} 行：{c}"));
            }
        }
        rows.push((data_str(sid).trim().to_string(), data_str(loc).trim().to_string(), bc, pyround(price.unwrap(), 4), qty.unwrap()));
    }
    if uncached > 0 {
        notes.push("这个文件的公式还没有算出结果：请先用 Excel 打开、保存，再生成导入文件。".to_string());
    }
    let mut out = vec![];
    for id in order {
        let mut b = bills.remove(&id).unwrap();
        match info.get(&id) {
            Some(i) => {
                if let Some(d) = match &i.diff {
                    Data::Float(f) => Some(*f),
                    Data::Int(n) => Some(*n as f64),
                    _ => None,
                } {
                    if d.abs() >= 0.01 {
                        b.problems.push(format!("差额 {d:.2}"));
                    }
                }
            }
            None => b.problems.push("表头 没有这张单".into()),
        }
        b.ready = b.problems.is_empty() && b.rows.as_ref().is_some_and(|r| !r.is_empty());
        out.push(b);
    }
    Ok((out, notes))
}

/// One file per ready bill: <单据ID>.xlsx. Returns a result per bill.
pub fn write_import_files(bills: &[Bill], out_dir: &Path) -> Vec<Value> {
    bills
        .iter()
        .map(|b| {
            if !b.ready {
                return json!({"doc_id": b.doc_id, "ok": false, "problems": b.problems});
            }
            let rows = b.rows.clone().unwrap_or_else(|| import_rows(b));
            match write_import_file(&rows, &b.kind, &out_dir.join(format!("{}.xlsx", safe_name(&b.doc_id)))) {
                Ok(p) => json!({"doc_id": b.doc_id, "ok": true, "path": p.to_string_lossy(), "lines": rows.len()}),
                Err(e) => json!({"doc_id": b.doc_id, "ok": false, "problems": [format!("写文件失败：{e}")]}),
            }
        })
        .collect()
}

// ---------------------------------------------------------------- destination
pub fn workbook() -> Option<PathBuf> {
    let w = config::get("DYNAMOD_WORKBOOK");
    (!w.is_empty() && Path::new(&w).is_file()).then(|| PathBuf::from(w))
}

pub fn ready() -> bool {
    workbook().is_some()
}

/// A document from the store, in the shape bills are built from.
pub struct OwnedDoc {
    pub id: String,
    pub name: String,
    pub text: String,
    pub table: Table,
}

/// Selected docs -> 进单整理表 (copy of the user's template) + one import file
/// per bill that passes every check. Returns (per-document results, batch info)
/// or an error code.
pub fn export(docs: &[OwnedDoc], path: &Path) -> Result<(Vec<Value>, Value), String> {
    let wbk = workbook().ok_or("dm_workbook_missing")?;
    let lk = Lookups::from_workbook(&wbk);
    let loc = config::get("DYNAMOD_LOCATION");
    let loc = if loc.is_empty() { DEFAULT_LOCATION.to_string() } else { loc };
    let bills: Vec<Bill> = docs
        .iter()
        .map(|d| bill_from_doc(&DocIn { id: &d.id, name: &d.name, text: &d.text, table: &d.table }, &lk, &loc))
        .collect();
    let out = write_workbook(&bills, &wbk, path)?;
    let out_dir = config::get("DYNAMOD_OUT_DIR");
    let results = write_import_files(&bills, Path::new(&out_dir));
    // write_import_files gives one result per bill, in the order of the docs;
    // its doc_id is the bill number (supplier + invoice no.), so pair by position.
    let per_doc: Vec<Value> = docs
        .iter()
        .zip(&results)
        .map(|(d, r)| {
            let ok = r["ok"].as_bool().unwrap_or(false);
            let msg = r["problems"].as_array().map(|p| p.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; ")).unwrap_or_default();
            json!({"doc_id": d.id, "ok": ok, "state": if ok { "made" } else { "check" }, "message": msg, "bill": r["doc_id"]})
        })
        .collect();
    Ok((per_doc, json!({"workbook": out.to_string_lossy(), "out_dir": out_dir, "results": results})))
}

/// Edited 整理表 (saved by Excel) -> import files from 明细 A:E.
pub fn from_workbook(path: &Path) -> Result<Value, String> {
    let (bills, notes) = bills_from_workbook(path)?;
    let out_dir = config::get("DYNAMOD_OUT_DIR");
    let results = write_import_files(&bills, Path::new(&out_dir));
    Ok(json!({"ok": true, "out_dir": out_dir, "results": results, "notes": notes}))
}

#[cfg(test)]
mod tests {
    //! The cases of tests/dynamod_test.py, on the same stand-in 进单整理模板
    //! (no business data needed).
    use super::*;
    use rust_xlsxwriter::Workbook;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("d2x_dm_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&d).unwrap();
        d.join(name)
    }

    fn template() -> PathBuf {
        let path = tmp("模板.xlsx");
        let mut wb = Workbook::new();
        let h = wb.add_worksheet().set_name("表头").unwrap();
        for (c, v) in ["单据ID", "类型", "供应商名称", "Supplier ID", "供应商单号", "日期", "Terms", "小计", "SST", "Rounding", "总额", "明细合计", "差额", "Cent Adj", "状态", "备注"].iter().enumerate() {
            h.write_string(0, c as u16, *v).unwrap();
        }
        h.write_string(1, 0, "EX-1").unwrap();
        h.write_string(1, 1, "Invoice").unwrap();
        h.write_string(1, 2, "EXAMPLE").unwrap();
        h.write_formula(1, 3, r#"=IF(C2="","","X")"#).unwrap();
        h.write_string(1, 4, "1").unwrap();
        h.write_number(1, 7, 1).unwrap();
        h.write_number(1, 10, 1).unwrap();
        h.write_formula(1, 11, r#"=IF(A2="","",SUMIF(明细!$F:$F,A2,明细!$Q:$Q))"#).unwrap();
        h.write_string(1, 14, "例子").unwrap();
        h.write_string(1, 15, "demo").unwrap();
        let d = wb.add_worksheet().set_name("明细").unwrap();
        for (c, v) in ["Supplier ID", "Location ID", "Barcode", "Unit Price", "Quantity", "单据ID", "行号", "货号", "品名", "印刷条码", "手写条码", "系统条码", "单位", "数量", "每单位PCS", "PCS", "行金额", "售价", "标记", "检查"].iter().enumerate() {
            d.write_string(0, c as u16, *v).unwrap();
        }
        d.write_formula(1, 0, r#"=IF(F2="","","S")"#).unwrap();
        d.write_formula(1, 1, r#"=IF(F2="","","HQ")"#).unwrap();
        d.write_string(1, 5, "EX-1").unwrap();
        d.write_number(1, 6, 1).unwrap();
        d.write_string(1, 8, "demo item").unwrap();
        d.write_string(1, 12, "PCS").unwrap();
        d.write_number(1, 13, 1).unwrap();
        d.write_formula(1, 15, r#"=IF(N2="","",N2*IF(O2="",1,O2))"#).unwrap();
        d.write_number(1, 16, 1).unwrap();
        let s = wb.add_worksheet().set_name("供应商").unwrap();
        s.write_string(0, 0, "关键字").unwrap();
        s.write_string(0, 1, "Supplier ID").unwrap();
        for (i, (kw, sid)) in [("SINAR JAYA SDN", "SJS1"), ("SINAR JAYA TRADING", "SJT1"), ("HUA FENG", "HF01")].iter().enumerate() {
            s.write_string(i as u32 + 1, 0, *kw).unwrap();
            s.write_string(i as u32 + 1, 1, *sid).unwrap();
        }
        let b = wb.add_worksheet().set_name("条码对照").unwrap();
        for (c, v) in ["KEY", "Supplier ID", "货号", "单据品名", "系统条码", "系统品名", "每单位PCS", "备注"].iter().enumerate() {
            b.write_string(0, c as u16, *v).unwrap();
        }
        for (i, (sid, code, name, bc, ppu)) in [
            ("SJT1", "45301", "Melon Milk 250ml", "955000000011", 24.0),
            ("HF01", "G47", "扣肉罐头", "955000000022", 24.0),
            ("HF01", "OKD03", "生抽 370ml", "955000000033", 1.0),
            ("CV01", "FISH ROLL", "Fish Roll (5's)", "190011", 5.0),
        ]
        .iter()
        .enumerate()
        {
            let r = i as u32 + 1;
            b.write_string(r, 1, *sid).unwrap();
            b.write_string(r, 2, *code).unwrap();
            b.write_string(r, 3, *name).unwrap();
            b.write_string(r, 4, *bc).unwrap();
            b.write_number(r, 6, *ppu).unwrap();
        }
        wb.save(&path).unwrap();
        path
    }

    fn table(fields: &[(&str, &str)], columns: &[&str], rows: &[&[&str]]) -> Table {
        Table {
            fields: fields.iter().map(|(k, v)| crate::table::Field { key: k.to_string(), value: v.to_string() }).collect(),
            columns: columns.iter().map(|c| c.to_string()).collect(),
            rows: rows.iter().map(|r| r.iter().map(|c| c.to_string()).collect()).collect(),
            ..Default::default()
        }
    }

    fn bill(lk: &Lookups, text: &str, t: &Table) -> Bill {
        bill_from_doc(&DocIn { id: "d1", name: "x.jpg", text, table: t }, lk, DEFAULT_LOCATION)
    }

    fn bills(lk: &Lookups) -> (Bill, Bill, Bill) {
        let b1 = bill(
            lk,
            "SINAR JAYA TRADING (M) SDN BHD\nTAX INVOICE",
            &table(
                &[("Invoice No", "IV 881"), ("Date", "2026-11-12"), ("Terms", "30 DAYS"), ("Sub Total", "160.92"), ("SST", "0.00"), ("Total", "160.92")],
                &["Item Code", "Description", "UOM", "Qty", "FOC", "Unit Price", "Gross Amount", "Nett Amount"],
                &[&["45301", "Melon Milk 250ml", "CTN", "2", "", "40.80", "81.60", "77.52"], &["", "Curry Chicken 145G 9550000000440", "PCS", "24", "2", "3.53", "84.72", "83.40"]],
            ),
        );
        let b2 = bill(
            lk,
            "PERNIAGAAN HUA FENG",
            &table(&[("Invoice No", "T1"), ("Total", "156.00")], &["Code", "Description", "UOM", "Qty", "Amount"], &[&["G47", "扣肉罐头", "CTN", "1", "96.00"], &["OKD03", "生抽 370ml", "CTN", "2", "60.00"]]),
        );
        let b3 = bill(
            lk,
            "SINAR JAYA TRADING",
            &table(
                &[("Invoice No", "F1"), ("Sub Total", "90.00"), ("Total", "90.00")],
                &["Item Code", "Description", "UOM", "Qty", "Amount"],
                &[&["45301", "Melon Milk 250ml", "CTN", "1", "40.80"], &["45301", "Melon Milk 250ml (FOC)", "CTN", "1", "0.00"]],
            ),
        );
        (b1, b2, b3)
    }

    #[test]
    fn lookups_and_bills() {
        let lk = Lookups::from_workbook(&template());
        assert_eq!((lk.suppliers.len(), lk.barcodes.len()), (3, 4), "lookups loaded");
        assert_eq!(lk.supplier("SINAR JAYA TRADING (M) SDN BHD").0, "SJT1", "longest supplier keyword wins");
        assert_eq!(lk.supplier("PERNIAGAANHUAFENG").0, "HF01", "supplier match ignores dropped spaces");
        assert_eq!(lk.supplier("ACME SDN BHD").0, "", "unknown supplier");

        let (b1, b2, b3) = bills(&lk);
        let (l1, l2) = (&b1.lines[0], &b1.lines[1]);
        assert_eq!(b1.doc_id, "SJT1-IV881");
        assert_eq!(b1.date, NaiveDate::from_ymd_opt(2026, 11, 12));
        assert_eq!(l1.amount, Some(77.52), "Nett Amount chosen over gross");
        assert_eq!((l1.ppu, l1.pcs), (Some(24.0), Some(48.0)), "CTN size from barcode table");
        assert_eq!(l1.unit_price, Some(pyround(77.52 / 48.0, 4)));
        assert_eq!(l1.barcode, "955000000011", "system barcode used");
        assert!(l2.barcode == "955000000044" && !l2.name.contains("9556"), "EAN in description: {} / {}", l2.barcode, l2.name);
        assert_eq!(l2.pcs, Some(26.0), "FOC column added to qty");
        assert!(b1.diff == Some(0.0) && b1.ready, "{:?}", b1.problems);
        let cn = bill(&lk, "ACME\nCREDIT NOTE", &table(&[], &["Description", "Qty", "Amount"], &[&["A", "1", "1.00"]]));
        assert_eq!(cn.kind, "CN");

        assert_eq!(b2.lines[0].pcs, Some(24.0), "table size 24 for G47");
        assert!(b2.lines[1].ppu.is_none() && !b2.ready, "CTN with table size 1 -> must fill in");
        assert!(b3.lines.len() == 1 && b3.lines[0].pcs == Some(48.0), "FOC line merged into paid line");
        assert!(b3.diff == Some(49.2) && !b3.ready, "差额 reported");
        assert_eq!(parse_date("03/10/2026"), NaiveDate::from_ymd_opt(2026, 10, 3));
        assert_eq!(parse_date("3-Oct-26"), NaiveDate::from_ymd_opt(2026, 10, 3));
    }

    fn sheet_xml(path: &Path, part: &str) -> String {
        let book = Book::open(path).unwrap();
        String::from_utf8_lossy(book.file(part).unwrap()).into_owned()
    }

    #[test]
    fn import_file() {
        let out = tmp("T.xlsx");
        write_import_file_from(&[("SJT1".into(), "HQ".into(), "0955123".into(), 1.615, 48.0), ("SJT1".into(), "HQ".into(), "34-16-033-0".into(), 2.5, 3.0)], INVOICE_TEMPLATE, &out).unwrap();
        let rows = sheet_rows(&out, "Sheet1").unwrap();
        assert_eq!(data_str(&rows[0][0]), "Supplier ID", "header kept");
        assert_eq!(rows[1][2], Data::String("0955123".into()), "barcode stays text");
        assert_eq!(rows[2][2], Data::String("34-16-033-0".into()));
        assert_eq!((data_num(&rows[1][3]), data_num(&rows[1][4])), (Some(1.615), Some(48.0)), "price/qty numbers");
        let xml = sheet_xml(&out, "xl/worksheets/sheet1.xml");
        assert!(!xml.contains("\"A4\"") && xml.contains(r#"dimension ref="A1:E3""#), "no cells past the data");
        let names = |b: &Book| b.file_names();
        assert_eq!(names(&Book::open(&out).unwrap()), names(&Book::from_bytes(INVOICE_TEMPLATE).unwrap()), "template unchanged otherwise");
    }

    #[test]
    fn work_sheet_round_trip() {
        let tpl = template();
        let lk = Lookups::from_workbook(&tpl);
        let (b1, b2, _) = bills(&lk);
        let opp = tmp("opp");
        let res = write_import_files(&[b1.clone(), b2.clone()], &opp);
        assert!(res[0]["ok"] == true && res[1]["ok"] == false && std::fs::read_dir(&opp).unwrap().count() == 1, "only ready bills get a file: {res:?}");

        let zl = tmp("整理.xlsx");
        write_workbook(&[b1, b2], &tpl, &zl).unwrap();
        let mut book = Book::open(&zl).unwrap();
        let h = book.sheet("表头").unwrap();
        let d = book.sheet("明细").unwrap();
        assert_eq!(book.ws_ref(h).get("A2"), CellVal::Str("SJT1-IV881".into()), "example bill removed");
        assert!(matches!(book.ws_ref(h).get("D2"), CellVal::Formula(_)), "header formulas kept");
        assert!(matches!(book.ws_ref(h).get("L3"), CellVal::Formula(f) if f.contains("A3")), "formulas copied to new rows");
        assert_eq!(book.ws_ref(d).get("F2"), CellVal::Str("SJT1-IV881".into()));
        assert_eq!(book.ws_ref(d).get("Q2"), CellVal::Num(77.52));
        assert_eq!(book.ws_ref(d).get("O2"), CellVal::Num(24.0));
        assert!(matches!(book.ws_ref(d).get("P4"), CellVal::Formula(f) if f.contains("N4")), "detail formulas kept/extended");
        assert!(book.ws_ref(d).get("S5").text().contains("PCS"), "problem flagged in 标记");
        assert_eq!(book.ws_ref(d).get("O5"), CellVal::Empty, "unknown CTN size left blank");
        let styles = String::from_utf8_lossy(book.file("xl/styles.xml").unwrap()).into_owned();
        assert!(styles.contains("FFFFF2CC"), "yellow fill added");
        let wbx = String::from_utf8_lossy(book.file("xl/workbook.xml").unwrap()).into_owned();
        assert!(wbx.contains("fullCalcOnLoad=\"1\""), "recalculates on open");

        // reading back: formulas never calculated -> refuse with a note
        let (bs, notes) = bills_from_workbook(&zl).unwrap();
        assert!(!notes.is_empty() && !bs.iter().any(|b| b.ready), "uncalculated work sheet -> note, no files");
    }

    #[test]
    fn read_back_calculated() {
        let path = tmp("calc.xlsx");
        let mut wb = Workbook::new();
        let h = wb.add_worksheet().set_name("表头").unwrap();
        h.write_string(0, 0, "单据ID").unwrap();
        for (r, (id, t, status)) in [("SJT1-9", "CN", "OK"), ("HF01-9", "Invoice", "")].iter().enumerate() {
            let r = r as u32 + 1;
            h.write_string(r, 0, *id).unwrap();
            h.write_string(r, 1, *t).unwrap();
            h.write_number(r, 12, 0).unwrap();
            h.write_number(r, 13, 0).unwrap();
            h.write_string(r, 14, *status).unwrap();
        }
        let d = wb.add_worksheet().set_name("明细").unwrap();
        for c in 0..20 {
            d.write_string(0, c, "h").unwrap();
        }
        d.write_string(1, 0, "SJT1").unwrap();
        d.write_string(1, 1, "HQ").unwrap();
        d.write_number(1, 2, 955000000044.0).unwrap();
        d.write_number(1, 3, 3.2585).unwrap();
        d.write_number(1, 4, 26).unwrap();
        d.write_string(1, 5, "SJT1-9").unwrap();
        d.write_number(1, 6, 1).unwrap();
        d.write_string(1, 12, "PCS").unwrap();
        d.write_number(1, 13, 26).unwrap();
        d.write_string(1, 19, "OK").unwrap();
        d.write_string(2, 0, "HF01").unwrap();
        d.write_string(2, 1, "HQ").unwrap();
        d.write_string(2, 2, "955000000033").unwrap();
        d.write_number(2, 3, 30).unwrap();
        d.write_number(2, 4, 2).unwrap();
        d.write_string(2, 5, "HF01-9").unwrap();
        d.write_number(2, 6, 1).unwrap();
        d.write_string(2, 12, "CTN").unwrap();
        d.write_number(2, 13, 2).unwrap();
        d.write_string(2, 19, "OK").unwrap();
        wb.save(&path).unwrap();
        let (bs, _) = bills_from_workbook(&path).unwrap();
        let by: HashMap<String, Bill> = bs.into_iter().map(|b| (b.doc_id.clone(), b)).collect();
        assert_eq!(by["SJT1-9"].rows.as_ref().unwrap()[0].2, "955000000044", "numeric barcode read back as text digits");
        assert!(by["SJT1-9"].kind == "CN" && by["SJT1-9"].ready, "CN type from 表头: {:?}", by["SJT1-9"].problems);
        assert!(!by["HF01-9"].ready, "CTN with blank size blocked even if 检查 says OK");
    }
}

/// Cross-check against the Python build (run by hand):
///   D2X_DM_TPL=<template.xlsx> D2X_DM_OUT=<out.xlsx> cargo test --release --features pro -- --ignored cross_check
#[cfg(test)]
mod cross_check {
    use super::*;

    #[test]
    #[ignore]
    fn cross_check() {
        let (Ok(tpl), Ok(out)) = (std::env::var("D2X_DM_TPL"), std::env::var("D2X_DM_OUT")) else { return };
        let lk = Lookups::from_workbook(Path::new(&tpl));
        let docs: Vec<(String, Table)> = serde_json::from_str(&std::fs::read_to_string(format!("{out}.json")).unwrap())
            .map(|v: Vec<(String, Value)>| v.into_iter().map(|(t, tab)| (t, crate::table::normalize(&tab))).collect())
            .unwrap();
        let bills: Vec<Bill> = docs.iter().map(|(text, t)| bill_from_doc(&DocIn { id: "d1", name: "x.jpg", text, table: t }, &lk, DEFAULT_LOCATION)).collect();
        write_workbook(&bills, Path::new(&tpl), Path::new(&out)).unwrap();
    }
}
