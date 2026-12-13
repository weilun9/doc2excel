//! Supplier product catalogs built into the Pro edition: barcodes for
//! suppliers whose documents print only a short product name (no item code,
//! no barcode), e.g. Mighty Bakery's "#MW 1PC S/TUNA".
//!
//! A catalog is a tab-separated file in assets/catalog/ (one row per product:
//! barcode, DynaMod description, name as printed on the supplier's document,
//! category, cost, retail, SST, note) with a `# supplier: A | B` line naming
//! the words that identify the supplier in a document.
//!
//! Matching a document line's product name:
//!   * exact   - same as the printed name in the catalog, or as the DynaMod
//!               description (after expanding abbreviations);
//!   * similar - otherwise the closest product by words (abbreviations
//!               expanded: C/R = CREAM ROLL, S/BERRY = STRAWBERRY, MUF =
//!               MUFFIN ...), the line's unit price against the catalog cost
//!               breaking ties. Similar matches are flagged for checking and
//!               never go into a DynaMod import file unchecked.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::SystemTime;

use regex::Regex;

use crate::dynamod;
use crate::table::Table;

const FILES: &[(&str, &str)] = &[("Mighty Bakery", include_str!("../../assets/catalog/mighty_bakery.tsv"))];

#[derive(Clone, Debug)]
pub struct Product {
    pub barcode: String,
    /// DynaMod Stock ID (the barcode itself, an internal code such as
    /// 12-08-015-0, or empty when the item is not in DynaMod)
    pub stock_id: String,
    pub desc: String,
    /// name as printed on the supplier's documents
    #[allow(dead_code)]
    pub alias: String,
    pub cost: Option<f64>,
    pub note: String,
    /// the printed name is marked "?" (not certain)
    alias_unsure: bool,
    norm_alias: String,
    norm_desc: String,
    /// letters and digits only, weights dropped: survives words run together
    /// by OCR ("#MWC/R COOKIES") and "55G" missing on the document
    compact_alias: String,
    compact_desc: String,
    words: Vec<(String, f64)>,
}

impl Product {
    fn new(barcode: String, stock_id: String, desc: String, alias: String, cost: Option<f64>, note: String) -> Product {
        let norm_desc = normalize(&desc);
        Product {
            alias_unsure: alias.trim_end().ends_with('?'),
            norm_alias: normalize(&alias),
            compact_alias: compact(&alias),
            compact_desc: compact(&desc),
            words: weighted(&norm_desc),
            norm_desc,
            stock_id,
            cost,
            note,
            barcode,
            desc,
            alias,
        }
    }

    /// The DynaMod Stock ID of this barcode: from the user's DynaMod stock
    /// export when one is set (always current), else the built-in table.
    pub fn dynamod_id(&self) -> Option<String> {
        match stock() {
            Some(s) => s.barcodes.get(&self.barcode).map(|(id, _)| id.clone()),
            None => Some(self.stock_id.clone()).filter(|id| !id.is_empty()),
        }
    }

    /// In the DynaMod stock list (a bill line for it can be imported).
    pub fn in_dynamod(&self) -> bool {
        self.dynamod_id().is_some()
    }
}

/// "#MW C/R B/SUGAR" -> "MWCRBSUGAR"; weights (55G, 280GM) dropped.
/// `short` (2+ words) is the start of `long`, word by word; its last word
/// may be cut ("PEANUT BUTTER WI" starts "PEANUT BUTTER WITH CHOCOLATE").
fn starts_like(short: &str, long: &str) -> bool {
    let a: Vec<&str> = short.split(' ').filter(|w| !w.is_empty()).collect();
    let b: Vec<&str> = long.split(' ').filter(|w| !w.is_empty()).collect();
    if a.len() < 2 || a.len() >= b.len() {
        return false;
    }
    let last = a.len() - 1;
    a.iter().zip(&b).enumerate().all(|(i, (x, y))| x == y || (i == last && x.len() >= 2 && y.starts_with(x)))
}

fn compact(s: &str) -> String {
    static WEIGHT: LazyLock<Regex> = LazyLock::new(|| rx(r"\b\d+\s*(GM|GMS|GRAM|G)\b"));
    WEIGHT.replace_all(&s.to_uppercase(), "").chars().filter(char::is_ascii_alphanumeric).collect()
}

/// Edit distance (insert / delete / replace one letter).
fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            cur.push((prev[j] + usize::from(ca != cb)).min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

/// 0..1 likeness of two compact names: 1 - edits / longer length. Short
/// names need nearly all letters right to count.
fn letter_similarity(a: &str, b: &str) -> f64 {
    let n = a.chars().count().max(b.chars().count());
    if n < 6 || a.is_empty() || b.is_empty() {
        return 0.0;
    }
    1.0 - edit_distance(a, b) as f64 / n as f64
}

pub struct Catalog {
    pub name: String,
    keywords: Vec<String>,
    pub products: Vec<Product>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Exact,
    Similar,
}

#[derive(Clone, Debug)]
pub struct Match<'a> {
    pub product: &'a Product,
    pub kind: Kind,
    /// 0..1 word similarity (1 for exact)
    pub score: f64,
    /// the runner-up when it was nearly as close
    pub also: Option<&'a Product>,
}

fn rx(p: &str) -> Regex {
    Regex::new(p).unwrap()
}

/// Abbreviations on supplier documents and in DynaMod descriptions.
static SLASH: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        (r"\bC/R\b", "CREAM ROLL"),
        (r"\bS/BERRY\b", "STRAWBERRY"),
        (r"\bC/BERRY\b", "CRANBERRY"),
        (r"\bB/SUGAR\b", "BUTTER SUGAR"),
        (r"\bS/CORN\b", "SWEET CORN"),
        (r"\bC/CAKE\b", "CUP CAKE"),
        (r"\bB/PEPPER\b", "BLACK PEPPER"),
        (r"\bS/TUNA\b", "SPICY TUNA"),
        (r"\bS/CHICKEN\b", "SPICY CHICKEN"),
        (r"\bS/EGG\b", "SALTED EGG"),
        (r"\bC/MEL\b", "CARAMEL"),
        (r"\bC/CNUT\b", "COCONUT"),
        (r"\bC/CHIPS\b", "CHOCOLATE CHIPS"),
        (r"\bM/LOAF\b", "MINI LOAF"),
        (r"\bG/MELAKA\b", "GULA MELAKA"),
        (r"\bBN/", "BANANA "),
    ]
    .into_iter()
    .map(|(p, r)| (rx(p), r))
    .collect()
});

static WORDS: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
    HashMap::from([
        ("CHOCO", "CHOCOLATE"),
        ("CHO", "CHOCOLATE"),
        ("MUF", "MUFFIN"),
        ("MUFFINS", "MUFFIN"),
        ("CHIC", "CHICKEN"),
        ("PDN", "PANDAN"),
        ("CNUT", "COCONUT"),
        ("KELAPA", "COCONUT"),
        ("MTCHA", "MATCHA"),
        ("MCHA", "MATCHA"),
        ("ORGE", "ORANGE"),
        ("VNLA", "VANILLA"),
        ("SW", "SANDWICH"),
        ("BUNS", "BUN"),
        ("ROLLS", "ROLL"),
        ("BBQ", "BARBEQUE"),
        ("WHOLMEMEAL", "WHOLEMEAL"),
        ("BUTTERSCOTH", "BUTTERSCOTCH"),
        ("CUPCAKE", "CUP CAKE"),
        ("BTTR", "BUTTER"),
        ("BTR", "BUTTER"),
        ("W", "WITH"),
    ])
});

/// Brand and filler words that say nothing about which product it is.
const STOP: &[&str] = &["MW", "MIGHTY", "WHITE", "THE", "AND", "OF", "PROMO", "PACK", "LIMITED", "EDITION", "SINGLE"];

/// Upper case, abbreviations expanded, counts and weights in one spelling
/// ("6PS" "6 PCS" -> 6PCS, "50GM" -> 50G), brand words dropped.
pub fn normalize(s: &str) -> String {
    static LEAD: LazyLock<Regex> = LazyLock::new(|| rx(r"^[\s#*]+|[\s?]+$"));
    static COUNT: LazyLock<Regex> = LazyLock::new(|| rx(r"\b(\d+)\s*(PCS|PC|PS|P)\b"));
    static WEIGHT: LazyLock<Regex> = LazyLock::new(|| rx(r"\b(\d+)\s*(GM|GMS|GRAM|G)\b"));
    static SPLIT: LazyLock<Regex> = LazyLock::new(|| rx(r"[^A-Z0-9]+"));
    let mut t = LEAD.replace_all(&s.to_uppercase(), "").to_string();
    t = t.replace('&', " AND ");
    for (re, to) in SLASH.iter() {
        t = re.replace_all(&t, *to).to_string();
    }
    t = COUNT.replace_all(&t, "${1}PCS").to_string();
    t = WEIGHT.replace_all(&t, "${1}G").to_string();
    let mut out: Vec<String> = vec![];
    for w in SPLIT.split(&t).filter(|w| !w.is_empty()) {
        let w = WORDS.get(w).copied().unwrap_or(w);
        for part in w.split(' ') {
            if !STOP.contains(&part) {
                out.push(part.to_string());
            }
        }
    }
    out.join(" ")
}

/// Words with weights: a pack count (6PCS) is a different product (a single
/// bun is not a 6-pack), so it counts like a word; weights (280G) and bare
/// numbers say little.
fn weighted(norm: &str) -> Vec<(String, f64)> {
    static SIZE: LazyLock<Regex> = LazyLock::new(|| rx(r"^\d+(PCS|G)$"));
    let mut seen = vec![];
    for w in norm.split(' ').filter(|w| !w.is_empty()) {
        if seen.iter().any(|(s, _): &(String, f64)| s == w) {
            continue;
        }
        let weight = if SIZE.is_match(w) {
            if w.ends_with("PCS") { 1.0 } else { 0.25 }
        } else if w.chars().all(|c| c.is_ascii_digit()) {
            0.25
        } else {
            1.0
        };
        seen.push((w.to_string(), weight));
    }
    seen
}

/// Weighted Dice coefficient of two word sets.
fn similarity(a: &[(String, f64)], b: &[(String, f64)]) -> f64 {
    let total: f64 = a.iter().map(|x| x.1).sum::<f64>() + b.iter().map(|x| x.1).sum::<f64>();
    if total == 0.0 {
        return 0.0;
    }
    let common: f64 = a.iter().filter(|(w, _)| b.iter().any(|(v, _)| v == w)).map(|x| x.1).sum();
    2.0 * common / total
}

