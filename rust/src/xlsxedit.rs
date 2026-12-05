//! Edit cells of an existing .xlsx in place (Pro edition: the DynaMod 整理表).
//!
//! Only what is asked changes: the cells set here, the styles they need (new
//! cell formats appended to styles.xml), the sheet's dimension, and
//! "recalculate on open". Every other part of the file (formulas, formats,
//! validations, tables, other sheets) is copied byte for byte. Excel fills in
//! formula results when it opens the file (fullCalcOnLoad).

use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Read, Write};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

static ROW_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<row\b([^>]*?)(?:/>|>(.*?)</row>)").unwrap());
static CELL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<c\b([^>]*?)(?:/>|>(.*?)</c>)").unwrap());
static ATTR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"([\w:]+)\s*=\s*"([^"]*)""#).unwrap());
static T_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<t(?:\s[^>]*)?>(.*?)</t>|<t\s*/>").unwrap());
static RPH_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<rPh\b.*?</rPh>").unwrap());
static SI_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<si>(.*?)</si>|<si/>").unwrap());
static F_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<f\b([^>]*?)(?:/>|>(.*?)</f>)").unwrap());
static V_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<v>(.*?)</v>").unwrap());
static REF_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([A-Za-z]{1,3})(\d+)$").unwrap());
static COL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"<col\b[^>]*?/>"#).unwrap());

pub fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

pub fn xml_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(end) = tail.find(';').filter(|e| *e <= 10) else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let ent = &tail[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32),
            _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &tail[end + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// "AB" -> 28 (1-based).
pub fn col_index(letters: &str) -> u32 {
    letters.bytes().fold(0, |n, b| n * 26 + (b.to_ascii_uppercase() - b'A' + 1) as u32)
}

pub fn col_letters(mut n: u32) -> String {
    let mut s = vec![];
    while n > 0 {
        let r = (n - 1) % 26;
        s.push(b'A' + r as u8);
        n = (n - 1) / 26;
    }
    s.reverse();
    String::from_utf8(s).unwrap()
}

/// "B12" -> (12, 2).
pub fn parse_ref(r: &str) -> Option<(u32, u32)> {
    let c = REF_RE.captures(r)?;
    Some((c[2].parse().ok()?, col_index(&c[1])))
}

fn attrs(raw: &str) -> Vec<(String, String)> {
    ATTR_RE.captures_iter(raw).map(|c| (c[1].to_string(), c[2].to_string())).collect()
}

fn attrs_str(a: &[(String, String)]) -> String {
    a.iter().map(|(k, v)| format!(" {k}=\"{v}\"")).collect()
}

fn get_attr<'a>(a: &'a [(String, String)], k: &str) -> Option<&'a str> {
    a.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
}

fn set_attr(a: &mut Vec<(String, String)>, k: &str, v: &str) {
    match a.iter_mut().find(|(n, _)| n == k) {
        Some(x) => x.1 = v.to_string(),
        None => a.push((k.to_string(), v.to_string())),
    }
}

fn del_attr(a: &mut Vec<(String, String)>, k: &str) {
    a.retain(|(n, _)| n != k);
}

/// A cell's value as the sheet stores it.
#[derive(Clone, Debug, PartialEq)]
pub enum CellVal {
    Empty,
    Str(String),
    Num(f64),
    /// A formula (text without "="); empty for a shared-formula follower.
    Formula(String),
}

impl CellVal {
    pub fn is_empty(&self) -> bool {
        matches!(self, CellVal::Empty) || matches!(self, CellVal::Str(s) if s.is_empty())
    }
    pub fn text(&self) -> String {
        match self {
            CellVal::Empty => String::new(),
            CellVal::Str(s) => s.clone(),
            CellVal::Num(n) => crate::dynamod::fmt_num(*n),
            CellVal::Formula(f) => format!("={f}"),
        }
    }
}

/// What to put in a cell.
pub enum Put<'a> {
    Clear,
    Str(&'a str),
    Num(f64),
}

#[derive(Clone)]
struct Cell {
    attrs: Vec<(String, String)>,
    inner: String,
}

struct Row {
    attrs: Vec<(String, String)>,
    cells: BTreeMap<u32, Cell>,
}

pub struct Sheet {
    path: String,
    head: String,
    tail: String,
    rows: BTreeMap<u32, Row>,
    col_styles: HashMap<u32, String>,
    shared: Vec<String>,
    touched: bool,
}

impl Sheet {
    fn parse(path: &str, xml: &str, shared: Vec<String>) -> Result<Sheet, String> {
        let (head, body, tail) = if let Some(i) = xml.find("<sheetData/>") {
            (format!("{}<sheetData>", &xml[..i]), "", format!("</sheetData>{}", &xml[i + "<sheetData/>".len()..]))
        } else {
            let s = xml.find("<sheetData").ok_or("no sheetData")?;
            let open_end = s + xml[s..].find('>').ok_or("bad sheetData")? + 1;
            let e = xml.find("</sheetData>").ok_or("no </sheetData>")?;
            (xml[..open_end].to_string(), &xml[open_end..e], xml[e..].to_string())
        };
        let mut rows = BTreeMap::new();
        for rc in ROW_RE.captures_iter(body) {
            let ra = attrs(&rc[1]);
            let Some(rn) = get_attr(&ra, "r").and_then(|r| r.parse::<u32>().ok()) else { continue };
            let mut cells = BTreeMap::new();
            let mut next_col = 1;
            if let Some(inner) = rc.get(2) {
                for cc in CELL_RE.captures_iter(inner.as_str()) {
                    let mut ca = attrs(&cc[1]);
                    let col = match get_attr(&ca, "r").and_then(parse_ref) {
                        Some((_, c)) => c,
                        None => {
                            // a cell without r follows the previous one
                            set_attr(&mut ca, "r", &format!("{}{rn}", col_letters(next_col)));
                            next_col
                        }
                    };
                    next_col = col + 1;
                    cells.insert(col, Cell { attrs: ca, inner: cc.get(2).map_or(String::new(), |m| m.as_str().to_string()) });
                }
            }
            rows.insert(rn, Row { attrs: ra, cells });
        }
        let mut col_styles = HashMap::new();
        for m in COL_RE.find_iter(&head) {
            let a = attrs(m.as_str());
            if let (Some(min), Some(max), Some(st)) = (get_attr(&a, "min"), get_attr(&a, "max"), get_attr(&a, "style")) {
                if let (Ok(min), Ok(max)) = (min.parse::<u32>(), max.parse::<u32>()) {
                    for c in min..=max.min(min + 200) {
                        col_styles.insert(c, st.to_string());
                    }
                }
            }
        }
        Ok(Sheet { path: path.to_string(), head, tail, rows, col_styles, shared, touched: false })
    }

    /// Highest row number that has a row element (openpyxl's max_row).
    pub fn max_row(&self) -> u32 {
        self.rows.keys().next_back().copied().unwrap_or(1)
    }

    fn cell(&self, r: u32, c: u32) -> Option<&Cell> {
        self.rows.get(&r)?.cells.get(&c)
    }

    pub fn get(&self, reference: &str) -> CellVal {
        let Some((r, c)) = parse_ref(reference) else { return CellVal::Empty };
        let Some(cell) = self.cell(r, c) else { return CellVal::Empty };
        if let Some(f) = F_RE.captures(&cell.inner) {
            return CellVal::Formula(f.get(2).map(|m| xml_unescape(m.as_str())).unwrap_or_default());
        }
        let v = V_RE.captures(&cell.inner).map(|m| xml_unescape(&m[1]));
        match get_attr(&cell.attrs, "t") {
            Some("s") => v
                .and_then(|i| i.trim().parse::<usize>().ok())
                .and_then(|i| self.shared.get(i).cloned())
                .map_or(CellVal::Empty, CellVal::Str),
            Some("inlineStr") => CellVal::Str(text_of(&cell.inner)),
            Some("str") | Some("e") => v.map_or(CellVal::Empty, CellVal::Str),
            Some("b") => v.map_or(CellVal::Empty, |x| CellVal::Num(if x.trim() == "1" { 1.0 } else { 0.0 })),
            _ => match v {
                Some(x) => x.trim().parse::<f64>().map(CellVal::Num).unwrap_or(CellVal::Str(x)),
                None => CellVal::Empty,
            },
        }
    }

    /// The style index a cell has, or would get (row / column style).
    fn style_of(&self, r: u32, c: u32) -> String {
        if let Some(cell) = self.cell(r, c) {
            return get_attr(&cell.attrs, "s").unwrap_or("0").to_string();
        }
        if let Some(row) = self.rows.get(&r) {
            if get_attr(&row.attrs, "customFormat") == Some("1") {
                if let Some(s) = get_attr(&row.attrs, "s") {
                    return s.to_string();
                }
            }
        }
        self.col_styles.get(&c).cloned().unwrap_or_else(|| "0".into())
    }

    fn cell_mut(&mut self, r: u32, c: u32) -> &mut Cell {
        self.touched = true;
        let style = self.style_of(r, c);
        let row = self.rows.entry(r).or_insert_with(|| Row { attrs: vec![("r".into(), r.to_string())], cells: BTreeMap::new() });
        del_attr(&mut row.attrs, "spans"); // only a hint; stale once cells are added
        row.cells.entry(c).or_insert_with(|| {
            let mut a = vec![("r".to_string(), format!("{}{r}", col_letters(c)))];
            if style != "0" {
                a.push(("s".into(), style));
            }
            Cell { attrs: a, inner: String::new() }
        })
    }

    /// Set a value, keeping the cell's style.
    pub fn put(&mut self, reference: &str, v: Put) {
        let Some((r, c)) = parse_ref(reference) else { return };
        if matches!(v, Put::Clear) && self.cell(r, c).is_none() {
            return;
        }
        let cell = self.cell_mut(r, c);
        del_attr(&mut cell.attrs, "t");
        match v {
            Put::Clear => cell.inner.clear(),
            Put::Num(n) => cell.inner = format!("<v>{}</v>", crate::dynamod::fmt_num(n)),
            Put::Str(s) if s.is_empty() => cell.inner.clear(),
            Put::Str(s) => {
                cell.attrs.push(("t".into(), "inlineStr".into()));
                cell.inner = format!("<is><t xml:space=\"preserve\">{}</t></is>", xml_escape(s));
            }
        }
    }

    pub fn put_formula(&mut self, reference: &str, formula: &str, style: &str) {
        let Some((r, c)) = parse_ref(reference) else { return };
        let cell = self.cell_mut(r, c);
        del_attr(&mut cell.attrs, "t");
        if style == "0" {
            del_attr(&mut cell.attrs, "s");
        } else {
            set_attr(&mut cell.attrs, "s", style);
        }
        cell.inner = format!("<f>{}</f>", xml_escape(formula));
    }

    pub fn style(&self, reference: &str) -> String {
        parse_ref(reference).map_or("0".into(), |(r, c)| self.style_of(r, c))
    }

    pub fn set_style(&mut self, reference: &str, style: &str) {
        let Some((r, c)) = parse_ref(reference) else { return };
        let cell = self.cell_mut(r, c);
        set_attr(&mut cell.attrs, "s", style);
    }

    /// The formula in a cell as written at that cell: a shared-formula
    /// follower gets its leader's formula moved to it.
    pub fn formula_at(&self, reference: &str) -> Option<String> {
        let (r, c) = parse_ref(reference)?;
        let cell = self.cell(r, c)?;
        let f = F_RE.captures(&cell.inner)?;
        let fa = attrs(f.get(1).map_or("", |m| m.as_str()));
        let text = f.get(2).map(|m| xml_unescape(m.as_str())).unwrap_or_default();
        if !text.is_empty() {
            return Some(text);
        }
        if get_attr(&fa, "t") != Some("shared") {
            return None;
        }
        let si = get_attr(&fa, "si")?;
        for (rn, row) in &self.rows {
            for (cn, other) in &row.cells {
                let Some(of) = F_RE.captures(&other.inner) else { continue };
                let oa = attrs(of.get(1).map_or("", |m| m.as_str()));
                let otext = of.get(2).map(|m| xml_unescape(m.as_str())).unwrap_or_default();
                if get_attr(&oa, "t") == Some("shared") && get_attr(&oa, "si") == Some(si) && !otext.is_empty() {
                    return Some(move_formula(&otext, r as i64 - *rn as i64, c as i64 - *cn as i64));
                }
            }
        }
        None
    }

    fn to_xml(&self) -> String {
        let mut body = String::new();
        let (mut max_r, mut max_c) = (1u32, 1u32);
        for (rn, row) in &self.rows {
            if row.cells.is_empty() {
                body.push_str(&format!("<row{}/>", attrs_str(&row.attrs)));
                continue;
            }
            max_r = max_r.max(*rn);
            body.push_str(&format!("<row{}>", attrs_str(&row.attrs)));
            for (cn, cell) in &row.cells {
                max_c = max_c.max(*cn);
                if cell.inner.is_empty() {
                    body.push_str(&format!("<c{}/>", attrs_str(&cell.attrs)));
                } else {
                    body.push_str(&format!("<c{}>{}</c>", attrs_str(&cell.attrs), cell.inner));
                }
            }
            body.push_str("</row>");
        }
        let mut head = self.head.clone();
        if self.touched {
            static DIM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"<dimension ref="[^"]*"\s*/>"#).unwrap());
            head = DIM.replace(&head, format!(r#"<dimension ref="A1:{}{max_r}"/>"#, col_letters(max_c)).as_str()).into_owned();
        }
        format!("{head}{body}{}", self.tail)
    }
}

/// Text of an <si> / <is> item: its runs joined, phonetic hints left out.
fn text_of(xml: &str) -> String {
    let xml = RPH_RE.replace_all(xml, "");
    T_RE.captures_iter(&xml).map(|c| c.get(1).map(|m| xml_unescape(m.as_str())).unwrap_or_default()).collect()
}

/// Move a formula by (rows, cols): relative references shift, $-anchored
/// parts stay, text in quotes is left alone (openpyxl's Translator).
pub fn move_formula(f: &str, dr: i64, dc: i64) -> String {
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""(?:[^"]|"")*"|'(?:[^']|'')*'|(\$?)([A-Za-z]{1,3})(\$?)(\d+)"#).unwrap());
    let mut out = String::with_capacity(f.len() + 8);
    let mut last = 0;
    for c in TOKEN.captures_iter(f) {
        let m = c.get(0).unwrap();
        if c.get(2).is_none() {
            continue; // a quoted string or sheet name
        }
        let before = f[..m.start()].chars().next_back();
        let after = f[m.end()..].chars().next();
        let ident = |ch: Option<char>| ch.is_some_and(|ch| ch.is_alphanumeric() || ch == '_' || ch == '.');
        if ident(before) || ident(after) || after == Some('(') {
            continue; // part of a name or a function (LOG10, A1B ...)
        }
        let (dollar_c, letters, dollar_r, digits) = (&c[1], &c[2], &c[3], &c[4]);
        let mut col = col_index(letters) as i64;
        let mut row: i64 = digits.parse().unwrap_or(1);
        if dollar_c.is_empty() {
            col += dc;
        }
        if dollar_r.is_empty() {
            row += dr;
        }
        if col < 1 || row < 1 {
            continue;
        }
        out.push_str(&f[last..m.start()]);
        out.push_str(&format!("{dollar_c}{}{dollar_r}{row}", col_letters(col as u32)));
        last = m.end();
    }
    out.push_str(&f[last..]);
    out
}

/// Cell formats added to styles.xml: (base style, number format, fill) -> new index.
struct Styles {
    xml: String,
    added: HashMap<(String, Option<String>, Option<String>), String>,
}

impl Styles {
    fn section<'a>(&'a self, tag: &str) -> Option<(usize, usize, &'a str)> {
        let open = Regex::new(&format!(r"<{tag}[\s>]")).unwrap();
        let s = open.find(&self.xml)?.start();
        let close = format!("</{tag}>");
        let e = self.xml[s..].find(&close)? + s;
        let open_end = self.xml[s..].find('>')? + s + 1;
        Some((open_end, e, &self.xml[open_end..e]))
    }

    fn count_items(inner: &str, tag: &str) -> usize {
        let re = Regex::new(&format!(r"(?s)<{tag}\b[^>]*?(?:/>|>.*?</{tag}>)")).unwrap();
        re.find_iter(inner).count()
    }

    /// Append an item to a section and fix its count; returns the new item's index.
    fn append(&mut self, tag: &str, item_tag: &str, item: &str) -> usize {
        // an empty section written as <numFmts count="0" /> is opened up first
        let empty = Regex::new(&format!(r"<{tag}\b([^>]*?)\s*/>")).unwrap();
        if let Some(c) = empty.captures(&self.xml) {
            let (range, a) = (c.get(0).unwrap().range(), c[1].to_string());
            self.xml.replace_range(range, &format!("<{tag}{a}></{tag}>"));
        }
        if self.section(tag).is_none() {
            // a missing section (e.g. numFmts) goes first inside styleSheet
            let at = self.xml.find("<styleSheet").and_then(|s| self.xml[s..].find('>').map(|e| s + e + 1)).unwrap_or(0);
            self.xml.insert_str(at, &format!("<{tag} count=\"0\"></{tag}>"));
        }
        let (_, e, inner) = self.section(tag).unwrap();
        let n = Self::count_items(inner, item_tag);
        self.xml.insert_str(e, item);
        let s = Regex::new(&format!(r"<{tag}[\s>]")).unwrap().find(&self.xml).unwrap().start();
        let open_end = self.xml[s..].find('>').unwrap() + s;
        let open = &self.xml[s..open_end];
        let mut a = attrs(open);
        set_attr(&mut a, "count", &(n + 1).to_string());
        let new_open = format!("<{tag}{}", attrs_str(&a));
        self.xml.replace_range(s..open_end, &new_open);
        n
    }

    fn numfmt_id(&mut self, code: &str) -> u32 {
        match code {
            "General" => return 0,
            "0" => return 1,
            "0.00" => return 2,
            "#,##0" => return 3,
            "#,##0.00" => return 4,
            "@" => return 49,
            _ => {}
        }
        let mut max_id = 163;
        if let Some((_, _, inner)) = self.section("numFmts") {
            let re = Regex::new(r#"<numFmt\b[^>]*?/>"#).unwrap();
            for m in re.find_iter(inner) {
                let a = attrs(m.as_str());
                let id: u32 = get_attr(&a, "numFmtId").and_then(|v| v.parse().ok()).unwrap_or(0);
                if get_attr(&a, "formatCode").map(xml_unescape).as_deref() == Some(code) {
                    return id;
                }
                max_id = max_id.max(id);
            }
        }
        let id = max_id + 1;
        self.append("numFmts", "numFmt", &format!("<numFmt numFmtId=\"{id}\" formatCode=\"{}\"/>", xml_escape(code)));
        id
    }

    fn derive(&mut self, base: &str, numfmt: Option<&str>, fill_rgb: Option<&str>) -> String {
        let key = (base.to_string(), numfmt.map(str::to_string), fill_rgb.map(str::to_string));
        if let Some(s) = self.added.get(&key) {
            return s.clone();
        }
        let base_i: usize = base.parse().unwrap_or(0);
        let xf_re = Regex::new(r"(?s)<xf\b[^>]*?(?:/>|>.*?</xf>)").unwrap();
        let base_xf = self
            .section("cellXfs")
            .and_then(|(_, _, inner)| xf_re.find_iter(inner).nth(base_i).map(|m| m.as_str().to_string()))
            .unwrap_or_else(|| r#"<xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/>"#.to_string());
        let open_end = base_xf.find('>').unwrap();
        let self_closing = base_xf[..open_end].ends_with('/');
        let open = base_xf[3..if self_closing { open_end - 1 } else { open_end }].to_string();
        let rest = if self_closing { String::new() } else { base_xf[open_end + 1..].to_string() };
        let mut a = attrs(&open);
        if let Some(code) = numfmt {
            let id = self.numfmt_id(code);
            set_attr(&mut a, "numFmtId", &id.to_string());
            set_attr(&mut a, "applyNumberFormat", "1");
        }
        if let Some(rgb) = fill_rgb {
            let fill = format!(r#"<fill><patternFill patternType="solid"><fgColor rgb="{rgb}"/><bgColor indexed="64"/></patternFill></fill>"#);
            let id = self.append("fills", "fill", &fill);
            set_attr(&mut a, "fillId", &id.to_string());
            set_attr(&mut a, "applyFill", "1");
        }
        let xf = if self_closing { format!("<xf{}/>", attrs_str(&a)) } else { format!("<xf{}>{rest}", attrs_str(&a)) };
        let idx = self.append("cellXfs", "xf", &xf).to_string();
        self.added.insert(key, idx.clone());
        idx
    }
}

/// An open workbook: its files, and the sheets being edited.
pub struct Book {
    files: Vec<(String, Vec<u8>)>,
    sheets: Vec<Sheet>,
    styles: Option<Styles>,
    names: HashMap<String, String>,
}

impl Book {
    pub fn open(path: &Path) -> Result<Book, String> {
        let raw = std::fs::read(path).map_err(|e| e.to_string())?;
        Self::from_bytes(&raw)
    }

    pub fn from_bytes(raw: &[u8]) -> Result<Book, String> {
        let mut zip = zip::ZipArchive::new(Cursor::new(raw)).map_err(|e| e.to_string())?;
        let mut files = vec![];
        for i in 0..zip.len() {
            let mut f = zip.by_index(i).map_err(|e| e.to_string())?;
            let mut b = vec![];
            f.read_to_end(&mut b).map_err(|e| e.to_string())?;
            let name = f.name().map_err(|e| e.to_string())?.into_owned();
            files.push((name, b));
        }
        let mut book = Book { files, sheets: vec![], styles: None, names: HashMap::new() };
        book.names = book.sheet_paths()?;
        Ok(book)
    }

    /// The file names inside the .xlsx, in their order.
    pub fn file_names(&self) -> Vec<String> {
        self.files.iter().map(|(n, _)| n.clone()).collect()
    }

    pub fn file(&self, name: &str) -> Option<&[u8]> {
        self.files.iter().find(|(n, _)| n == name).map(|(_, b)| b.as_slice())
    }

    fn file_str(&self, name: &str) -> Option<String> {
        self.file(name).map(|b| String::from_utf8_lossy(b).into_owned())
    }

    fn set_file(&mut self, name: &str, data: Vec<u8>) {
        match self.files.iter_mut().find(|(n, _)| n == name) {
            Some(f) => f.1 = data,
            None => self.files.push((name.to_string(), data)),
        }
    }

    /// Sheet name -> part path ("xl/worksheets/sheet1.xml"), in workbook order.
    fn sheet_paths(&self) -> Result<HashMap<String, String>, String> {
        let wb = self.file_str("xl/workbook.xml").ok_or("not a workbook")?;
        let rels = self.file_str("xl/_rels/workbook.xml.rels").ok_or("not a workbook")?;
        let sheet_re = Regex::new(r"<sheet\b[^>]*?/?>").unwrap();
        let rel_re = Regex::new(r"<Relationship\b[^>]*?/?>").unwrap();
        let targets: HashMap<String, String> = rel_re
            .find_iter(&rels)
            .filter_map(|m| {
                let a = attrs(m.as_str());
                Some((get_attr(&a, "Id")?.to_string(), get_attr(&a, "Target")?.to_string()))
            })
            .collect();
        let mut out = HashMap::new();
        for m in sheet_re.find_iter(&wb) {
            let a = attrs(m.as_str());
            let (Some(name), Some(rid)) = (get_attr(&a, "name"), get_attr(&a, "r:id")) else { continue };
            let Some(t) = targets.get(rid) else { continue };
            let t = t.trim_start_matches('/');
            let p = if t.starts_with("xl/") { t.to_string() } else { format!("xl/{t}") };
            out.insert(xml_unescape(name), p);
        }
        Ok(out)
    }

    pub fn has_sheet(&self, name: &str) -> bool {
        self.names.contains_key(name)
    }

    fn shared_strings(&self) -> Vec<String> {
        let Some(sst) = self.file_str("xl/sharedStrings.xml") else { return vec![] };
        SI_RE.captures_iter(&sst).map(|c| c.get(1).map(|m| text_of(m.as_str())).unwrap_or_default()).collect()
    }

    /// Open a sheet for editing; returns its handle.
    pub fn sheet(&mut self, name: &str) -> Result<usize, String> {
        let path = self.names.get(name).cloned().ok_or_else(|| format!("no sheet {name}"))?;
        if let Some(i) = self.sheets.iter().position(|s| s.path == path) {
            return Ok(i);
        }
        let xml = self.file_str(&path).ok_or_else(|| format!("missing {path}"))?;
        let sh = Sheet::parse(&path, &xml, self.shared_strings())?;
        self.sheets.push(sh);
        Ok(self.sheets.len() - 1)
    }

    pub fn ws(&mut self, i: usize) -> &mut Sheet {
        &mut self.sheets[i]
    }

    pub fn ws_ref(&self, i: usize) -> &Sheet {
        &self.sheets[i]
    }

    /// A cell format based on `base` with a number format and/or a solid fill.
    pub fn derive_style(&mut self, base: &str, numfmt: Option<&str>, fill_rgb: Option<&str>) -> String {
        if self.styles.is_none() {
            let xml = self.file_str("xl/styles.xml").unwrap_or_default();
            self.styles = Some(Styles { xml, added: HashMap::new() });
        }
        self.styles.as_mut().unwrap().derive(base, numfmt, fill_rgb)
    }

    /// Set a cell's number format, keeping the rest of its format.
    pub fn number_format(&mut self, sheet: usize, reference: &str, code: &str) {
        let base = self.sheets[sheet].style(reference);
        let s = self.derive_style(&base, Some(code), None);
        self.sheets[sheet].set_style(reference, &s);
    }

    pub fn fill(&mut self, sheet: usize, reference: &str, rgb: &str) {
        let base = self.sheets[sheet].style(reference);
        let s = self.derive_style(&base, None, Some(rgb));
        self.sheets[sheet].set_style(reference, &s);
    }

    pub fn save(mut self, out: &Path) -> Result<(), String> {
        for i in 0..self.sheets.len() {
            if self.sheets[i].touched {
                let xml = self.sheets[i].to_xml();
                let p = self.sheets[i].path.clone();
                self.set_file(&p, xml.into_bytes());
            }
        }
        if let Some(st) = self.styles.take() {
            self.set_file("xl/styles.xml", st.xml.into_bytes());
        }
        // Excel works out every formula when it opens the file.
        if let Some(wb) = self.file_str("xl/workbook.xml") {
            let calc = Regex::new(r"<calcPr\b([^>]*?)/>").unwrap();
            let wb = if let Some(c) = calc.captures(&wb) {
                let mut a = attrs(&c[1]);
                set_attr(&mut a, "fullCalcOnLoad", "1");
                wb.replacen(&c[0], &format!("<calcPr{}/>", attrs_str(&a)), 1)
            } else {
                let at = ["<oleSize", "<customWorkbookViews", "<pivotCaches", "<smartTagPr", "<smartTagTypes", "<webPublishing", "<fileRecoveryPr", "<webPublishObjects", "<extLst", "</workbook>"]
                    .iter()
                    .filter_map(|t| wb.find(t))
                    .min()
                    .unwrap_or(wb.len());
                let mut w = wb.clone();
                w.insert_str(at, "<calcPr fullCalcOnLoad=\"1\"/>");
                w
            };
            self.set_file("xl/workbook.xml", wb.into_bytes());
        }
        write_zip(&self.files, out)
    }
}

/// Write files into a new .xlsx next to `out`, then move it into place.
pub fn write_zip(files: &[(String, Vec<u8>)], out: &Path) -> Result<(), String> {
    if let Some(p) = out.parent() {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let tmp = out.with_extension("tmp");
    {
        let f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        let mut z = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (n, data) in files {
            z.start_file(n.as_str(), opts).map_err(|e| e.to_string())?;
            z.write_all(data).map_err(|e| e.to_string())?;
        }
        z.finish().map_err(|e| e.to_string())?;
    }
    std::fs::rename(&tmp, out).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moves_relative_refs_only() {
        assert_eq!(move_formula(r#"IF(A2="","",SUMIF(明细!$F:$F,A2,明细!$Q:$Q))"#, 1, 0), r#"IF(A3="","",SUMIF(明细!$F:$F,A3,明细!$Q:$Q))"#);
        assert_eq!(move_formula("N2*IF(O2=\"\",1,O2)+$B$2+B$2", 3, 0), "N5*IF(O5=\"\",1,O5)+$B$2+B$2");
        assert_eq!(move_formula("LOG10(A2)&\"A2\"", 1, 0), "LOG10(A3)&\"A2\"");
        assert_eq!(move_formula("'Sheet A2'!B2", 1, 0), "'Sheet A2'!B3");
    }

    #[test]
    fn columns_round_trip() {
        for n in [1, 26, 27, 52, 703] {
            assert_eq!(col_index(&col_letters(n)), n);
        }
        assert_eq!(parse_ref("AB12"), Some((12, 28)));
    }

    #[test]
    fn unescapes() {
        assert_eq!(xml_unescape("a&amp;b&lt;&#x41;&#66;&quot;"), "a&b<AB\"");
    }
}
