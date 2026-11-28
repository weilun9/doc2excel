//! Geometry-based table building from positioned OCR text.
//!
//! Every OCR box keeps its position, which lets us cancel small rotations,
//! use the table's header row as column anchors (a blank cell stays blank
//! instead of the next value sliding left) and glue wrapped description lines
//! back onto their row. A port of layout.py; keep the two in step.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Item {
    pub x0: f64,
    pub x1: f64,
    pub y0: f64,
    pub y1: f64,
    pub t: String,
    pub s: f64,
}

impl Item {
    fn yc(&self) -> f64 {
        (self.y0 + self.y1) / 2.0
    }
}

static HEAD_WORDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(no|item|items|code|description|desc|particulars|details|qty|quantity|unit|price|rate|amount|amt|total|disc|discount|tax|uom|date|debit|credit|balance|ref|reference|brand|model|sku)\b|品名|名称|数量|单价|金额|日期|摘要|借方|贷方|余额|规格|单位|编号|序号",
    )
    .unwrap()
});
static STOP_WORDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(sub\s*total|total|grand\s*total|net\s*total|amount\s*due|balance\s*due|tax|sst|gst|vat|rounding|合计|总计|小计|应付|税)").unwrap()
});
static NUM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^[-+(]?\s*(RM|\$|USD|MYR|S\$|€|£|¥)?\s*[\d][\d,]*(\.\d+)?\)?%?$").unwrap());

pub fn is_num(text: &str) -> bool {
    NUM.is_match(&text.replace(' ', ""))
}

pub fn median(mut v: Vec<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = v.len();
    Some(if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 })
}

/// OCR result [(quad, text, score)] -> boxes in page coordinates with the
/// page's average text angle removed.
pub fn items_from_ocr(result: &[([[f64; 2]; 4], String, f64)]) -> Vec<Item> {
    let mut raw = vec![];
    let mut angles = vec![];
    for (q, text, score) in result {
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        raw.push((q, text.to_string(), *score));
        let (dx, dy) = (q[1][0] - q[0][0], q[1][1] - q[0][1]);
        if dx > 3.0 * (q[3][1] - q[0][1]).abs() {
            // only wide boxes give a stable angle
            angles.push(dy.atan2(dx));
        }
    }
    let mut theta = if angles.len() >= 3 { median(angles).unwrap() } else { 0.0 };
    if theta.abs() < 0.15f64.to_radians() {
        theta = 0.0;
    }
    let (c, s) = ((-theta).cos(), (-theta).sin());
    raw.into_iter()
        .map(|(q, t, score)| {
            let xs: Vec<f64> = q.iter().map(|p| p[0] * c - p[1] * s).collect();
            let ys: Vec<f64> = q.iter().map(|p| p[0] * s + p[1] * c).collect();
            Item {
                x0: xs.iter().cloned().fold(f64::INFINITY, f64::min),
                x1: xs.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
                y0: ys.iter().cloned().fold(f64::INFINITY, f64::min),
                y1: ys.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
                t,
                s: (score * 1000.0).round() / 1000.0,
            }
        })
        .collect()
}

/// Cluster boxes into printed lines (sorted top to bottom, left to right).
pub fn group_lines(items: &[Item]) -> Vec<Vec<Item>> {
    if items.is_empty() {
        return vec![];
    }
    let mut med_h = median(items.iter().map(|i| i.y1 - i.y0).collect()).unwrap_or(10.0);
    if med_h == 0.0 {
        med_h = 10.0;
    }
    let mut its: Vec<&Item> = items.iter().collect();
    its.sort_by(|a, b| a.yc().partial_cmp(&b.yc()).unwrap());
    let mut lines: Vec<Vec<Item>> = vec![];
    for it in its {
        let yc = it.yc();
        if let Some(cur) = lines.last_mut() {
            let mean_y = cur.iter().map(Item::yc).sum::<f64>() / cur.len() as f64;
            if (yc - mean_y).abs() < 0.6 * med_h {
                cur.push(it.clone());
                continue;
            }
        }
        lines.push(vec![it.clone()]);
    }
    for ln in lines.iter_mut() {
        ln.sort_by(|a, b| a.x0.partial_cmp(&b.x0).unwrap());
    }
    lines
}

