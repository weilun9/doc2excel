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
use std::sync::LazyLock;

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
    /// In the DynaMod stock list (a bill line for it can be imported).
    pub fn in_dynamod(&self) -> bool {
        !self.stock_id.is_empty()
    }
}

/// "#MW C/R B/SUGAR" -> "MWCRBSUGAR"; weights (55G, 280GM) dropped.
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
    pub name: &'static str,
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

fn parse(name: &'static str, text: &str) -> Catalog {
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
        let norm_desc = normalize(&desc);
        products.push(Product {
            alias_unsure: alias.trim_end().ends_with('?'),
            norm_alias: normalize(&alias),
            compact_alias: compact(&alias),
            compact_desc: compact(&desc),
            words: weighted(&norm_desc),
            norm_desc,
            stock_id: get("stock id"),
            cost: get("cost").parse().ok(),
            note: get("note"),
            barcode,
            desc,
            alias,
        });
    }
    Catalog { name, keywords, products }
}

static CATALOGS: LazyLock<Vec<Catalog>> = LazyLock::new(|| FILES.iter().map(|(n, t)| parse(n, t)).collect());

/// The catalog of the supplier named in a document's text, if there is one.
pub fn for_text(text: &str) -> Option<&'static Catalog> {
    let up = dynamod::norm_key(text).replace(' ', "");
    CATALOGS.iter().find(|c| c.keywords.iter().any(|k| up.contains(k.as_str())))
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
        let words = weighted(&n);
        let mut scored: Vec<(f64, &Product)> = self
            .products
            .iter()
            .map(|p| {
                let by_words = similarity(&words, &p.words).max(if p.norm_alias.is_empty() {
                    0.0
                } else {
                    similarity(&words, &weighted(&p.norm_alias))
                });
                // a misread or missing letter ("#WC/RS/BERRY" for "#MW C/R S/BERRY")
                let by_letters = letter_similarity(&c, &p.compact_alias).max(letter_similarity(&c, &p.compact_desc));
                let mut s = by_words.max(by_letters);
                if let (Some(u), Some(c)) = (unit_price, p.cost) {
                    if (u - c).abs() < 0.015 {
                        s += 0.1; // same price as the catalog cost: very likely this one
                    }
                }
                (s, p)
            })
            .collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
        let (best, p) = *scored.first()?;
        if best < 0.55 {
            return None;
        }
        let also = scored.get(1).filter(|(s, _)| best - s < 0.08).map(|(_, q)| *q);
        Some(Match { product: p, kind: Kind::Similar, score: best.min(1.0), also })
    }
}

/// The text shown in a table's "Match" column for a line.
pub fn describe(m: &Option<Match>, catalog: &Catalog) -> String {
    match m {
        None => format!("✗ 不在 {} 条码表", catalog.name),
        Some(m) => {
            let p = m.product;
            let mut extra = vec![];
            if !p.in_dynamod() {
                extra.push("DynaMod 资料库里没有这个货品".to_string());
            } else if p.stock_id != p.barcode {
                extra.push(format!("Stock ID {}", p.stock_id));
            }
            if !p.note.is_empty() && p.in_dynamod() {
                extra.push(p.note.clone());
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

/// After a document becomes a table: for a supplier with a catalog, fill a
/// "Barcode" column (empty cells only) and add a "Match" column saying how
/// each barcode was found.
pub fn annotate(table: &mut Table, text: &str) {
    let mut all = vec![text.to_string(), table.title.clone()];
    all.extend(table.fields.iter().map(|f| format!("{} {}", f.key, f.value)));
    let Some(cat) = for_text(&all.join("\n")) else { return };
    let cols = dynamod::classify_columns(&table.columns, &table.rows);
    let Some(&name_col) = cols.get("name") else { return };
    static PRICE: LazyLock<Regex> = LazyLock::new(|| rx(r"(?i)^\s*(u\.?\s*p\.?|unit\s*price|price|harga)"));
    let price_col = table.columns.iter().position(|c| PRICE.is_match(c));
    let width = table.columns.len();
    let bc_col = match cols.get("barcode") {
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
    for row in table.rows.iter_mut() {
        row.resize(table.columns.len().max(width), String::new());
        let name = row[name_col].trim().to_string();
        if name.is_empty() {
            continue;
        }
        let price = price_col.and_then(|j| dynamod::to_num(&row[j]));
        let m = cat.lookup(&name, price);
        if row[bc_col].trim().is_empty() {
            if let Some(m) = &m {
                row[bc_col] = m.product.barcode.clone();
            }
        }
        row[match_col] = describe(&m, cat);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::Field;

    fn mighty() -> &'static Catalog {
        for_text("MIGHTY BAKERY SDN. BHD. 199501029769").expect("Mighty catalog")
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
        assert_eq!(t.columns[5..], ["Barcode".to_string(), "Match".to_string()]);
        assert_eq!(t.rows[0][5], "955699666682");
        assert!(t.rows[0][6].starts_with('✓'), "{}", t.rows[0][6]);
        assert_eq!(t.rows[1][5], "955699622255");
        assert!(t.rows[1][6].starts_with('?') && t.rows[1][6].contains("请核对"), "{}", t.rows[1][6]);
        assert_eq!(t.rows[2][5], "");
        assert!(t.rows[2][6].starts_with('✗'));
        // another supplier: table untouched
        let mut g = Table { columns: vec!["Desc".into()], rows: vec![vec!["O.C. WHITE".into()]], ..Default::default() };
        annotate(&mut g, "GARDENIA BAKERIES");
        assert_eq!(g.columns.len(), 1);
    }
}