fn parse(name: &str, text: &str) -> Catalog {
    let mut keywords = vec![];
    let mut products = vec![];
    let mut header: Vec<String> = vec![];
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix('#') {
            if let Some(list) = rest.trim().strip_prefix("supplier:") {
                keywords = list.split('|').map(|k| dynamod::norm_key(k).replace(' ', "")).filter(|k| !k.is_empty()).collect();
            }
            continue;
        }
        let c: Vec<&str> = line.split('\t').map(str::trim).collect();
        if header.is_empty() {
            header = c.iter().map(|h| h.to_lowercase()).collect(); // columns by name
            continue;
        }
        let get = |name: &str| {
            header.iter().position(|h| h.starts_with(name)).and_then(|i| c.get(i)).copied().unwrap_or("").to_string()
        };
        let barcode = get("barcode");
        if !(12..=13).contains(&barcode.len()) || !barcode.chars().all(|ch| ch.is_ascii_digit()) {
            continue; // e.g. an 11-digit code in the supplier's own list
        }
        let (desc, alias) = (get("dynamod description"), get("name on"));
        products.push(Product::new(barcode, get("stock id"), desc, alias, get("cost").parse().ok(), get("note")));
    }
    Catalog { name: name.to_string(), keywords, products }
}

static CATALOGS: LazyLock<Vec<Arc<Catalog>>> = LazyLock::new(|| FILES.iter().map(|(n, t)| Arc::new(parse(n, t))).collect());

/// The catalog of the supplier named in a document's text, if there is one:
/// a built-in catalog first (it knows the names printed on the supplier's
/// documents), else the supplier's items in the user's DynaMod stock export.
pub fn for_text(text: &str) -> Option<Sources> {
    let up = dynamod::norm_key(text).replace(' ', "");
    let letters = alnum(text);
    let hit = |c: &&Arc<Catalog>| c.keywords.iter().any(|k| up.contains(k.as_str()) || letters.contains(k.as_str()));
    let stock = stock();
    let mut supplier: Vec<Arc<Catalog>> = CATALOGS.iter().find(hit).cloned().into_iter().collect();
    if let Some(g) = stock.as_ref().and_then(|s| s.suppliers.iter().find(hit).cloned()) {
        supplier.push(g);
    }
    if supplier.is_empty() {
        return None;
    }
    Some(Sources { supplier, everything: stock.map(|s| s.everything.clone()) })
}

/// A line that matched nothing lists up to this many DynaMod products that
/// are at least this alike (a match needs 0.55): suggestions only, the
/// barcode is not filled in.
const SUGGEST_COUNT: usize = 3;
const SUGGEST_MIN: f64 = 0.3;

/// Where a supplier's product names are looked up, in order: the supplier's
/// own products (built-in table, then its Group in the DynaMod export), then
/// every product in the DynaMod export - a product the supplier's list misses.
pub struct Sources {
    pub supplier: Vec<Arc<Catalog>>,
    pub everything: Option<Arc<Catalog>>,
}

#[derive(Clone, Debug)]
pub struct Hit<'a> {
    pub m: Match<'a>,
    /// found among all DynaMod products, not the supplier's
    pub elsewhere: bool,
}

impl Sources {
    pub fn name(&self) -> &str {
        &self.supplier[0].name
    }

    /// For a line that matched nothing: the closest products in all of
    /// DynaMod (else the supplier's list), to pick from by hand.
    pub fn suggest(&self, name: &str, unit_price: Option<f64>) -> Vec<(f64, &Product)> {
        let list: Vec<&Arc<Catalog>> = self.everything.iter().chain(&self.supplier).collect();
        let mut out: Vec<(f64, &Product)> = vec![];
        for c in list {
            for (s, p) in c.nearest(name, unit_price, SUGGEST_COUNT, SUGGEST_MIN) {
                if !out.iter().any(|(_, q)| q.barcode == p.barcode) {
                    out.push((s, p));
                }
            }
        }
        out.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
        out.truncate(SUGGEST_COUNT);
        out
    }

    pub fn lookup(&self, name: &str, unit_price: Option<f64>) -> Option<Hit<'_>> {
        let mut best: Option<Match> = None;
        for c in &self.supplier {
            if let Some(m) = c.lookup(name, unit_price) {
                if m.kind == Kind::Exact {
                    return Some(Hit { m, elsewhere: false });
                }
                if best.as_ref().is_none_or(|b| m.score > b.score) {
                    best = Some(m);
                }
            }
        }
        // the rest of DynaMod: taken only when clearly closer than the supplier's best
        if let Some(m) = self.everything.as_ref().and_then(|all| all.lookup(name, unit_price)) {
            let same = best.as_ref().is_some_and(|b| b.product.barcode == m.product.barcode);
            let closer = best.as_ref().is_none_or(|b| m.kind == Kind::Exact || m.score > b.score + 0.05);
            if !same && closer {
                let also = best.as_ref().map(|b| b.product).or(m.also);
                return Some(Hit { m: Match { also, ..m }, elsewhere: true });
            }
        }
        best.map(|m| Hit { m, elsewhere: false })
    }
}

// ---------------------------------------------------------------------------
// The user's DynaMod stock export
//
// DynaMod keeps its stock in a SQL Server that only its own server PC can
// reach, so the barcodes come from an Excel export of Stock Maintenance (or
// the multi-barcode list), whose path is the DYNAMOD_STOCK_FILE setting.
// Columns are found by their header names; the file is read again whenever
// it changes, so exporting to the same file again is all an update takes.

pub struct StockList {
    /// barcode -> (Stock ID, description)
    pub barcodes: HashMap<String, (String, String)>,
    /// distinct Stock IDs
    pub items: usize,
    /// one catalog per supplier, when the export has a supplier column
    pub suppliers: Vec<Arc<Catalog>>,
    /// every product with a description
    pub everything: Arc<Catalog>,
}

/// A barcode as DynaMod and scanners use it: 8 to 14 digits.
fn barcode_of(s: &str) -> Option<String> {
    let s = s.trim();
    (s.len() >= 8 && s.len() <= 14 && s.chars().all(|c| c.is_ascii_digit())).then(|| s.to_string())
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Col {
    Barcode,
    StockId,
    Desc,
    Cost,
    Supplier,
    /// DynaMod's stock Group: set up as one group per supplier
    Group,
}

/// What a header cell names (None: a column we do not use).
fn column_kind(header: &str) -> Option<Col> {
    let h: String = header.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect();
    let h = h.split_whitespace().collect::<Vec<_>>().join(" ");
    let has = |w: &str| h.contains(w);
    if h == "group description" || h == "group desc" || h == "group name" {
        Some(Col::Group)
    } else if has("barcode") || has("bar code") || h == "upc" || h == "ean" {
        Some(Col::Barcode)
    } else if has("supplier") || has("creditor") || has("vendor") {
        Some(Col::Supplier)
    } else if ["stock id", "stockid", "stock code", "stock no", "item code", "item no", "code", "stock"].contains(&h.as_str()) {
        Some(Col::StockId)
    } else if h.starts_with("desc") || ["stock name", "item name", "product name", "name", "stock description"].contains(&h.as_str()) {
        Some(Col::Desc)
    } else if ["cost", "unit cost", "std cost", "standard cost", "last cost", "cost price", "purchase price", "average cost"].contains(&h.as_str()) {
        Some(Col::Cost)
    } else {
        None
    }
}

/// Letters and digits only, upper case: "QIN LONG (M) SDN. BHD." -> "QINLONGMSDNBHD".
fn alnum(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_uppercase).collect()
}

/// Words that identify a supplier in a document: its name without the
/// company-type words, letters and digits only ("QIN LONG (M) SDN.BHD." and
/// "SOUTHERN LOT STATIONERY (M) S/B" -> "QINLONG", "SOUTHERNLOTSTATIONERY").
fn supplier_key(name: &str) -> Option<String> {
    const LEGAL: &[&str] = &["SDN", "BHD", "SB", "PLT", "LTD", "LIMITED", "CO", "BERHAD", "SENDIRIAN", "ENTERPRISE", "ENT"];
    let spaced: String = name.to_uppercase().chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect();
    // single letters: the M of "(M)", the S and B of "S/B"
    let key: String = spaced.split_whitespace().filter(|w| w.chars().count() > 1 && !LEGAL.contains(w)).collect();
    (key.chars().count() >= 6).then_some(key)
}

/// The text of a CSV file as DynaMod or Excel writes it: UTF-8 (with or
/// without BOM), UTF-16 with BOM, else the Windows code page (GBK when the
/// Chinese descriptions decode cleanly as GBK, else Western).
fn csv_text(bytes: &[u8]) -> String {
    if let Some((enc, bom)) = encoding_rs::Encoding::for_bom(bytes) {
        return enc.decode_without_bom_handling(&bytes[bom..]).0.into_owned();
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    if let Some(s) = encoding_rs::GBK.decode_without_bom_handling_and_without_replacement(bytes) {
        return s.into_owned();
    }
    encoding_rs::WINDOWS_1252.decode_without_bom_handling(bytes).0.into_owned()
}

/// Rows of a CSV text: separator found from the first lines (comma,
/// semicolon or tab), "quoted, fields" and "" inside quotes handled, and
/// Excel's ="0123" (text kept as text) unwrapped.
fn csv_rows(text: &str) -> Vec<Vec<String>> {
    let head: String = text.lines().take(30).collect::<Vec<_>>().join("\n");
    let sep = [',', ';', '\t'].into_iter().max_by_key(|c| head.matches(*c).count()).unwrap_or(',');
    let unwrap = |f: String| {
        let t = f.trim();
        let t = t.strip_prefix("=\"").and_then(|x| x.strip_suffix('"')).unwrap_or(t);
        t.to_string()
    };
    let (mut rows, mut row, mut field) = (vec![], vec![], String::new());
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
        } else if c == '"' && field.trim().is_empty() {
            field.clear();
            quoted = true;
        } else if c == sep {
            row.push(unwrap(std::mem::take(&mut field)));
        } else if c == '\n' || c == '\r' {
            if c == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            row.push(unwrap(std::mem::take(&mut field)));
            rows.push(std::mem::take(&mut row));
        } else {
            field.push(c);
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(unwrap(field));
        rows.push(row);
    }
    rows
}