fn line_yc(line: &[Item]) -> f64 {
    line.iter().map(Item::yc).sum::<f64>() / line.len() as f64
}

fn overlap(a0: f64, a1: f64, b0: f64, b1: f64) -> f64 {
    (a1.min(b1) - a0.max(b0)).max(0.0)
}

fn header_score(lines: &[Vec<Item>], k: usize) -> f64 {
    let ln = &lines[k];
    if ln.len() < 3 || ln.iter().any(|i| is_num(&i.t)) {
        return -1.0;
    }
    let words = ln.iter().filter(|i| HEAD_WORDS.is_match(&i.t)).count();
    if words == 0 {
        return -1.0;
    }
    // how many following lines have >=2 boxes that sit under header boxes
    let spans: Vec<(f64, f64)> = ln.iter().map(|i| (i.x0, i.x1)).collect();
    let aligned = lines[k + 1..lines.len().min(k + 30)]
        .iter()
        .filter(|nxt| nxt.iter().filter(|it| spans.iter().any(|&(a, b)| overlap(it.x0, it.x1, a, b) > 0.0)).count() >= 2)
        .count();
    (words * 2 + aligned) as f64
}

/// Put each box of a line under the header column it overlaps most.
fn assign(line: &[Item], cols: &[(f64, f64)]) -> Vec<Vec<Item>> {
    let mut cells: Vec<Vec<Item>> = vec![vec![]; cols.len()];
    for it in line {
        let mut best: Option<usize> = None;
        let mut best_ov = 0.0;
        for (j, &(a, b)) in cols.iter().enumerate() {
            let ov = overlap(it.x0, it.x1, a, b);
            if ov > best_ov {
                best = Some(j);
                best_ov = ov;
            }
        }
        let best = best.unwrap_or_else(|| {
            // no overlap: nearest column centre (first one on a tie, like min())
            let xc = (it.x0 + it.x1) / 2.0;
            let mut bj = 0;
            let mut bd = f64::INFINITY;
            for (j, &(a, b)) in cols.iter().enumerate() {
                let d = (xc - (a + b) / 2.0).abs();
                if d < bd {
                    bd = d;
                    bj = j;
                }
            }
            bj
        });
        cells[best].push(it.clone());
    }
    cells
}

fn cjk(ch: char) -> bool {
    ('\u{3000}'..='\u{9fff}').contains(&ch)
}

/// Join boxes in the order given (line by line, left to right).
fn join(boxes: &[Item]) -> String {
    let mut out = String::new();
    for b in boxes {
        let t = &b.t;
        if !out.is_empty() {
            let last = out.chars().last().unwrap();
            let both_cjk = cjk(last) && t.chars().next().is_some_and(cjk);
            if !both_cjk {
                out.push(' ');
            }
        }
        out.push_str(t);
    }
    out
}

pub struct PageTable {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

/// The best header-anchored table on this page, or None if no header row is found.
pub fn build_table(items: &[Item]) -> Option<PageTable> {
    let lines = group_lines(items);
    if lines.len() < 3 {
        return None;
    }
    // max() over (score, k): the highest score, the LAST line on a tie.
    let mut best = f64::NEG_INFINITY;
    let mut hk = 0;
    for k in 0..lines.len() {
        let s = header_score(&lines, k);
        if s >= best {
            best = s;
            hk = k;
        }
    }
    if best < 3.0 {
        return None;
    }
    let below_end = lines.len().min(hk + 15);
    let header = header_cols(&lines[hk], &lines[(hk + 1).min(below_end)..below_end]);
    if header.len() < 3 {
        return None;
    }
    // Column spans: header box widened to meet its neighbours half-way into
    // the gap, so right-aligned numbers and long descriptions still overlap.
    let hs: Vec<(f64, f64)> = header.iter().map(|i| (i.x0, i.x1)).collect();
    let mut cols = vec![];
    for (j, &(a, b)) in hs.iter().enumerate() {
        let mut left = if j == 0 { a } else { (hs[j - 1].1 + a) / 2.0 };
        let mut right = if j == hs.len() - 1 { b } else { (b + hs[j + 1].0) / 2.0 };
        if j == 0 {
            left = a - (right - a);
        }
        if j == hs.len() - 1 {
            right = b + (b - left);
        }
        cols.push((left, right));
    }
    let columns: Vec<String> = header.iter().map(|i| i.t.clone()).collect();

    let gaps: Vec<f64> = ((hk + 1)..(lines.len().saturating_sub(1)).min(hk + 40))
        .map(|k| line_yc(&lines[k + 1]) - line_yc(&lines[k]))
        .collect();
    let med_gap = median(gaps).unwrap_or(40.0);
    let mut rows: Vec<Vec<Vec<Item>>> = vec![];
    let mut kinds: Vec<bool> = vec![]; // true = row, false = continuation
    let mut ys: Vec<f64> = vec![];
    let mut prev_y = line_yc(&header);
    for ln in &lines[hk + 1..] {
        let y = line_yc(ln);
        if y - prev_y > 3.2 * med_gap {
            break; // big vertical gap: table is over
        }
        if STOP_WORDS.is_match(&ln[0].t) && ln.len() <= 3 {
            break;
        }
        if !ln.iter().any(|it| overlap(it.x0, it.x1, cols[0].0, cols[cols.len() - 1].1) > 0.0) {
            break;
        }
        let cells = assign(ln, &cols);
        let has_num = ln.iter().any(|it| is_num(&it.t));
        let filled = cells.iter().filter(|c| !c.is_empty()).count();
        rows.push(cells);
        kinds.push(has_num || filled >= 2usize.max((cols.len() + 1) / 2));
        ys.push(y);
        prev_y = y;
    }
    if rows.is_empty() || !kinds.iter().any(|&k| k) {
        return None;
    }

    // Merge continuation lines into the row above (or below, for lines that
    // come before the first real row or sit clearly closer to the next row).
    let mut merged: Vec<Vec<Vec<Item>>> = vec![];
    let mut pending: Vec<Vec<Vec<Item>>> = vec![];
    for (idx, (cells, &is_row)) in rows.iter().zip(&kinds).enumerate() {
        if is_row {
            let mut row: Vec<Vec<Item>> = cells.clone();
            for p in &pending {
                for (j, c) in p.iter().enumerate() {
                    let mut joined = c.clone();
                    joined.extend(row[j].drain(..));
                    row[j] = joined;
                }
            }
            pending.clear();
            merged.push(row);
            continue;
        }
        let gap_up = if idx > 0 { ys[idx] - ys[idx - 1] } else { 1e9 };
        let gap_dn = if idx + 1 < ys.len() { ys[idx + 1] - ys[idx] } else { 1e9 };
        if !merged.is_empty() && gap_up <= gap_dn * 1.15 {
            let last = merged.last_mut().unwrap();
            for (j, c) in cells.iter().enumerate() {
                last[j].extend(c.iter().cloned());
            }
        } else {
            pending.push(cells.clone());
        }
    }
    let out_rows = merged.iter().map(|cells| cells.iter().map(|c| join(&reading_order(c))).collect()).collect();
    Some(PageTable { columns, rows: out_rows })
}

/// Split a line (sorted left to right) where the gap between boxes is wider
/// than ~1.6 characters: those gaps are column breaks.
fn close_groups(line: &[Item]) -> Vec<Vec<Item>> {
    let mut groups: Vec<Vec<Item>> = vec![vec![line[0].clone()]];
    for it in &line[1..] {
        let prev = groups.last().unwrap().last().unwrap();
        let cw_prev = (prev.x1 - prev.x0) / prev.t.chars().count().max(1) as f64;
        let cw_it = (it.x1 - it.x0) / it.t.chars().count().max(1) as f64;
        let cw = ((cw_prev + cw_it) / 2.0).max(1.0);
        if it.x0 - prev.x1 < 1.6 * cw {
            groups.last_mut().unwrap().push(it.clone());
        } else {
            groups.push(vec![it.clone()]);
        }
    }
    groups
}

/// Header boxes -> one box per column. Two close boxes are one heading
/// ("Unit" + "Price") unless the rows below show separate values under each.
fn header_cols(head: &[Item], below: &[Vec<Item>]) -> Vec<Item> {
    let separate = |a: &Item, b: &Item| -> bool {
        let (mut apart, mut span) = (0, 0);
        for ln in below {
            let ua: Vec<usize> = (0..ln.len()).filter(|&k| overlap(ln[k].x0, ln[k].x1, a.x0, a.x1) > 0.0).collect();
            let ub: Vec<usize> = (0..ln.len()).filter(|&k| overlap(ln[k].x0, ln[k].x1, b.x0, b.x1) > 0.0).collect();
            if ua.iter().any(|k| ub.contains(k)) {
                span += 1;
            } else if !ua.is_empty() && !ub.is_empty() {
                apart += 1;
            }
        }
        apart >= 1 && apart >= span
    };
    let mut cols: Vec<Vec<Item>> = vec![];
    for g in close_groups(head) {
        let mut cur = vec![g[0].clone()];
        for it in &g[1..] {
            if separate(&merge_boxes(&cur), it) {
                cols.push(std::mem::take(&mut cur));
                cur = vec![it.clone()];
            } else {
                cur.push(it.clone());
            }
        }
        cols.push(cur);
    }
    cols.iter().map(|c| merge_boxes(c)).collect()
}

/// Top-to-bottom, then left-to-right, for boxes that ended up in one cell
/// from different printed lines.
fn reading_order(boxes: &[Item]) -> Vec<Item> {
    let mut sorted: Vec<&Item> = boxes.iter().collect();
    sorted.sort_by(|a, b| a.yc().partial_cmp(&b.yc()).unwrap());
    let mut out: Vec<Vec<Item>> = vec![];
    for b in sorted {
        let (yc, h) = (b.yc(), b.y1 - b.y0);
        if let Some(grp) = out.last_mut() {
            let last = grp.last().unwrap();
            if (yc - last.yc()).abs() < 0.5 * h.max(last.y1 - last.y0) {
                grp.push(b.clone());
                continue;
            }
        }
        out.push(vec![b.clone()]);
    }
    out.into_iter()
        .flat_map(|mut g| {
            g.sort_by(|a, b| a.x0.partial_cmp(&b.x0).unwrap());
            g
        })
        .collect()
}

fn merge_boxes(g: &[Item]) -> Item {
    Item {
        x0: g.iter().map(|i| i.x0).fold(f64::INFINITY, f64::min),
        x1: g.iter().map(|i| i.x1).fold(f64::NEG_INFINITY, f64::max),
        y0: g.iter().map(|i| i.y0).fold(f64::INFINITY, f64::min),
        y1: g.iter().map(|i| i.y1).fold(f64::NEG_INFINITY, f64::max),
        t: join(g),
        s: g.iter().map(|i| i.s).fold(f64::INFINITY, f64::min),
    }
}

/// Plain rows of cells (for the AI prompt and the OCR text tab).
pub fn lines_to_rows(items: &[Item]) -> Vec<Vec<String>> {
    group_lines(items).iter().map(|ln| close_groups(ln).iter().map(|g| join(g)).collect()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn it(x0: f64, x1: f64, y: f64, t: &str) -> Item {
        Item { x0, x1, y0: y, y1: y + 20.0, t: t.into(), s: 0.9 }
    }

    #[test]
    fn header_anchored_table_keeps_blank_cells_and_wraps() {
        let items = vec![
            it(10.0, 150.0, 0.0, "Description"),
            it(300.0, 340.0, 0.0, "Qty"),
            it(400.0, 480.0, 0.0, "Amount"),
            it(10.0, 120.0, 40.0, "Copier paper"),
            it(310.0, 330.0, 40.0, "2"),
            it(420.0, 480.0, 40.0, "20.00"),
            it(10.0, 100.0, 62.0, "A4 80gsm"),
            it(10.0, 120.0, 100.0, "Stapler"),
            it(420.0, 480.0, 100.0, "5.00"),
        ];
        let t = build_table(&items).expect("table");
        assert_eq!(t.columns, vec!["Description", "Qty", "Amount"]);
        assert_eq!(t.rows[0], vec!["Copier paper A4 80gsm", "2", "20.00"]);
        assert_eq!(t.rows[1], vec!["Stapler", "", "5.00"]);
    }
}