/// The sheets of a stock export as rows of cell text.
fn stock_sheets(path: &Path) -> Result<Vec<Vec<Vec<String>>>, String> {
    use calamine::{Data, Reader};
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if ext == "csv" || ext == "txt" {
        let bytes = std::fs::read(path).map_err(|e| format!("cannot open: {e}"))?;
        return Ok(vec![csv_rows(&csv_text(&bytes))]);
    }
    let cell = |d: &Data| match d {
        // Excel keeps a barcode typed into a number cell as a float
        Data::Float(f) if f.fract() == 0.0 && f.abs() < 1e15 => format!("{f:.0}"),
        Data::Int(i) => i.to_string(),
        Data::Empty => String::new(),
        other => other.to_string().trim().to_string(),
    };
    let mut wb = calamine::open_workbook_auto(path).map_err(|e| format!("cannot open: {e}"))?;
    let mut out = vec![];
    for sheet in wb.sheet_names() {
        if let Ok(range) = wb.worksheet_range(&sheet) {
            out.push(range.rows().map(|r| r.iter().map(cell).collect()).collect());
        }
    }
    Ok(out)
}

/// Read a DynaMod stock export (.xlsx / .xls / .csv): every sheet, header
/// row found by name in its first 30 rows.
pub fn read_stock(path: &Path) -> Result<StockList, String> {
    let sheets = stock_sheets(path)?;
    let mut barcodes: HashMap<String, (String, String)> = HashMap::new();
    let mut ids = std::collections::HashSet::new();
    let mut by_supplier: Vec<(String, Vec<Product>)> = vec![];
    let mut all: Vec<Product> = vec![];
    let mut found_header = false;
    for rows in &sheets {
        let Some((head_at, cols)) = rows.iter().take(30).enumerate().find_map(|(i, r)| {
            let cols: Vec<Option<Col>> = r.iter().map(|h| column_kind(h)).collect();
            let has = |k| cols.contains(&Some(k));
            (has(Col::Barcode) || (has(Col::StockId) && has(Col::Desc))).then_some((i, cols))
        }) else {
            continue;
        };
        found_header = true;
        let first = |k: Col| cols.iter().position(|c| *c == Some(k));
        let bc_cols: Vec<usize> = cols.iter().enumerate().filter(|(_, c)| **c == Some(Col::Barcode)).map(|(i, _)| i).collect();
        let (id_col, desc_col, cost_col, sup_col) = (first(Col::StockId), first(Col::Desc), first(Col::Cost), first(Col::Supplier).or(first(Col::Group)));
        let at = |r: &Vec<String>, c: Option<usize>| c.and_then(|c| r.get(c)).cloned().unwrap_or_default();
        // a multi-barcode list repeats a stock's description only on its first row
        let (mut last_id, mut last_desc) = (String::new(), String::new());
        for r in rows.iter().skip(head_at + 1) {
            let mut id = at(r, id_col).trim().to_string();
            let mut desc = at(r, desc_col).trim().to_string();
            if id.is_empty() && desc.is_empty() {
                id = last_id.clone();
                desc = last_desc.clone();
            } else if desc.is_empty() && id == last_id {
                desc = last_desc.clone();
            }
            let mut codes: Vec<String> = bc_cols.iter().filter_map(|&c| r.get(c)).filter_map(|v| barcode_of(v)).collect();
            // DynaMod often uses the barcode itself as the Stock ID
            if let Some(b) = barcode_of(&id) {
                codes.push(b);
            }
            if id.is_empty() {
                id = codes.first().cloned().unwrap_or_default();
            }
            if id.is_empty() || codes.is_empty() {
                continue;
            }
            ids.insert(id.clone());
            let cost = at(r, cost_col).replace(',', "").trim().parse().ok();
            let supplier = at(r, sup_col);
            for b in codes {
                if !barcodes.contains_key(&b) && !desc.is_empty() {
                    all.push(Product::new(b.clone(), id.clone(), desc.clone(), String::new(), cost, String::new()));
                }
                barcodes.entry(b.clone()).or_insert_with(|| (id.clone(), desc.clone()));
                if !supplier.trim().is_empty() && !desc.is_empty() {
                    let s = supplier.trim().to_string();
                    let i = match by_supplier.iter().position(|(n, _)| *n == s) {
                        Some(i) => i,
                        None => {
                            by_supplier.push((s, vec![]));
                            by_supplier.len() - 1
                        }
                    };
                    if !by_supplier[i].1.iter().any(|p| p.barcode == b) {
                        by_supplier[i].1.push(Product::new(b, id.clone(), desc.clone(), String::new(), cost, String::new()));
                    }
                }
            }
            last_id = id;
            last_desc = desc;
        }
    }
    if !found_header {
        return Err("no Barcode / Stock ID column".into());
    }
    if barcodes.is_empty() {
        return Err("no barcodes in the file".into());
    }
    let suppliers = by_supplier
        .into_iter()
        .filter_map(|(name, products)| {
            let key = supplier_key(&name)?;
            Some(Arc::new(Catalog { name: format!("DynaMod {name}"), keywords: vec![key], products }))
        })
        .collect();
    let everything = Arc::new(Catalog { name: "DynaMod".into(), keywords: vec![], products: all });
    Ok(StockList { items: ids.len(), barcodes, suppliers, everything })
}

struct Loaded {
    path: PathBuf,
    modified: Option<SystemTime>,
    result: Result<Arc<StockList>, String>,
}

static STOCK: Mutex<Option<Loaded>> = Mutex::new(None);

#[cfg(test)]
thread_local! {
    static TEST_STOCK: std::cell::RefCell<Option<Arc<StockList>>> = const { std::cell::RefCell::new(None) };
}

/// The setting's file, read again when it changed: (path, result).
fn stock_state() -> Option<(PathBuf, Result<Arc<StockList>, String>)> {
    let path = crate::config::get("DYNAMOD_STOCK_FILE");
    if path.trim().is_empty() {
        return None;
    }
    let path = PathBuf::from(path.trim());
    let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    let mut g = STOCK.lock().unwrap();
    let fresh = g.as_ref().is_some_and(|l| l.path == path && l.modified == modified && modified.is_some());
    if !fresh {
        let result = if modified.is_none() { Err("file not found".to_string()) } else { read_stock(&path).map(Arc::new) };
        *g = Some(Loaded { path: path.clone(), modified, result });
    }
    g.as_ref().map(|l| (l.path.clone(), l.result.clone()))
}

/// The user's DynaMod stock list, when it is set and readable.
pub fn stock() -> Option<Arc<StockList>> {
    #[cfg(test)]
    {
        return TEST_STOCK.with(|t| t.borrow().clone());
    }
    #[allow(unreachable_code)]
    stock_state().and_then(|(_, r)| r.ok())
}

/// For Settings: what was read from the DynaMod stock export.
pub fn stock_status() -> serde_json::Value {
    use serde_json::json;
    let mut v = match stock_state() {
        None => json!({"set": false}),
        Some((path, Ok(s))) => json!({
            "set": true, "ok": true, "path": path.to_string_lossy(),
            "items": s.items, "barcodes": s.barcodes.len(), "suppliers": s.suppliers.len(),
        }),
        Some((path, Err(e))) => json!({"set": true, "ok": false, "path": path.to_string_lossy(), "error": e}),
    };
    v["learned"] = json!(learned_count());
    v
}

impl Catalog {
    /// Best catalog product for a product name as printed on the document.
    /// `unit_price`: the line's unit price, compared with the catalog cost.
    pub fn lookup(&self, name: &str, unit_price: Option<f64>) -> Option<Match<'_>> {
        let n = normalize(name);
        let c = compact(name);
        if n.is_empty() || c.is_empty() {
            return None;
        }
        // exact: the printed name or the DynaMod description, word for word or
        // letter for letter (spaces, symbols and weights ignored)
        let same_alias = |p: &&Product| !p.compact_alias.is_empty() && (p.norm_alias == n || p.compact_alias == c);
        if let Some(p) = self.products.iter().find(same_alias) {
            let kind = if p.alias_unsure { Kind::Similar } else { Kind::Exact };
            return Some(Match { product: p, kind, score: 1.0, also: None });
        }
        if let Some(p) = self.products.iter().find(|p| p.norm_desc == n || p.compact_desc == c) {
            return Some(Match { product: p, kind: Kind::Exact, score: 1.0, also: None });
        }
        let scored = self.scored(&n, &c, unit_price);
        let (best, p) = *scored.first()?;
        if best < 0.55 {
            return None;
        }
        let also = scored.get(1).filter(|(s, _)| best - s < 0.08).map(|(_, q)| *q);
        Some(Match { product: p, kind: Kind::Similar, score: best.min(1.0), also })
    }

    /// The closest products below the bar for a match: suggestions for a
    /// line that matched nothing (best first, at least `min` alike).
    pub fn nearest(&self, name: &str, unit_price: Option<f64>, k: usize, min: f64) -> Vec<(f64, &Product)> {
        let (n, c) = (normalize(name), compact(name));
        if n.is_empty() || c.is_empty() {
            return vec![];
        }
        self.scored(&n, &c, unit_price).into_iter().filter(|(s, _)| *s >= min).take(k).collect()
    }

    /// Every product worth comparing, with its likeness to the name, best first.
    fn scored(&self, n: &str, c: &str, unit_price: Option<f64>) -> Vec<(f64, &Product)> {
        let words = weighted(n);
        // a whole DynaMod stock list (thousands of products): only products
        // sharing a word, or four letters in a row (a word OCR misread), with
        // the name are worth comparing letter by letter
        let big = self.products.len() > 2000;
        let grams: Vec<&str> = (0..c.len().saturating_sub(3)).filter_map(|i| c.get(i..i + 4)).collect();
        let worth = |p: &Product| {
            p.words.iter().any(|(w, _)| w.len() >= 3 && words.iter().any(|(q, _)| q == w))
                || grams.iter().any(|g| p.compact_desc.contains(g) || p.compact_alias.contains(g))
        };
        let mut scored: Vec<(f64, &Product)> = self
            .products
            .iter()
            .filter(|p| !big || worth(p))
            .map(|p| {
                let by_words = similarity(&words, &p.words).max(if p.norm_alias.is_empty() {
                    0.0
                } else {
                    similarity(&words, &weighted(&p.norm_alias))
                });
                // a misread or missing letter ("#WC/RS/BERRY" for "#MW C/R S/BERRY")
                let by_letters = letter_similarity(c, &p.compact_alias).max(letter_similarity(c, &p.compact_desc));
                // a name cut short on the receipt ("PEANUT BTTR W/" for
                // "PEANUT BUTTER WITH CHOCOLATE STRIPES 200GM")
                let by_start = if starts_like(n, &p.norm_desc) || starts_like(n, &p.norm_alias) { 0.9 } else { 0.0 };
                let mut s = by_words.max(by_letters).max(by_start);
                if let (Some(u), Some(c)) = (unit_price, p.cost) {
                    if (u - c).abs() < 0.015 {
                        s += 0.1; // same price as the catalog cost: very likely this one
                    }
                }
                (s, p)
            })
            .collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
        scored
    }
}

/// The text shown in a table's "Match" column for a line.
/// `near`: the closest DynaMod products for a line that matched nothing
/// (Sources::suggest).
pub fn describe(hit: &Option<Hit>, src: &Sources, near: &[(f64, &Product)]) -> String {
    match hit {
        None => {
            let searched = if src.everything.is_some() {
                format!("✗ 不在 {} 的货品里，DynaMod 全部货品里也没找到", src.name())
            } else {
                format!("✗ 不在 {} 条码表", src.name())
            };
            if near.is_empty() {
                return searched;
            }
            let list: Vec<String> = near.iter().map(|(s, p)| format!("{} {}（相似 {:.0}%）", p.barcode, p.desc, s.min(1.0) * 100.0)).collect();
            format!("{searched}；最接近的：{}，请核对后手动填条码", list.join("；"))
        }
        Some(Hit { m, elsewhere }) => {
            let p = m.product;
            let mut extra = vec![];
            let id = p.dynamod_id();
            match &id {
                None => extra.push("DynaMod 资料库里没有这个货品".to_string()),
                Some(id) if *id != p.barcode => extra.push(format!("Stock ID {id}")),
                _ => {}
            }
            if !p.note.is_empty() && id.is_some() {
                extra.push(p.note.clone());
            }
            if *elsewhere {
                extra.insert(0, format!("不在 {} 的货品里，是在 DynaMod 全部货品中找到的", src.name()));
            }
            let note = if extra.is_empty() { String::new() } else { format!("（{}）", extra.join("；")) };
            match m.kind {
                Kind::Exact => format!("✓ {}{note}", m.product.desc),
                Kind::Similar => {
                    let also = m.also.map(|q| format!("；也可能是 {} {}", q.barcode, q.desc)).unwrap_or_default();
                    format!("? {}（相似 {:.0}%，请核对{also}）{note}", m.product.desc, m.score * 100.0)
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Fixed DynaMod codes
//
// Returnable packaging on beer invoices has no barcode of its own: DynaMod
// keeps it under word codes. A line with no barcode whose name is a PVC crate
// or empty beer bottles gets that code ("12'S CARLSBERG (BOTTLE)" is beer, not
// an empty bottle: only a name starting with BEER BOTTLE / EMPTY BOTTLE counts).

static FIXED: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    vec![
        (rx(r"(?i)^\W*(beer|empty)\s*bottles?\b"), "BEER BOTTLE"),
        (rx(r"(?i)\bpvc"), "PVC"),
    ]
});

/// The fixed DynaMod code for a packaging line (PVC crate, empty beer bottle).
pub fn fixed_code(name: &str) -> Option<&'static str> {
    FIXED.iter().find(|(re, _)| re.is_match(name)).map(|(_, code)| *code)
}

// ---------------------------------------------------------------------------
// A barcode written (or printed) at the end of the product name
//
// Staff write the barcode beside each line of a receipt; OCR then glues it to
// the name ("YING TAO ROU 2KG9557591/0139") and misreads handwritten digits
// (5 as S, 0 as O, 1 as I or /). Taken only when it checks out: a barcode in
// the user's DynaMod export (or one digit off a single one of them, flagged),
// or - with no export set - a valid EAN-13 check digit (flagged).

#[derive(Clone, Debug, PartialEq)]
pub enum Written {
    /// in the DynaMod export as written
    InDynamod,
    /// one digit differs from exactly one DynaMod barcode: that one, to check
    OneDigitOff,
    /// no DynaMod export to check against; the EAN-13 check digit is right
    CheckDigitOnly,
}

#[derive(Clone, Debug)]
pub struct Found {
    pub barcode: String,
    pub kind: Written,
    /// the product name without the barcode
    pub name: String,
    /// DynaMod Stock ID and description (when checked against the export)
    pub stock: Option<(String, String)>,
}

/// EAN-13 / UPC check digit is right.
fn check_digit_ok(code: &str) -> bool {
    let d: Vec<u32> = code.chars().filter_map(|c| c.to_digit(10)).collect();
    if d.len() != code.len() || !(d.len() == 8 || d.len() == 12 || d.len() == 13) {
        return false;
    }
    let (body, check) = d.split_at(d.len() - 1);
    let sum: u32 = body.iter().rev().enumerate().map(|(i, v)| if i % 2 == 0 { v * 3 } else { *v }).sum();
    (10 - sum % 10) % 10 == check[0]
}

/// The characters OCR makes of handwritten digits.
fn as_digit(c: char) -> Option<char> {
    match c {
        '0'..='9' => Some(c),
        'S' | 's' => Some('5'),
        'O' | 'o' | 'D' | 'Q' => Some('0'),
        'I' | 'l' | '|' | '/' | '!' | 'i' => Some('1'),
        'B' => Some('8'),
        'Z' | 'z' => Some('2'),
        'q' | 'g' => Some('9'),
        _ => None,
    }
}

/// A barcode at the end of a product name, if one checks out (see above).
pub fn barcode_in_name(name: &str) -> Option<Found> {
    let chars: Vec<char> = name.trim_end().chars().collect();
    // the tail made of digit-like characters (spaces and "-" allowed inside)
    let mut start = chars.len();
    while start > 0 && (as_digit(chars[start - 1]).is_some() || chars[start - 1] == ' ' || chars[start - 1] == '-') {
        start -= 1;
    }
    // the tail must start with a real digit (not the "l" of "ML")
    while start < chars.len() && !chars[start].is_ascii_digit() {
        start += 1;
    }
    let tail: String = chars[start..].iter().collect();
    let digits: String = tail.chars().filter_map(as_digit).collect();
    let real = tail.chars().filter(char::is_ascii_digit).count();
    if digits.len() < 12 || real * 3 < digits.len() * 2 {
        return None; // too short, or mostly letters read as digits
    }
    // a weight or count glued in front ("2KG9557...", "ISI 600G 9...") is cut
    // off by the letters; digits of the name may still lead: try the last 13 and 12
    let mut cands = vec![];
    for n in [13usize, 12] {
        if digits.len() >= n {
            cands.push(digits[digits.len() - n..].to_string());
        }
    }
    let clean = |used: usize| -> String {
        // drop the tail characters that made up the barcode (from the right)
        let mut left = used;
        let mut end = chars.len();
        while end > start && left > 0 {
            end -= 1;
            if as_digit(chars[end]).is_some() {
                left -= 1;
            }
        }
        chars[..end].iter().collect::<String>().trim_end_matches([' ', '-', '/']).trim_end().to_string()
    };
    let stock = stock();
    if let Some(s) = &stock {
        for c in &cands {
            for key in [c.clone(), c.chars().take(12).collect()] {
                if let Some(hit) = s.barcodes.get(&key) {
                    return Some(Found { barcode: key, kind: Written::InDynamod, name: clean(c.len()), stock: Some(hit.clone()) });
                }
            }
        }
        // one handwritten digit misread: the single DynaMod barcode one digit away
        for c in &cands {
            let near: Vec<(&String, &(String, String))> = s
                .barcodes
                .iter()
                .filter(|(b, _)| b.len() == c.len() && b.chars().zip(c.chars()).filter(|(x, y)| x != y).count() == 1)
                .collect();
            if near.len() == 1 {
                let (b, hit) = near[0];
                return Some(Found { barcode: b.clone(), kind: Written::OneDigitOff, name: clean(c.len()), stock: Some(hit.clone()) });
            }
        }
        return None;
    }
    cands.iter().find(|c| c.len() == 13 && check_digit_ok(c)).map(|c| Found {
        barcode: c.clone(),
        kind: Written::CheckDigitOnly,
        name: clean(13),
        stock: None,
    })
}

/// The "Match" text for a barcode taken from the document.
pub fn describe_found(f: &Found) -> String {
    match (&f.kind, &f.stock) {
        (Written::InDynamod, Some((id, desc))) => {
            let id = if *id == f.barcode { String::new() } else { format!("，Stock ID {id}") };
            format!("✓ 单上写的条码：{desc}{id}")
        }
        (Written::OneDigitOff, Some((_, desc))) => format!("? 单上写的条码有一位对不上，按 DynaMod 最接近的 {} {desc}，请核对", f.barcode),
        _ => "? 单上写的条码（没设 DynaMod 条码导出，未核对）".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Barcodes the user confirmed
//
// When a table is confirmed, every line with a barcode is remembered under
// its supplier and its name as printed (letters and digits only). A later
// document of that supplier printing the same name gets the same barcode
// before any searching: one map lookup per line. Kept in
// learned_barcodes.json in the data folder; the last confirmation wins.

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Learned {
    supplier: String,
    name: String,
    barcode: String,
    desc: String,
    count: u32,
    at: f64,
}

#[derive(Default)]
struct LearnedBook {
    path: PathBuf,
    /// "supplier key \t name key" -> entry
    map: HashMap<String, Learned>,
}

impl LearnedBook {
    fn load(path: PathBuf) -> LearnedBook {
        let list: Vec<Learned> = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let map = list.into_iter().map(|e| (format!("{}\t{}", e.supplier, e.name), e)).collect();
        LearnedBook { path, map }
    }

    fn save(&self) {
        let mut list: Vec<&Learned> = self.map.values().collect();
        list.sort_by(|a, b| (&a.supplier, &a.name).cmp(&(&b.supplier, &b.name)));
        let Ok(text) = serde_json::to_string_pretty(&list) else { return };
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = self.path.with_extension("tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
}

static LEARNED: Mutex<Option<LearnedBook>> = Mutex::new(None);

#[cfg(test)]
thread_local! {
    static TEST_LEARNED: std::cell::RefCell<LearnedBook> = std::cell::RefCell::new(LearnedBook::default());
}

fn with_learned<R>(f: impl FnOnce(&mut LearnedBook) -> R) -> R {
    #[cfg(test)]
    {
        return TEST_LEARNED.with(|b| f(&mut b.borrow_mut()));
    }
    #[allow(unreachable_code)]
    {
        let mut g = LEARNED.lock().unwrap();
        let book = g.get_or_insert_with(|| LearnedBook::load(crate::config::data_dir().join("learned_barcodes.json")));
        f(book)
    }
}

/// How many confirmed barcodes are remembered (for Settings).
pub fn learned_count() -> usize {
    with_learned(|b| b.map.len())
}

/// Forget every confirmed barcode (Settings). Returns how many there were.
pub fn clear_learned() -> usize {
    with_learned(|b| {
        let n = b.map.len();
        b.map.clear();
        if !b.path.as_os_str().is_empty() {
            b.save();
        }
        n
    })
}

/// The name as printed, letters and digits only: "QB VANILLA CR." -> "QBVANILLACR".
fn name_key(name: &str) -> String {
    alnum(name)
}

fn supplier_of(src: &Sources) -> String {
    src.supplier[0].keywords.first().cloned().unwrap_or_else(|| alnum(src.name()))
}

/// The text a document's supplier is recognised in.
fn doc_text(table: &Table, text: &str) -> String {
    let mut all = vec![text.to_string(), table.title.clone()];
    all.extend(table.fields.iter().map(|f| format!("{} {}", f.key, f.value)));
    all.join("\n")
}

/// The barcode confirmed before for this supplier's printed name, with its
/// DynaMod description; None when there is none, or when the barcode is no
/// longer in the DynaMod export.
fn learned_for(src: &Sources, name: &str) -> Option<(String, String)> {
    let key = format!("{}\t{}", supplier_of(src), name_key(name));
    let e = with_learned(|b| b.map.get(&key).cloned())?;
    match stock() {
        Some(s) => s.barcodes.get(&e.barcode).map(|(_, d)| (e.barcode.clone(), d.clone())),
        None => Some((e.barcode, e.desc)),
    }
}

/// Remember the barcodes of a confirmed table (lines of a known supplier
/// whose barcode cell holds a barcode; with a DynaMod export set, only
/// barcodes that are in it: a typo is not learned). Returns how many.
pub fn learn(table: &Table, text: &str) -> usize {
    let Some(src) = for_text(&doc_text(table, text)) else { return 0 };
    let cols = dynamod::classify_columns(&table.columns, &table.rows);
    let (Some(&name_col), Some(&bc_col)) = (cols.get("name"), cols.get("barcode").or(cols.get("barcode_hw"))) else { return 0 };
    let stock = stock();
    let supplier = supplier_of(&src);
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    let mut n = 0;
    with_learned(|book| {
        for row in &table.rows {
            let name = row.get(name_col).map(|s| s.trim()).unwrap_or("");
            let key = name_key(name);
            let Some(code) = row.get(bc_col).and_then(|c| barcode_of(c)) else { continue };
            if key.chars().count() < 3 {
                continue;
            }
            let desc = match &stock {
                Some(s) => match s.barcodes.get(&code) {
                    Some((_, d)) => d.clone(),
                    None => continue,
                },
                None => src.supplier.iter().flat_map(|c| &c.products).find(|p| p.barcode == code).map(|p| p.desc.clone()).unwrap_or_default(),
            };
            let k = format!("{supplier}\t{key}");
            let count = book.map.get(&k).filter(|e| e.barcode == code).map_or(0, |e| e.count) + 1;
            book.map.insert(k, Learned { supplier: supplier.clone(), name: key, barcode: code, desc, count, at });
            n += 1;
        }
        if n > 0 && !book.path.as_os_str().is_empty() {
            book.save();
        }
    });
    n
}

/// After a document becomes a table: for a supplier with a catalog, fill a
/// "Barcode" column (empty cells only) and add a "Match" column saying how
/// each barcode was found.
pub fn annotate(table: &mut Table, text: &str) {
    let cat = for_text(&doc_text(table, text));
    let cols = dynamod::classify_columns(&table.columns, &table.rows);
    let Some(&name_col) = cols.get("name") else { return };
    // barcodes written beside the lines, glued to the names by OCR
    let written: Vec<Option<Found>> =
        table.rows.iter().map(|r| r.get(name_col).and_then(|n| barcode_in_name(n))).collect();
    let fixed: Vec<Option<&str>> = table.rows.iter().map(|r| r.get(name_col).and_then(|n| fixed_code(n))).collect();
    if cat.is_none() && written.iter().all(Option::is_none) && fixed.iter().all(Option::is_none) {
        return;
    }
    static PRICE: LazyLock<Regex> = LazyLock::new(|| rx(r"(?i)^\s*(u\.?\s*p\.?|unit\s*price|price|harga)"));
    let price_col = table.columns.iter().position(|c| PRICE.is_match(c));
    let width = table.columns.len();
    // one barcode column: the document's own, else its handwritten one
    let bc_col = match cols.get("barcode").or(cols.get("barcode_hw")) {
        Some(&j) => j,
        None => {
            table.columns.push("Barcode".into());
            table.columns.len() - 1
        }
    };
    let match_col = match table.columns.iter().position(|c| c == "Match") {
        Some(j) => j,
        None => {
            table.columns.push("Match".into());
            table.columns.len() - 1
        }
    };
    for ((row, found), fixed) in table.rows.iter_mut().zip(written).zip(fixed) {
        row.resize(table.columns.len().max(width), String::new());
        if row[name_col].trim().is_empty() {
            continue;
        }
        if let (Some(code), true) = (fixed, row[bc_col].trim().is_empty()) {
            row[bc_col] = code.to_string();
            row[match_col] = format!("✓ DynaMod 固定代码 {code}");
            continue;
        }
        if let Some(f) = found {
            if row[bc_col].trim().is_empty() {
                row[bc_col] = f.barcode.clone();
                row[name_col] = f.name.clone();
            }
            row[match_col] = describe_found(&f);
            continue;
        }
        let Some(src) = cat.as_ref() else { continue };
        let name = row[name_col].trim().to_string();
        // confirmed before for this supplier: taken first
        if let Some((code, desc)) = learned_for(src, &name) {
            let cell = row[bc_col].trim().to_string();
            if cell.is_empty() || cell == code {
                row[bc_col] = code;
                row[match_col] = format!("✓ 以前确认过：{desc}");
                continue;
            }
        }
        let price = price_col.and_then(|j| dynamod::to_num(&row[j]));
        let hit = src.lookup(&name, price);
        if row[bc_col].trim().is_empty() {
            if let Some(h) = &hit {
                row[bc_col] = h.m.product.barcode.clone();
            }
        }
        let near = if hit.is_none() { src.suggest(&name, price) } else { vec![] };
        row[match_col] = describe(&hit, src, &near);
    }
    // barcode first, as in DynaMod's purchase entry (Stock Barcode, Stock
    // Description, ...): the table reads in the same order as the screen it is
    // typed into
    if bc_col > 0 {
        let c = table.columns.remove(bc_col);
        table.columns.insert(0, c);
        for row in table.rows.iter_mut() {
            if row.len() > bc_col {
                let v = row.remove(bc_col);
                row.insert(0, v);
            } else {
                row.insert(0, String::new());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::Field;

    fn mighty() -> &'static Catalog {
        assert!(for_text("MIGHTY BAKERY SDN. BHD. 199501029769").is_some_and(|c| c.name() == "Mighty Bakery"));
        CATALOGS[0].as_ref()
    }

    #[test]
    fn catalog_loads_and_skips_bad_barcodes() {
        let c = mighty();
        assert_eq!(c.products.len(), 99, "100 rows in the list, one with an 11-digit code");
        let p = |bc: &str| c.products.iter().find(|p| p.barcode == bc).unwrap();
        assert_eq!(p("955699622233").stock_id, "12-08-015-0", "DynaMod internal Stock ID kept");
        assert!(!p("955699628807").in_dynamod(), "FLOSSY BUN SALTED EGG is not in the DynaMod stock list");
        assert_eq!(p("955699611128").desc, "MW 1PC C/CAKE PANDAN CNUT", "description from DynaMod");
        assert!(c.products.iter().all(|p| (12..=13).contains(&p.barcode.len())));
        assert!(!c.products.iter().any(|p| p.barcode == "95569966613"), "11-digit code skipped");
        assert!(for_text("GARDENIA BAKERIES (KL) SDN BHD").is_none());
    }

    #[test]
    fn abbreviations() {
        assert_eq!(normalize("#MW C/R S/BERRY"), "CREAM ROLL STRAWBERRY");
        assert_eq!(normalize("MW 6PS COCONUT BUN 280G"), "6PCS COCONUT BUN 280G");
        assert_eq!(normalize("MW 6 PCS CHOCOLATE HAZELNUT BUN 280GM"), "6PCS CHOCOLATE HAZELNUT BUN 280G");
        assert_eq!(normalize("*MW 1PC C/CAKE ?"), "1PCS CUP CAKE");
    }

    /// Every line of the real Mighty receipt IJB122026112020 (20/11/2026).
    #[test]
    fn real_receipt_lines() {
        let c = mighty();
        let lines = [
            ("#MW 1PC S/TUNA", 1.33, "955699666682"),
            ("#MW 6PCS COCONUT", 3.53, "955699633366"),
            ("#MW 6PCS CHOCO", 3.53, "955699633377"),
            ("#MW 6PCS KAYA", 3.53, "955699633388"),
            ("#MW C/R B/SUGAR", 1.00, "955699622290"),
            ("#MW C/R COOKIES", 1.00, "955699622289"),
            ("#MW C/R PEANUT BUTTER", 1.00, "955699622291"),
            ("#MW C/R MTCHA S/BERRY", 1.33, "955699622215"),
            ("#MW C/R S/BERRY", 1.00, "955699622266"),
            ("#MW C/R S/CORN", 1.00, "955699622222"),
            ("#MW CHEESY BUN", 1.84, "955699628804"),
            ("#MW S/CHICKEN FLOSS", 2.17, "955699628802"),
            ("#MW S/EGG FLOSS BUN", 2.34, "955699628807"),
            ("#MW B/PEPPER CHIC BUN", 1.67, "955699666613"),
            ("#MW AUS C/BERRY BREAD", 1.50, "955699611120"),
            ("*MW PANDAN CAKE 300G", 7.64, "955699699941"),
        ];
        for (name, price, want) in lines {
            let m = c.lookup(name, Some(price)).unwrap_or_else(|| panic!("{name}: no match"));
            assert_eq!(m.product.barcode, want, "{name}");
            let sure = name != "#MW AUS C/BERRY BREAD"; // its receipt name is marked "?" in the list
            assert_eq!(m.kind == Kind::Exact, sure, "{name}");
        }
    }

    /// What the AI actually returned for a Mighty receipt (2026-12-11): words
    /// run together, a letter dropped, the weight missing.
    #[test]
    fn ocr_run_together_names() {
        let c = mighty();
        let cases = [
            ("#MW C/RB/SUGAR", "955699622290", Kind::Exact),
            ("#MWC/R COOKIES", "955699622289", Kind::Exact),
            ("#MWC/R CHOCO", "955699622233", Kind::Exact),
            ("#MWC/R S/CORN", "955699622222", Kind::Exact),
            ("#MW PIZZA BUN", "955699628803", Kind::Exact),
            ("#MWAUSC/BERRYBREAD", "955699611120", Kind::Similar), // its receipt name is marked "?"
            ("#WC/RS/BERRY", "955699622266", Kind::Similar),        // "M" lost
            ("#MW S/CHICKEN FL", "955699628802", Kind::Similar),    // cut off
        ];
        for (name, want, kind) in cases {
            let m = c.lookup(name, None).unwrap_or_else(|| panic!("{name}: no match"));
            assert_eq!(m.product.barcode, want, "{name} -> {}", m.product.desc);
            assert_eq!(m.kind, kind, "{name}");
        }
    }

    /// Names not in the "Name on Mighty Receipt" column: closest product.
    #[test]
    fn similar_products() {
        let c = mighty();
        let cases = [
            ("#MW C/R BLUEBERRY", None, "955699622255"),
            ("#MW 6PCS RED BEAN", None, "955699633322"),
            ("#MW CURRY CHIC BUN", Some(1.67), "955699666616"),
            ("#MW SMOKY BBQ CHIC BUN", None, "955699666610"),
            ("*MW 1PC MUF CRANBERRY", None, "955699699928"),
            ("#MW 1PC CHOCO BUN", None, "955699666681"),
            ("#MW C/R CHOCO", Some(1.00), "955699622233"),
            ("#MW HONEY KAYA", None, "955699677766"),
            ("*MW CHOCO CUP CAKE", None, "955699699917"),
        ];
        for (name, price, want) in cases {
            let m = c.lookup(name, price).unwrap_or_else(|| panic!("{name}: no match"));
            assert_eq!(m.product.barcode, want, "{name} -> {}", m.product.desc);
        }
        assert!(c.lookup("ZZZ UNKNOWN THING", None).is_none(), "nothing close: no guess");
    }

    /// The real receipt through DynaMod: every line gets its barcode, the one
    /// matched by an uncertain receipt name is flagged, amounts add up.
    #[test]
    fn dynamod_bill_from_real_receipt() {
        let rows: Vec<Vec<String>> = [
            ("#MW 1PC S/TUNA", "2", "1.33", "2.66"),
            ("#MW 6PCS COCONUT", "1", "3.53", "3.53"),
            ("#MW 6PCS CHOCO", "1", "3.53", "3.53"),
            ("#MW 6PCS KAYA", "1", "3.53", "3.53"),
            ("#MW C/R B/SUGAR", "1", "1.00", "1.00"),
            ("#MW C/R COOKIES", "2", "1.00", "2.00"),
            ("#MW C/R PEANUT BUTTER", "6", "1.00", "6.00"),
            ("#MW C/R MTCHA S/BERRY", "1", "1.33", "1.33"),
            ("#MW C/R S/BERRY", "3", "1.00", "3.00"),
            ("#MW C/R S/CORN", "1", "1.00", "1.00"),
            ("#MW CHEESY BUN", "2", "1.84", "3.68"),
            ("#MW S/CHICKEN FLOSS", "1", "2.17", "2.17"),
            ("#MW S/EGG FLOSS BUN", "3", "2.34", "7.02"),
            ("#MW B/PEPPER CHIC BUN", "1", "1.67", "1.67"),
            ("#MW AUS C/BERRY BREAD", "4", "1.50", "6.00"),
            ("*MW PANDAN CAKE 300G", "1", "7.64", "7.64"),
        ]
        .iter()
        .map(|(n, q, u, a)| vec![n.to_string(), q.to_string(), u.to_string(), "0.00".into(), a.to_string()])
        .collect();
        let table = Table {
            title: "Invoice (CUSTOMER COPY)".into(),
            fields: vec![
                Field { key: "Invoice No.".into(), value: "IJB122026112020".into() },
                Field { key: "Invoice Date".into(), value: "20/11/2026".into() },
                Field { key: "Sub Total".into(), value: "55.76".into() },
                Field { key: "Sales Tax".into(), value: "0.38".into() },
                Field { key: "Rounding".into(), value: "0.01".into() },
                Field { key: "Net Sales".into(), value: "56.15".into() },
            ],
            columns: vec!["Product".into(), "QTY".into(), "U.P".into(), "DISC".into(), "AMT(RM)".into()],
            rows,
            ..Default::default()
        };
        let text = "MIGHTY BAKERY SDN. BHD. 199501029769(358975-H)\nInvoice (CUSTOMER COPY)\nCash Sales";
        let lk = dynamod::Lookups::new(vec![("MIGHTY BAKERY".into(), "MIGHTY".into())], vec![]);
        let doc = dynamod::DocIn { id: "d1", name: "mighty.jpg", text, table: &table };
        let bill = dynamod::bill_from_doc(&doc, &lk, "HQ");
        assert_eq!(bill.supplier_id, "MIGHTY");
        assert_eq!(bill.lines.len(), 16);
        for l in &bill.lines {
            assert!(!l.problems.iter().any(|p| p == "缺条码"), "{}: {:?}", l.name, l.problems);
        }
        assert_eq!(bill.lines[0].barcode, "955699666682");
        assert_eq!(bill.lines[0].pcs, Some(2.0));
        assert_eq!(bill.lines[0].unit_price, Some(1.33));
        let flagged: Vec<&str> = bill.lines.iter().filter(|l| !l.problems.is_empty()).map(|l| l.name.as_str()).collect();
        // S/EGG FLOSS BUN: its barcode is not in the DynaMod stock list;
        // AUS C/BERRY: its receipt name is uncertain
        assert_eq!(flagged, ["#MW S/EGG FLOSS BUN", "#MW AUS C/BERRY BREAD"]);
        assert!(bill.lines[12].problems.iter().any(|p| p.contains("不在 DynaMod 资料库")), "{:?}", bill.lines[12].problems);
        assert_eq!(bill.diff, Some(0.0), "lines add up to the sub total");
    }

    #[test]
    fn annotate_table() {
        let mut t = Table {
            title: "Invoice (CUSTOMER COPY)".into(),
            fields: vec![Field { key: "Supplier".into(), value: "MIGHTY BAKERY SDN. BHD.".into() }],
            columns: vec!["Product".into(), "QTY".into(), "U.P".into(), "DISC".into(), "AMT(RM)".into()],
            rows: vec![
                vec!["#MW 1PC S/TUNA".into(), "2".into(), "1.33".into(), "0.00".into(), "2.66".into()],
                vec!["#MW C/R BLUEBERRY".into(), "1".into(), "0.90".into(), "0.00".into(), "0.90".into()],
                vec!["SOMETHING ELSE ENTIRELY".into(), "1".into(), "5.00".into(), "0.00".into(), "5.00".into()],
            ],
            ..Default::default()
        };
        annotate(&mut t, "");
        // barcode first (as in DynaMod), the match note last
        assert_eq!(t.columns, ["Barcode", "Product", "QTY", "U.P", "DISC", "AMT(RM)", "Match"]);
        assert_eq!((t.rows[0][0].as_str(), t.rows[0][1].as_str()), ("955699666682", "#MW 1PC S/TUNA"));
        assert!(t.rows[0][6].starts_with('✓'), "{}", t.rows[0][6]);
        assert_eq!(t.rows[1][0], "955699622255");
        assert!(t.rows[1][6].starts_with('?') && t.rows[1][6].contains("请核对"), "{}", t.rows[1][6]);
        assert_eq!(t.rows[2][0], "");
        assert!(t.rows[2][6].starts_with('✗'));
        assert!(t.rows.iter().all(|r| r.len() == t.columns.len()));
        // another supplier: table untouched
        let mut g = Table { columns: vec!["Desc".into()], rows: vec![vec!["O.C. WHITE".into()]], ..Default::default() };
        annotate(&mut g, "GARDENIA BAKERIES");
        assert_eq!(g.columns.len(), 1);
    }

    /// A Stock Maintenance export as DynaMod might write it: a title above
    /// the header, barcodes in number cells, a second barcode on its own row.
    #[test]
    fn dynamod_stock_export() {
        use rust_xlsxwriter::Workbook;
        let dir = std::env::temp_dir().join(format!("d2x-stock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("stock.xlsx");
        let mut wb = Workbook::new();
        let ws = wb.add_worksheet();
        ws.write(0, 0, "Stock Listing").unwrap();
        for (c, h) in ["Stock ID", "Description", "Bar Code", "Unit Cost", "Group ID", "Group Description"].iter().enumerate() {
            ws.write(2, c as u16, *h).unwrap();
        }
        let rows: &[(&str, &str, f64, f64, &str)] = &[
            ("12-08-015-0", "MW 1PC TUNA BUN", 955699622233.0, 1.2, "MIGHTY BAKERY SDN BHD"),
            ("", "", 955699622999.0, 0.0, ""),
            ("955699611128", "1PC C/CAKE CHOCOLATE", 0.0, 1.0, "MIGHTY BAKERY SDN BHD"),
            ("ABC-1", "NO BARCODE ITEM", 0.0, 2.0, "SOMEONE TRADING"),
            ("11-23-002-0", "TEMBAKAU HITAM 20G", 955797950021.0, 4.0, "QIN LONG (M) SDN.BHD."),
            ("955797250603", "MAS A4 SCIENCE EXERCISE BOOK", 955797250603.0, 1.9, "SOUTHERN LOT STATIONERY (M) S/B"),
            ("955798400201", "JOY JUICE ASAM JAWA DRINK 310ML", 955798400201.0, 0.85, "NA"),
        ];
        for (i, (id, desc, bc, cost, sup)) in rows.iter().enumerate() {
            let r = 3 + i as u32;
            ws.write(r, 0, *id).unwrap();
            ws.write(r, 1, *desc).unwrap();
            if *bc > 0.0 {
                ws.write(r, 2, *bc).unwrap();
            }
            if *cost > 0.0 {
                ws.write(r, 3, *cost).unwrap();
            }
            ws.write(r, 4, "G1").unwrap(); // Group ID: a code, not the supplier
            ws.write(r, 5, *sup).unwrap();
        }
        wb.save(&path).unwrap();

        let s = read_stock(&path).unwrap();
        assert_eq!(s.items, 5, "ABC-1 has no barcode");
        assert_eq!(s.barcodes.len(), 6);
        assert_eq!(s.barcodes["955699622999"].0, "12-08-015-0", "second barcode of the stock above");
        assert_eq!(s.barcodes["955699611128"].0, "955699611128", "Stock ID that is a barcode");
        // Group Description names the supplier; "NA" is none
        assert_eq!(s.suppliers.len(), 3);

        TEST_STOCK.with(|t| *t.borrow_mut() = Some(Arc::new(s)));
        // the built-in Mighty table now takes "in DynaMod" from the export
        let mighty = mighty();
        let tuna = mighty.products.iter().find(|p| p.barcode == "955699622233").unwrap();
        assert_eq!(tuna.dynamod_id().as_deref(), Some("12-08-015-0"));
        let other = mighty.products.iter().find(|p| p.barcode == "955699622236").unwrap();
        assert!(!other.in_dynamod(), "not in this export");
        // a supplier with no built-in table: its items in the export
        let q = for_text("QIN LONG (M) SDN. BHD.\nINVOICE").expect("supplier from the export");
        assert_eq!(q.lookup("TEMBAKAU HITAM 20G", Some(4.0)).unwrap().m.product.barcode, "955797950021");
        let so = for_text("Southern Lot Stationery (M) Sdn Bhd\nTax Invoice").expect("written differently");
        assert_eq!(so.lookup("MAS A4 SCIENCE EXERCISE BK", None).unwrap().m.product.barcode, "955797250603");
        assert!(for_text("NA").is_none());
        assert_eq!(supplier_key("CHAMPION VEGETARIAN FOOD ENTERPRISE").as_deref(), Some("CHAMPIONVEGETARIANFOOD"));
        assert_eq!(for_text("MIGHTY BAKERY SDN BHD").unwrap().name(), "Mighty Bakery", "built-in table first");
        TEST_STOCK.with(|t| *t.borrow_mut() = None);

        std::fs::write(dir.join("bad.xlsx"), b"not a workbook").unwrap();
        assert!(read_stock(&dir.join("bad.xlsx")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }


    fn stock_of(codes: &[(&str, &str, &str)]) -> Arc<StockList> {
        let barcodes = codes.iter().map(|(b, id, d)| (b.to_string(), (id.to_string(), d.to_string()))).collect();
        let products = codes.iter().map(|(b, id, d)| Product::new(b.to_string(), id.to_string(), d.to_string(), String::new(), None, String::new())).collect();
        let everything = Arc::new(Catalog { name: "DynaMod".into(), keywords: vec![], products });
        Arc::new(StockList { barcodes, items: codes.len(), suppliers: vec![], everything })
    }

    /// The CAHAYA GUNUNG receipt: barcodes written beside each line, read by
    /// local OCR and glued to the names.
    #[test]
    fn barcode_written_beside_the_line() {
        assert!(check_digit_ok("4006381333931") && !check_digit_ok("4006381333932"));
        // no DynaMod export: only a valid EAN-13 check digit, flagged
        let f = barcode_in_name("SOMETHING 4006381333931").unwrap();
        assert_eq!((f.barcode.as_str(), &f.kind, f.name.as_str()), ("4006381333931", &Written::CheckDigitOnly, "SOMETHING"));
        assert!(barcode_in_name("SOMETHING 4006381333932").is_none());

        TEST_STOCK.with(|t| {
            *t.borrow_mut() = Some(stock_of(&[
                ("955506800551", "955506800551", "KACANG SHANTONG 1KG"),
                ("955759110139", "955759110139", "YING TAO ROU 2KG"),
                ("955600118353", "15-01-003-0", "MILO UHT 200ML X 24"),
                ("955505020881", "955505020881", "TCSB POPO MURUKU PEDAS 800G"),
                ("955505020880", "955505020880", "TCSB POPO MURUKU IKAN 800G"),
            ]))
        });
        // 13 digits written, DynaMod keeps the first 12; S read for 5
        let f = barcode_in_name("KACANG SHANTONG 1KG (KUPU2)9SS5 068005516").unwrap();
        assert_eq!((f.barcode.as_str(), &f.kind), ("955506800551", &Written::InDynamod));
        assert_eq!(f.name, "KACANG SHANTONG 1KG (KUPU2)");
        // "1" read as "/", the weight's letters stop the barcode
        let f = barcode_in_name("YING TA0 R0U 2KG9 557591/ 0139").unwrap();
        assert_eq!((f.barcode.as_str(), f.name.as_str()), ("955759110139", "YING TA0 R0U 2KG"));
        let f = barcode_in_name("MILo 200mL x 24UHT 955600 118353").unwrap();
        assert_eq!(f.stock.as_ref().unwrap().0, "15-01-003-0");
        assert!(describe_found(&f).contains("Stock ID 15-01-003-0"));
        // one digit misread: the single DynaMod barcode one digit away, flagged
        let f = barcode_in_name("TCSB POPO MURUKU PEDAS 800G955503020881").unwrap();
        assert_eq!((f.barcode.as_str(), &f.kind), ("955505020881", &Written::OneDigitOff));
        // not barcodes
        for n in ["TROPICANA TWISTER355MLX24BTL", "1 I s N NI H I I", "MAGGI 12 X 79G", "DESA MIN WATER 500ML/1.5LT", "UNKNOWN 123456789012"] {
            assert!(barcode_in_name(n).is_none(), "{n}");
        }

        // in a table of a supplier with no catalog
        let mut t = Table {
            title: "Invoice - CAHAYA GUNUNG TRADING".into(),
            columns: vec!["Description".into(), "Qty".into(), "UOM".into(), "Unit Price".into(), "Amount".into()],
            rows: vec![
                vec!["YING TA0 R0U 2KG9 557591/ 0139".into(), "1".into(), "UNIT".into(), "39.00".into(), "39.00".into()],
                vec!["TROPICANA TWISTER355MLX24BTL".into(), "1".into(), "UNIT".into(), "53.00".into(), "53.00".into()],
            ],
            ..Default::default()
        };
        annotate(&mut t, "");
        assert_eq!(t.columns, ["Barcode", "Description", "Qty", "UOM", "Unit Price", "Amount", "Match"]);
        assert_eq!((t.rows[0][1].as_str(), t.rows[0][0].as_str()), ("YING TA0 R0U 2KG", "955759110139"));
        assert!(t.rows[0][6].starts_with('✓'), "{}", t.rows[0][6]);
        assert_eq!((t.rows[1][0].as_str(), t.rows[1][6].as_str()), ("", ""));
        TEST_STOCK.with(|t| *t.borrow_mut() = None);
    }


    /// Beer invoice: PVC crates and empty bottles take DynaMod's word codes;
    /// beer in bottles keeps its handwritten barcode.
    #[test]
    fn packaging_codes() {
        assert_eq!(fixed_code("BEER BOTTLE (CB/RS/SKOL/SB/LG)BEER BOTTLE"), Some("BEER BOTTLE"));
        assert_eq!(fixed_code("BEER BOTTLE (GS/TG/HK/ANCHOR)"), Some("BEER BOTTLE"));
        assert_eq!(fixed_code("PVC CRATEPVC CRATE"), Some("PVC"));
        assert_eq!(fixed_code("12'S CARLSBERG (BOTTLE)12'S 皇帽(支)"), None);
        assert_eq!(fixed_code("12'S TIGER(BOTTLE)"), None);
        let mut t = Table {
            columns: vec!["ITEM CODE".into(), "DESCRIPTION".into(), "Handwritten Barcode".into(), "QTY".into()],
            rows: vec![
                vec!["B0005".into(), "12'S CARLSBERG (BOTTLE)12'S 皇帽(支)".into(), "955605759301".into(), "5".into()],
                vec!["B0010-1".into(), "BEER BOTTLE (CB/RS/SKOL/SB/LG)BEER BOTTLE".into(), "".into(), "60".into()],
                vec!["B0011".into(), "PVC CRATEPVC CRATE".into(), "".into(), "5".into()],
            ],
            ..Default::default()
        };
        annotate(&mut t, "");
        assert_eq!(t.columns.len(), 5, "codes go into the handwritten barcode column; Match added");
        assert_eq!(t.columns[0], "Handwritten Barcode", "moved first");
        assert_eq!(t.rows[0][0], "955605759301");
        assert_eq!(t.rows[1][0], "BEER BOTTLE");
        assert_eq!(t.rows[2][0], "PVC");
        assert!(t.rows[2][4].contains("PVC"));
    }


    /// Mighty receipt: "Peanut Bttr W/" is not in the built-in Mighty table;
    /// the rest of DynaMod has it (the receipt cuts the name short).
    #[test]
    fn supplier_first_then_all_of_dynamod() {
        assert!(starts_like("PEANUT BUTTER WITH", "PEANUT BUTTER WITH CHOCOLATE SRIPES 200G"));
        assert!(starts_like("PEANUT BUTTER WI", "PEANUT BUTTER WITH CHOCOLATE"));
        assert!(!starts_like("PEANUT BUTTER", "CHOCOLATE PEANUT BUTTER 170G"));
        assert!(!starts_like("PEANUT", "PEANUT BUTTER"), "one word says too little");
        TEST_STOCK.with(|t| {
            *t.borrow_mut() = Some(stock_of(&[
                ("955775552131", "955775552131", "PEANUT BUTTER WITH CHOCOLATE SRIPES 200GM"),
                ("955699677744", "12-08-046-0", "MW CHOCOLATE PEANUT BUTTER 170GM"),
                ("955699622233", "12-08-015-0", "MW 1PC SPICY TUNA 85G"),
                ("955111111111", "X-1", "TUNA FLAKES IN OIL 150G"),
            ]))
        });
        let src = for_text("MIGHTY BAKERY SDN. BHD.").unwrap();
        let h = src.lookup("Peanut Bttr W/", Some(4.05)).unwrap();
        assert_eq!((h.m.product.barcode.as_str(), h.elsewhere), ("955775552131", true));
        let text = describe(&Some(h), &src, &[]);
        assert!(text.starts_with('?') && text.contains("不在 Mighty Bakery 的货品里"), "{text}");
        // the supplier's own product wins when it matches
        let h = src.lookup("#MW 1PC S/TUNA", Some(1.33)).unwrap();
        assert!(!h.elsewhere && h.m.kind == Kind::Exact, "{h:?}");
        TEST_STOCK.with(|t| *t.borrow_mut() = None);
    }


    /// A real DynaMod list has thousands of products; a word misread by OCR
    /// must still find its product, and a line that matches nothing lists
    /// the closest ones.
    #[test]
    fn all_of_dynamod_is_searched_and_suggested() {
        let mut codes: Vec<(String, String, String)> = (0..2500)
            .map(|i| (format!("9550000{i:05}"), format!("X-{i}"), format!("FILLER ITEM NUMBER {i} {}", ["APPLE", "MANGO", "TEA", "SOAP"][i % 4])))
            .collect();
        codes.push(("955797950021".into(), "11-23-002-0".into(), "TEMBAKAU HITAM 20G".into()));
        codes.push(("955797950038".into(), "11-23-003-0".into(), "TEMBAKAU PUTEH 20G".into()));
        let rows: Vec<(&str, &str, &str)> = codes.iter().map(|(a, b, c)| (a.as_str(), b.as_str(), c.as_str())).collect();
        let mut stock = Arc::try_unwrap(stock_of(&rows)).ok().unwrap();
        // the supplier's own group in the export knows none of these
        stock.suppliers = vec![Arc::new(Catalog { name: "DynaMod QIN LONG (M) SDN.BHD.".into(), keywords: vec!["QINLONG".into()], products: vec![] })];
        TEST_STOCK.with(|t| *t.borrow_mut() = Some(Arc::new(stock)));
        let src = for_text("QIN LONG (M) SDN. BHD.\nINVOICE").unwrap();
        // both words misread: no word in common, found by its letters
        let h = src.lookup("TEMBAKAV HlTAM 20G", None).expect("found in all of DynaMod");
        assert_eq!((h.m.product.barcode.as_str(), h.elsewhere), ("955797950021", true));
        // nothing close enough: no barcode, but the nearest are named
        let mut t = Table {
            title: "QIN LONG (M) SDN. BHD.".into(),
            columns: vec!["Description".into(), "Qty".into()],
            rows: vec![vec!["TEMBAKAU GULUNG BESAR".into(), "2".into()]],
            ..Default::default()
        };
        annotate(&mut t, "");
        let (bc, note) = (&t.rows[0][0], &t.rows[0][3]);
        assert_eq!(bc, "", "a suggestion is not filled in");
        assert!(note.starts_with("✗ 不在 DynaMod QIN LONG (M) SDN.BHD. 的货品里，DynaMod 全部货品里也没找到"), "{note}");
        assert!(note.contains("最接近的：") && note.contains("955797950021 TEMBAKAU HITAM 20G（相似 ")
                && note.contains("955797950038 TEMBAKAU PUTEH 20G"), "{note}");
        assert!(!note.contains("FILLER"), "{note}");
        TEST_STOCK.with(|t| *t.borrow_mut() = None);
    }

    /// DynaMod can export the stock list as CSV: read like the Excel export,
    /// in UTF-8 (BOM) or the Windows Chinese code page.
    #[test]
    fn dynamod_stock_csv() {
        let dir = std::env::temp_dir().join(format!("d2x-stock-csv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let text = "Stock Listing\r\n\r\n\
            Stock ID,Description,Bar Code,Unit Cost,Group Description\r\n\
            11-23-002-0,\"TEMBAKAU HITAM, 20G\",955797950021,\"1,004.00\",QIN LONG (M) SDN.BHD.\r\n\
            ,,=\"955797950038\",,\r\n\
            955664132001,QB VANILLA CR 香草,955664132001,1.00,GARDENIA BAKERIES S/B\r\n\
            \"Q-1\",\"SAY \"\"HI\"\"\",,2.00,NA";
        let utf8 = dir.join("stock.csv");
        std::fs::write(&utf8, [&b"\xEF\xBB\xBF"[..], text.as_bytes()].concat()).unwrap();
        let gbk = dir.join("stock_gbk.csv");
        std::fs::write(&gbk, encoding_rs::GBK.encode(text).0).unwrap();
        for path in [&utf8, &gbk] {
            let s = read_stock(path).unwrap();
            assert_eq!(s.items, 2, "Q-1 has no barcode");
            assert_eq!(s.barcodes["955797950021"], ("11-23-002-0".to_string(), "TEMBAKAU HITAM, 20G".to_string()));
            assert_eq!(s.barcodes["955797950038"].0, "11-23-002-0", "second barcode, written =\"...\"");
            assert_eq!(s.barcodes["955664132001"].1, "QB VANILLA CR 香草", "{path:?}");
            assert_eq!(s.suppliers.len(), 2);
            let cost = s.everything.products.iter().find(|p| p.barcode == "955797950021").unwrap().cost;
            assert_eq!(cost, Some(1004.0));
        }
        // semicolons (some locales)
        let semi = dir.join("semi.csv");
        std::fs::write(&semi, "Barcode;Description\n955797950021;TEMBAKAU HITAM 20G\n").unwrap();
        assert_eq!(read_stock(&semi).unwrap().barcodes["955797950021"].1, "TEMBAKAU HITAM 20G");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A barcode the user confirmed is used first the next time the same
    /// supplier prints the same name; nothing else is learned.
    #[test]
    fn confirmed_barcodes_are_used_next_time() {
        TEST_LEARNED.with(|b| *b.borrow_mut() = LearnedBook::default());
        let gardenia = |codes: &[(&str, &str, &str)]| {
            let mut s = Arc::try_unwrap(stock_of(codes)).ok().unwrap();
            let products = s.everything.products.clone();
            s.suppliers = vec![Arc::new(Catalog { name: "DynaMod GARDENIA BAKERIES S/B".into(), keywords: vec!["GARDENIABAKERIES".into()], products })];
            Arc::new(s)
        };
        let all = [
            ("955623111111", "955623111111", "O.C. WHITE"),
            ("955664132001", "955664132001", "QB VANILLA CR"),
            ("955623115007", "955623115007", "QB HAZELNUT CHOCOLATE 55G"),
        ];
        TEST_STOCK.with(|t| *t.borrow_mut() = Some(gardenia(&all)));
        let bill = |rows: &[(&str, &str)]| Table {
            title: "GARDENIA BAKERIES (KL) SDN BHD".into(),
            columns: vec!["Barcode".into(), "Desc".into(), "Qty".into()],
            rows: rows.iter().map(|(b, n)| vec![b.to_string(), n.to_string(), "1".into()]).collect(),
            ..Default::default()
        };
        // the receipt prints a name nothing matches well; the user types the barcode
        let mut t = bill(&[("", "QB V-CRM SPECIAL")]);
        annotate(&mut t, "");
        assert!(t.rows[0][3].starts_with('✗') || t.rows[0][3].starts_with('?'), "{}", t.rows[0][3]);
        let confirmed = bill(&[("955664132001", "QB V-CRM SPECIAL"), ("955999999999", "TYPO LINE"), ("", "NO BARCODE")]);
        assert_eq!(learn(&confirmed, ""), 1, "a barcode not in DynaMod is not learned");
        // next receipt, same printed name (spacing and dots differ): taken at once
        let mut t = bill(&[("", "QB V-CRM  SPECIAL.")]);
        annotate(&mut t, "");
        assert_eq!(t.rows[0][0], "955664132001");
        assert_eq!(t.rows[0][3], "✓ 以前确认过：QB VANILLA CR");
        // another supplier printing the same name learned nothing
        let mut other = Table {
            title: "MIGHTY BAKERY SDN BHD".into(),
            columns: vec!["Barcode".into(), "Desc".into()],
            rows: vec![vec!["".into(), "QB V-CRM SPECIAL".into()]],
            ..Default::default()
        };
        annotate(&mut other, "");
        assert_ne!(other.rows[0][0], "955664132001");
        // confirmed again with another barcode: the last one wins
        assert_eq!(learn(&bill(&[("955623115007", "QB V-CRM SPECIAL")]), ""), 1);
        let mut t = bill(&[("", "QB V-CRM SPECIAL")]);
        annotate(&mut t, "");
        assert_eq!(t.rows[0][0], "955623115007");
        // the barcode left DynaMod: not used, the line is looked up as usual
        TEST_STOCK.with(|t| *t.borrow_mut() = Some(gardenia(&all[..2])));
        let mut t = bill(&[("", "QB V-CRM SPECIAL")]);
        annotate(&mut t, "");
        assert!(!t.rows[0][3].contains("以前确认过"), "{}", t.rows[0][3]);
        assert_eq!(learned_count(), 1);
        assert_eq!(clear_learned(), 1);
        assert_eq!(learned_count(), 0);
        let mut t = bill(&[("", "QB V-CRM SPECIAL")]);
        annotate(&mut t, "");
        assert!(!t.rows[0][3].contains("以前确认过"), "{}", t.rows[0][3]);
        TEST_STOCK.with(|t| *t.borrow_mut() = Some(gardenia(&all)));
        assert_eq!(learn(&bill(&[("955623115007", "QB V-CRM SPECIAL")]), ""), 1);
        // kept on disk and read back
        let dir = std::env::temp_dir().join(format!("d2x-learned-{}", std::process::id()));
        TEST_LEARNED.with(|b| {
            let mut b = b.borrow_mut();
            b.path = dir.join("learned_barcodes.json");
            b.save();
            let back = LearnedBook::load(b.path.clone());
            let e = &back.map["GARDENIABAKERIES\tQBVCRMSPECIAL"];
            assert_eq!((e.barcode.as_str(), e.desc.as_str(), e.count), ("955623115007", "QB HAZELNUT CHOCOLATE 55G", 1));
            *b = LearnedBook::default();
        });
        let _ = std::fs::remove_dir_all(&dir);
        TEST_STOCK.with(|t| *t.borrow_mut() = None);
    }
}
