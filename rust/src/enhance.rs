//! Photo clean-up before OCR / AI, in the spirit of document-scanner apps:
//!
//!   crop   find the sheet of paper and warp it flat (brightness and edge
//!          detectors). An outline is used only when real edges lie under all
//!          four sides and no side cuts through print; of those the best
//!          supported wins. No convincing outline = no crop: a wrong crop is
//!          worse than none.
//!   light  remove shadows, uneven lighting and yellow paper: estimate the
//!          background per colour channel and divide it out (paper -> white,
//!          ink keeps its colour), then a white point and a gentle curve
//!
//! Every step is conservative and skipped when it does not apply, so a clean
//! scan comes out practically unchanged. A port of enhance.py / layout.py
//! (OpenCV there, imageproc here).

use image::imageops::{self, FilterType};
use image::{GrayImage, Luma, Rgb, RgbImage};
use imageproc::contours::{find_contours, BorderType};
use imageproc::distance_transform::Norm;
use imageproc::geometric_transformations::{warp_into, Border, Interpolation, Projection};
use imageproc::geometry::{approximate_polygon_dp, arc_length, contour_area, convex_hull};
use imageproc::point::Point;

pub const MAX_SIDE: u32 = 3200;
pub const WHITE_POINT: f32 = 235.0;
pub const GAMMA: f32 = 1.1;
/// Share of the ink pixels that ends up pure black: none for what OCR reads,
/// 0.7 for the picture shown to people (same crop and lighting).
pub const OCR_BLACK: f32 = 0.0;
pub const DISPLAY_BLACK: f32 = 0.7;

type Quad = [(f64, f64); 4];

// ---- checks every page outline must pass before the photo is warped ----
/// Side of the image the outline is checked on (the detectors' scale).
const CHECK_SIDE: u32 = 1000;
/// Bright region area / outline area: a real sheet fills its quadrilateral.
/// A receipt merged with a bright patch of desk squeezed into four corners
/// leaves parts outside and holes inside.
const MIN_FILL: f64 = 0.9;
const MAX_FILL: f64 = 1.1;
/// Share of the bright region's outline that must lie close to the quad,
/// "close" = OUTLINE_MARGIN of the quad's diagonal (at least 3 px).
const MIN_ON_OUTLINE: f64 = 0.9;
const OUTLINE_MARGIN: f64 = 0.015;
/// A side's points may be this far (px) from a Canny edge and still count:
/// blur, the closing of the bright mask and the polygon fit put the line a
/// few pixels off the real edge.
const EDGE_TOL: u8 = 4;
/// Share of a side that must lie on a real edge. Less means the side was
/// invented (e.g. drawn across the desk to close a blob).
const MIN_SIDE_SUPPORT: f64 = 0.6;
/// The ends of each side are skipped: corners are rounded / dog-eared.
const SIDE_END_SKIP: f64 = 0.08;
/// A side within this many px of the frame along its whole length is the
/// page running off the photo: accepted without an edge under it.
const BORDER_MARGIN: f64 = 3.0;
/// Corner refinement: each side snaps to the nearest edge pixel within this
/// many px of it, a line is fitted, and neighbouring lines meet in the new
/// corner. The detectors' corners can be 10+ px off (polygon fit of a
/// blurred mask, hull of widened edges).
const REFINE_BAND: i32 = 10;
/// Points farther than this from the first fitted line are dropped (a letter
/// or a shadow near the edge), then the line is fitted again.
const REFINE_RESIDUAL: f64 = 2.0;
/// A corner that would move more than this is not refined at all.
const REFINE_MAX_MOVE: f64 = 25.0;
/// Only the paper's own edge counts when snapping: just inside brighter, and
/// darker by this much all the way across PAPER_EDGE_OUT outside (a letter
/// near the edge is dark for a few px only, the desk keeps going).
const PAPER_EDGE_CONTRAST: f32 = 15.0;
const PAPER_EDGE_OUT: std::ops::RangeInclusive<i32> = 3..=12;
/// Print check: lines walked just inside each side (px). Text cut by the side
/// shows on all of them; a side a few px off the paper edge only on the
/// first (paper / desk flicker), so the fewest strokes found counts.
const INK_INSETS: [f64; 3] = [2.0, 5.0, 8.0];
/// ... counts pixels darker than this share of the paper's brightness ...
const INK_DARK: f32 = 0.6;
/// ... in short runs (a stroke crossed, not a long shadow or desk) ...
const INK_RUN_MAX: usize = 12;
/// ... and a side crossing more strokes than this cuts through text.
const MAX_INK_RUNS: usize = 4;

fn gray(img: &RgbImage) -> GrayImage {
    imageops::grayscale(img)
}

fn shrink_to(img: &RgbImage, side: u32, filter: FilterType) -> (RgbImage, f64) {
    let (w, h) = img.dimensions();
    let scale = side as f64 / w.max(h) as f64;
    if scale >= 1.0 {
        return (img.clone(), 1.0);
    }
    let (nw, nh) = (((w as f64) * scale) as u32, ((h as f64) * scale) as u32);
    (imageops::resize(img, nw.max(1), nh.max(1), filter), scale)
}

fn to_quad(pts: &[Point<i32>]) -> Quad {
    [0, 1, 2, 3].map(|k| (pts[k].x as f64, pts[k].y as f64))
}

fn is_convex(pts: &[Point<i32>]) -> bool {
    let n = pts.len();
    let mut sign = 0i64;
    for i in 0..n {
        let (a, b, c) = (pts[i], pts[(i + 1) % n], pts[(i + 2) % n]);
        let cross = (b.x - a.x) as i64 * (c.y - b.y) as i64 - (b.y - a.y) as i64 * (c.x - b.x) as i64;
        if cross != 0 {
            if sign != 0 && cross.signum() != sign {
                return false;
            }
            sign = cross.signum();
        }
    }
    true
}

/// Distance from p to the segment a-b.
fn seg_dist(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 { (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
    dist(p, (a.0 + t * dx, a.1 + t * dy))
}

/// Corners of the large bright region (paper on a darker desk), or None.
pub fn bright_page_quad(img: &RgbImage) -> Option<Quad> {
    bright_candidate(img).map(|(q, _)| q)
}

/// The bright region's quad and how well it fills it (region / quad area).
/// None when the region is not a quadrilateral.
fn bright_candidate(img: &RgbImage) -> Option<(Quad, f64)> {
    let (small, scale) = shrink_to(img, 1000, FilterType::Triangle);
    let g = imageproc::filter::gaussian_blur_f32(&gray(&small), 1.1);
    // Paper is the large bright region; Otsu separates it from the background.
    let level = imageproc::contrast::otsu_level(&g);
    let mask = imageproc::contrast::threshold(&g, level, imageproc::contrast::ThresholdType::Binary);
    let mask = imageproc::morphology::close(&mask, Norm::LInf, 7);
    let contours = find_contours::<i32>(&mask);
    let c = contours
        .iter()
        .filter(|c| c.border_type == BorderType::Outer && c.parent.is_none())
        .max_by(|a, b| contour_area(&a.points).abs().partial_cmp(&contour_area(&b.points).abs()).unwrap())?;
    let area = contour_area(&c.points).abs();
    let (sw, sh) = (small.width() as f64, small.height() as f64);
    if area < 0.25 * sh * sw || area > 0.97 * sh * sw {
        return None; // no page edge visible (already a scan) or page is tiny
    }
    let approx = approximate_polygon_dp(&c.points, 0.02 * arc_length(&c.points, true), true);
    if approx.len() != 4 || !is_convex(&approx) {
        return None;
    }
    let q = to_quad(&approx);
    let fill = area / quad_area(&q).max(1.0);
    if !(MIN_FILL..=MAX_FILL).contains(&fill) {
        return None;
    }
    // the region's outline must follow the quad, not wander off it
    let o = order(&q);
    let margin = (OUTLINE_MARGIN * dist(o[0], o[2]).max(dist(o[1], o[3]))).max(3.0);
    let near = c
        .points
        .iter()
        .filter(|p| {
            let p = (p.x as f64, p.y as f64);
            (0..4).any(|i| seg_dist(p, q[i], q[(i + 1) % 4]) <= margin)
        })
        .count();
    if (near as f64) < MIN_ON_OUTLINE * c.points.len() as f64 {
        return None;
    }
    Some((q.map(|(x, y)| (x / scale, y / scale)), fill.min(1.0 / fill)))
}

/// The photo at the checking scale: its grey levels and its edges (widened
/// by EDGE_TOL).
struct Checker {
    g: GrayImage,
    raw: GrayImage,
    edges: GrayImage,
    scale: f64,
}

/// A line through c with unit direction v.
type Line = ((f64, f64), (f64, f64));

/// Least-squares line through the points (principal axis).
fn fit_line(pts: &[(f64, f64)]) -> Option<Line> {
    if pts.len() < 2 {
        return None;
    }
    let n = pts.len() as f64;
    let c = (pts.iter().map(|p| p.0).sum::<f64>() / n, pts.iter().map(|p| p.1).sum::<f64>() / n);
    let (mut sxx, mut syy, mut sxy) = (0.0, 0.0, 0.0);
    for p in pts {
        let (dx, dy) = (p.0 - c.0, p.1 - c.1);
        sxx += dx * dx;
        syy += dy * dy;
        sxy += dx * dy;
    }
    let th = 0.5 * (2.0 * sxy).atan2(sxx - syy);
    Some((c, (th.cos(), th.sin())))
}

fn meet(l1: Line, l2: Line) -> Option<(f64, f64)> {
    let ((c1, v1), (c2, v2)) = (l1, l2);
    let cross = v1.0 * v2.1 - v1.1 * v2.0;
    if cross.abs() < 1e-6 {
        return None;
    }
    let s = ((c2.0 - c1.0) * v2.1 - (c2.1 - c1.1) * v2.0) / cross;
    Some((c1.0 + s * v1.0, c1.1 + s * v1.1))
}

impl Checker {
    fn new(img: &RgbImage) -> Checker {
        let (small, scale) = shrink_to(img, CHECK_SIDE, FilterType::Triangle);
        let g = gray(&small);
        let raw = imageproc::edges::canny(&g, 20.0, 60.0);
        let edges = imageproc::morphology::dilate(&raw, Norm::LInf, EDGE_TOL);
        Checker { g, raw, edges, scale }
    }

    fn is_edge(&self, p: (f64, f64)) -> bool {
        let (x, y) = (p.0.round(), p.1.round());
        x >= 0.0 && y >= 0.0 && x < self.raw.width() as f64 && y < self.raw.height() as f64 && self.raw.get_pixel(x as u32, y as u32)[0] > 0
    }

    /// An edge pixel where paper (inward, along `inn`) meets the background.
    fn paper_edge(&self, q: (f64, f64), inn: (f64, f64)) -> bool {
        if !self.is_edge(q) {
            return false;
        }
        let Some(inside) = self.px((q.0 + 3.0 * inn.0, q.1 + 3.0 * inn.1)) else { return false };
        PAPER_EDGE_OUT.clone().all(|k| match self.px((q.0 - k as f64 * inn.0, q.1 - k as f64 * inn.1)) {
            Some(g) => (g as f32) < inside as f32 - PAPER_EDGE_CONTRAST,
            None => true, // off the photo
        })
    }

    /// The paper's edge near the side a-b as a fitted line, or None when too
    /// little of it is found. A side on the frame stays where it is.
    fn side_line(&self, a: (f64, f64), b: (f64, f64), centre: (f64, f64)) -> Option<Line> {
        let len = dist(a, b);
        if len < 10.0 {
            return None;
        }
        let v = ((b.0 - a.0) / len, (b.1 - a.1) / len);
        if self.on_border(a, b) {
            return Some((a, v));
        }
        let mut nrm = (-v.1, v.0);
        let mid = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
        if (centre.0 - mid.0) * nrm.0 + (centre.1 - mid.1) * nrm.1 < 0.0 {
            nrm = (-nrm.0, -nrm.1); // pointing into the page
        }
        let n = len as usize;
        let mut pts = vec![];
        let mut tried = 0;
        for i in 0..=n {
            let t = i as f64 / n as f64;
            if !(0.1..=0.9).contains(&t) {
                continue;
            }
            tried += 1;
            let p = (a.0 + t * (b.0 - a.0), a.1 + t * (b.1 - a.1));
            // nearest edge pixel across the side
            'search: for d in 0..=REFINE_BAND {
                for s in [d, -d] {
                    let q = (p.0 + s as f64 * nrm.0, p.1 + s as f64 * nrm.1);
                    if self.paper_edge(q, nrm) {
                        pts.push(q);
                        break 'search;
                    }
                }
            }
        }
        if pts.len() * 2 < tried {
            // no edge: a side close to the frame is the page running off the photo
            return self.border_line(a, b, REFINE_BAND as f64);
        }
        let (c, w) = fit_line(&pts)?;
        let keep: Vec<_> = pts.iter().copied().filter(|p| ((p.0 - c.0) * -w.1 + (p.1 - c.1) * w.0).abs() <= REFINE_RESIDUAL).collect();
        if keep.len() * 2 < pts.len() {
            return Some((c, w));
        }
        fit_line(&keep)
    }

    /// The quad (full-size coordinates) with its corners moved onto the
    /// paper's edges (two passes: the second starts closer); unchanged where
    /// that is not possible.
    fn refine(&self, q: &Quad) -> Quad {
        let start = order(q).map(|(x, y)| (x * self.scale, y * self.scale));
        let mut o = start;
        for _ in 0..2 {
            let centre = (o.iter().map(|p| p.0).sum::<f64>() / 4.0, o.iter().map(|p| p.1).sum::<f64>() / 4.0);
            let lines: Vec<Option<Line>> = (0..4).map(|i| self.side_line(o[i], o[(i + 1) % 4], centre)).collect();
            let mut out = o;
            for i in 0..4 {
                // corner i is where side i-1 (into it) meets side i (out of it)
                let (Some(l1), Some(l2)) = (lines[(i + 3) % 4], lines[i]) else { return *q };
                match meet(l1, l2) {
                    Some(p) if dist(p, start[i]) <= REFINE_MAX_MOVE => out[i] = p,
                    _ => return *q,
                }
            }
            o = out;
        }
        o.map(|(x, y)| (x / self.scale, y / self.scale))
    }

    fn px(&self, p: (f64, f64)) -> Option<u8> {
        let (x, y) = (p.0.round(), p.1.round());
        if x < 0.0 || y < 0.0 || x >= self.g.width() as f64 || y >= self.g.height() as f64 {
            return None;
        }
        Some(self.g.get_pixel(x as u32, y as u32)[0])
    }

    fn on_border(&self, a: (f64, f64), b: (f64, f64)) -> bool {
        self.border_line(a, b, BORDER_MARGIN).is_some()
    }

    /// The frame edge the side a-b runs along (both ends within m px of it).
    fn border_line(&self, a: (f64, f64), b: (f64, f64), m: f64) -> Option<Line> {
        let (w, h) = ((self.g.width() - 1) as f64, (self.g.height() - 1) as f64);
        if a.0 <= m && b.0 <= m {
            Some(((0.0, 0.0), (0.0, 1.0)))
        } else if a.1 <= m && b.1 <= m {
            Some(((0.0, 0.0), (1.0, 0.0)))
        } else if a.0 >= w - m && b.0 >= w - m {
            Some(((w, 0.0), (0.0, 1.0)))
        } else if a.1 >= h - m && b.1 >= h - m {
            Some(((0.0, h), (1.0, 0.0)))
        } else {
            None
        }
    }

    /// Share of the side a-b (ends skipped) that lies on an edge.
    fn support(&self, a: (f64, f64), b: (f64, f64)) -> f64 {
        if self.on_border(a, b) {
            return 1.0;
        }
        let n = (dist(a, b) as usize).max(10);
        let (mut on, mut all) = (0, 0);
        for i in 0..=n {
            let t = i as f64 / n as f64;
            if !(SIDE_END_SKIP..=1.0 - SIDE_END_SKIP).contains(&t) {
                continue;
            }
            let p = (a.0 + t * (b.0 - a.0), a.1 + t * (b.1 - a.1));
            let (x, y) = (p.0.round().max(0.0) as u32, p.1.round().max(0.0) as u32);
            let (x, y) = (x.min(self.edges.width() - 1), y.min(self.edges.height() - 1));
            all += 1;
            if self.edges.get_pixel(x, y)[0] > 0 {
                on += 1;
            }
        }
        on as f64 / all.max(1) as f64
    }

    /// Brightness of the paper: a high percentile of points inside the quad.
    fn paper(&self, q: &Quad) -> f32 {
        let [tl, tr, br, bl] = *q;
        let mut v = vec![];
        for i in 1..20 {
            for j in 1..20 {
                let (u, w) = (i as f64 / 20.0, j as f64 / 20.0);
                let top = (tl.0 + u * (tr.0 - tl.0), tl.1 + u * (tr.1 - tl.1));
                let bot = (bl.0 + u * (br.0 - bl.0), bl.1 + u * (br.1 - bl.1));
                if let Some(g) = self.px((top.0 + w * (bot.0 - top.0), top.1 + w * (bot.1 - top.1))) {
                    v.push(g);
                }
            }
        }
        v.sort_unstable();
        v.get(v.len() * 4 / 5).copied().unwrap_or(255) as f32
    }

    /// Short dark runs (pen strokes, letters) crossed just inside the side a-b.
    fn ink_runs(&self, a: (f64, f64), b: (f64, f64), centre: (f64, f64), paper: f32) -> usize {
        INK_INSETS.iter().map(|&d| self.ink_runs_at(a, b, centre, paper, d)).min().unwrap_or(0)
    }

    fn ink_runs_at(&self, a: (f64, f64), b: (f64, f64), centre: (f64, f64), paper: f32, inset: f64) -> usize {
        let len = dist(a, b);
        if len < 1.0 {
            return 0;
        }
        // unit normal pointing into the page
        let (mut nx, mut ny) = (-(b.1 - a.1) / len, (b.0 - a.0) / len);
        let mid = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
        if (centre.0 - mid.0) * nx + (centre.1 - mid.1) * ny < 0.0 {
            (nx, ny) = (-nx, -ny);
        }
        let (mut runs, mut run, mut after_paper) = (0, 0usize, false);
        for i in 0..=len as usize {
            let t = i as f64 / len;
            let p = (a.0 + t * (b.0 - a.0) + inset * nx, a.1 + t * (b.1 - a.1) + inset * ny);
            let Some(g) = self.px(p) else { continue };
            if (g as f32) < INK_DARK * paper {
                run += 1;
            } else {
                if after_paper && (1..=INK_RUN_MAX).contains(&run) {
                    runs += 1; // paper, a short dark stroke, paper again
                }
                run = 0;
                after_paper = true;
            }
        }
        runs
    }

    /// None when the quad (full-size coordinates, any order) is not a page
    /// outline to trust; else the mean edge support of its sides.
    fn check(&self, q: &Quad) -> Option<f64> {
        let o = order(q).map(|(x, y)| (x * self.scale, y * self.scale));
        let centre = (o.iter().map(|p| p.0).sum::<f64>() / 4.0, o.iter().map(|p| p.1).sum::<f64>() / 4.0);
        let paper = self.paper(&o);
        let mut total = 0.0;
        for i in 0..4 {
            let (a, b) = (o[i], o[(i + 1) % 4]);
            let s = self.support(a, b);
            if s < MIN_SIDE_SUPPORT || (!self.on_border(a, b) && self.ink_runs(a, b, centre, paper) > MAX_INK_RUNS) {
                return None;
            }
            total += s;
        }
        Some(total / 4.0)
    }
}

fn dist(a: (f64, f64), b: (f64, f64)) -> f64 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

/// tl, tr, br, bl
fn order(q: &Quad) -> Quad {
    let s: Vec<f64> = q.iter().map(|p| p.0 + p.1).collect();
    let d: Vec<f64> = q.iter().map(|p| p.1 - p.0).collect();
    let argmin = |v: &[f64]| (0..4).min_by(|&a, &b| v[a].partial_cmp(&v[b]).unwrap()).unwrap();
    let argmax = |v: &[f64]| (0..4).max_by(|&a, &b| v[a].partial_cmp(&v[b]).unwrap().then(b.cmp(&a))).unwrap();
    [q[argmin(&s)], q[argmin(&d)], q[argmax(&s)], q[argmax(&d)]]
}

/// A photographed sheet: four distinct corners (tl, tr, br, bl), every corner
/// roughly square and opposite sides of similar length.
pub fn plausible_page(q: &Quad) -> bool {
    let mut uniq: Vec<(i64, i64)> = q.iter().map(|p| ((p.0 * 10.0).round() as i64, (p.1 * 10.0).round() as i64)).collect();
    uniq.sort();
    uniq.dedup();
    if uniq.len() < 4 {
        return false;
    }
    let sides: Vec<f64> = (0..4).map(|i| dist(q[(i + 1) % 4], q[i])).collect();
    let min = sides.iter().cloned().fold(f64::INFINITY, f64::min);
    if min < 1.0
        || sides[0].min(sides[2]) / sides[0].max(sides[2]) < 0.6
        || sides[1].min(sides[3]) / sides[1].max(sides[3]) < 0.6
    {
        return false;
    }
    for i in 0..4 {
        let p = q[i];
        let a = q[(i + 3) % 4];
        let b = q[(i + 1) % 4];
        let (ax, ay, bx, by) = (a.0 - p.0, a.1 - p.1, b.0 - p.0, b.1 - p.1);
        let cos = (ax * bx + ay * by) / ((ax * ax + ay * ay).sqrt() * (bx * bx + by * by).sqrt());
        if !(-0.45 < cos && cos < 0.45) {
            return false; // corner angle outside ~63..117 degrees
        }
    }
    true
}

/// Warp the four-cornered region to a straight rectangle. None for implausible shapes.
pub fn warp_quad(img: &RgbImage, q: &Quad) -> Option<RgbImage> {
    let [tl, tr, br, bl] = order(q);
    if !plausible_page(&[tl, tr, br, bl]) {
        return None;
    }
    let wid = dist(br, bl).max(dist(tr, tl)) as u32;
    let hei = dist(tr, br).max(dist(tl, bl)) as u32;
    if wid < 200 || hei < 200 || !(0.2 < wid as f64 / hei as f64 && (wid as f64 / hei as f64) < 5.0) {
        return None;
    }
    let f = |p: (f64, f64)| (p.0 as f32, p.1 as f32);
    let to = [(0.0, 0.0), ((wid - 1) as f32, 0.0), ((wid - 1) as f32, (hei - 1) as f32), (0.0, (hei - 1) as f32)];
    let proj = Projection::from_control_points([f(tl), f(tr), f(br), f(bl)], to)?;
    let mut out = RgbImage::new(wid, hei);
    warp_into(img, proj, Interpolation::Bicubic, Border::Constant(Rgb([255, 255, 255])), &mut out);
    Some(out)
}

/// If the photo shows a sheet of paper on a darker background, warp the
/// sheet flat (used right before OCR). Unchanged when no clear page is found.
pub fn flatten_page(img: RgbImage) -> RgbImage {
    let ck = Checker::new(&img);
    let q = bright_page_quad(&img).map(|q| ck.refine(&q)).filter(|q| plausible_page(&order(q)) && ck.check(q).is_some());
    match q.and_then(|q| warp_quad(&img, &q)) {
        Some(w) => w,
        None => img,
    }
}

/// Four page corners from edges (white paper on a light desk, where a
/// brightness threshold sees no outline).
/// The edge outline and how well it fills the shape it came from.
fn edge_candidate(img: &RgbImage) -> Option<(Quad, f64)> {
    let (small, scale) = shrink_to(img, 900, FilterType::Triangle);
    let g = gray(&small);
    let mut hist: Vec<u8> = g.as_raw().clone();
    hist.sort_unstable();
    let v = hist[hist.len() / 2] as f32;
    let (sw, sh) = (small.width() as f64, small.height() as f64);
    for (lo, hi) in [((0.66 * v).max(0.0), (1.33 * v).min(255.0)), (20.0, 60.0)] {
        let edges = imageproc::edges::canny(&g, lo, hi);
        let edges = imageproc::morphology::dilate(&edges, Norm::LInf, 2);
        let contours = find_contours::<i32>(&edges);
        if let Some((q, fill)) = best_quad(&contours, sh, sw) {
            return Some((q.map(|(x, y)| (x / scale, y / scale)), fill));
        }
    }
    None
}

fn best_quad(contours: &[imageproc::contours::Contour<i32>], sh: f64, sw: f64) -> Option<(Quad, f64)> {
    let mut hulls: Vec<(f64, Vec<Point<i32>>)> = contours
        .iter()
        .filter(|c| c.points.len() >= 3)
        .map(|c| {
            let h = convex_hull(c.points.clone());
            (contour_area(&h).abs(), h)
        })
        .collect();
    hulls.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
    for (area, hull) in hulls.into_iter().take(8) {
        if area < 0.25 * sh * sw {
            break;
        }
        if area > 0.97 * sh * sw {
            continue; // the photo frame itself
        }
        for eps in [0.02, 0.03, 0.045, 0.06] {
            let approx = approximate_polygon_dp(&hull, eps * arc_length(&hull, true), true);
            if approx.len() == 4 {
                let q = to_quad(&approx);
                let fill = contour_area(&approx).abs() / area;
                if plausible_page(&order(&q)) && fill > MIN_FILL {
                    return Some((q, fill.min(1.0 / fill)));
                }
                break;
            }
        }
    }
    None
}

fn quad_area(q: &Quad) -> f64 {
    let mut a = 0.0;
    for i in 0..4 {
        let (p, n) = (q[i], q[(i + 1) % 4]);
        a += p.0 * n.1 - n.0 * p.1;
    }
    (a / 2.0).abs()
}

/// The page outline to warp, or None. Each detector's outline must pass the
/// checks (real edge under every side, no side through print); of those the
/// best score wins: edge support x fill, the larger area breaking a tie.
/// Size alone is no reason: a bigger outline often has desk in it.
fn page_quad(img: &RgbImage) -> Option<Quad> {
    let checker = Checker::new(img);
    let mut best: Option<(Quad, f64, f64)> = None;
    for (q, fill) in [bright_candidate(img), edge_candidate(img)].into_iter().flatten() {
        let q = checker.refine(&q);
        let o = order(&q);
        if !plausible_page(&o) {
            continue;
        }
        let Some(support) = checker.check(&q) else { continue };
        let (score, a) = (support * fill, quad_area(&o));
        let better = match &best {
            None => true,
            Some((_, bs, ba)) => score > bs + 0.02 || ((score - bs).abs() <= 0.02 && a > *ba),
        };
        if better {
            best = Some((q, score, a));
        }
    }
    best.map(|b| b.0)
}

/// Warp the page flat; None when no outline is trusted (photo left as is).
fn crop(img: &RgbImage) -> Option<RgbImage> {
    warp_quad(img, &page_quad(img)?)
}

fn channel(img: &RgbImage, c: usize) -> GrayImage {
    GrayImage::from_fn(img.width(), img.height(), |x, y| Luma([img.get_pixel(x, y)[c]]))
}

/// Per-channel background (paper colour + shadows). Closing removes the ink
/// without inflating the background next to it.
fn background(img: &RgbImage) -> [Vec<f32>; 3] {
    let (w, h) = img.dimensions();
    let (small, _) = shrink_to(img, 800, FilterType::Triangle);
    let k = (((small.width().max(small.height()) as f64) / 40.0).round() as u32).max(9) | 1;
    let mask = imageproc::morphology::Mask::disk((k / 2) as u8);
    [0, 1, 2].map(|c| {
        let ch = channel(&small, c);
        let bg = imageproc::morphology::grayscale_close(&ch, &mask);
        let bg = imageproc::filter::median_filter(&bg, k, k);
        let bg = imageproc::filter::gaussian_blur_f32(&bg, k as f32 / 2.0);
        let full = imageops::resize(&bg, w, h, FilterType::CatmullRom);
        full.as_raw().iter().map(|&v| v as f32).collect()
    })
}

/// Paper -> pure white, ink -> darker; colours keep their hue.
fn light(img: &RgbImage, black: f32) -> RgbImage {
    let bg = background(img);
    let n = (img.width() * img.height()) as usize;
    let raw = img.as_raw();
    let mut f = vec![0f32; n * 3];
    for i in 0..n {
        for c in 0..3 {
            f[i * 3 + c] = (raw[i * 3 + c] as f32 * 255.0 / bg[c][i].max(24.0)).clamp(0.0, 255.0);
        }
    }
    let mut lo = 0.0f32;
    if black > 0.0 {
        let mut ink: Vec<f32> = (0..n).map(|i| (f[i * 3] + f[i * 3 + 1] + f[i * 3 + 2]) / 3.0).filter(|&g| g < 0.75 * WHITE_POINT).collect();
        if ink.len() as f64 > 0.001 * n as f64 {
            ink.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let pos = black as f64 * (ink.len() - 1) as f64;
            let (a, b) = (pos.floor() as usize, pos.ceil() as usize);
            lo = ink[a] + (ink[b] - ink[a]) * (pos - a as f64) as f32;
            lo = lo.min(0.6 * WHITE_POINT); // never treat light-grey paper detail as ink
        }
    }
    let span = 255.0 / (WHITE_POINT - lo).max(1.0);
    let out: Vec<u8> = f
        .iter()
        .map(|&v| {
            let v = ((v - lo) * span).clamp(0.0, 255.0);
            (255.0 * (v / 255.0).powf(GAMMA)).clamp(0.0, 255.0) as u8
        })
        .collect();
    RgbImage::from_raw(img.width(), img.height(), out).unwrap()
}

/// Page crop only, no lighting clean-up: for a vision model, which reads the
/// photo better with its real ink colours (blue-pen handwriting vs black print,
/// faint table lines) than with the background divided out.
pub fn crop_only(img: RgbImage) -> (RgbImage, Vec<String>) {
    if img.width().min(img.height()) < 50 {
        return (img, vec![]);
    }
    let (mut img, _) = shrink_to(&img, MAX_SIDE, FilterType::Triangle);
    let mut steps = vec![];
    if let Some(c) = crop(&img) {
        img = c;
        steps.push("crop".to_string());
    }
    (img, steps)
}

/// The lighting clean-up alone (for a page that was only cropped, when the
/// vision model fails and local OCR reads it instead).
pub fn light_only(img: &RgbImage) -> RgbImage {
    if img.width().min(img.height()) < 50 {
        return img.clone();
    }
    light(img, OCR_BLACK)
}

/// RGB image -> (enhanced image, steps applied).
pub fn enhance(img: RgbImage, black: f32) -> (RgbImage, Vec<String>) {
    if img.width().min(img.height()) < 50 {
        return (img, vec![]);
    }
    let mut steps = vec![];
    let (mut img, _) = shrink_to(&img, MAX_SIDE, FilterType::Triangle);
    if let Some(c) = crop(&img) {
        img = c;
        steps.push("crop".to_string());
    }
    img = light(&img, black);
    steps.push("light".to_string());
    (img, steps)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Look at real photos: D2X_CROP_IN="a.jpg;b.png" D2X_CROP_OUT=dir
    /// cargo test crop_photos -- --ignored --nocapture
    #[test]
    #[ignore]
    fn crop_photos() {
        let out = std::path::PathBuf::from(std::env::var("D2X_CROP_OUT").unwrap());
        for p in std::env::var("D2X_CROP_IN").unwrap().split(';') {
            let img = image::open(p).unwrap().to_rgb8();
            let (small, _) = shrink_to(&img, MAX_SIDE, FilterType::Triangle);
            let name = std::path::Path::new(p).file_stem().unwrap().to_string_lossy().into_owned();
            let ck = Checker::new(&small);
            for (k, c) in [("bright", bright_candidate(&small)), ("edge", edge_candidate(&small))] {
                let Some((q, fill)) = c else { println!("{name} {k}: none"); continue };
                let q = ck.refine(&q);
                let o = order(&q).map(|(x, y)| (x * ck.scale, y * ck.scale));
                let paper = ck.paper(&o);
                let cen = (o.iter().map(|p| p.0).sum::<f64>() / 4.0, o.iter().map(|p| p.1).sum::<f64>() / 4.0);
                let sides: Vec<String> = (0..4)
                    .map(|i| format!("{:.2}/{}", ck.support(o[i], o[(i + 1) % 4]), ck.ink_runs(o[i], o[(i + 1) % 4], cen, paper)))
                    .collect();
                println!("{name} {k}: fill={fill:.3} paper={paper} sides(support/ink)={sides:?} check={:?}", ck.check(&q));
            }
            let (c, steps) = crop_only(img);
            println!("  -> {steps:?} {}x{}", c.width(), c.height());
            c.save(out.join(format!("{name}.png"))).unwrap();
        }
    }

    fn inside(q: &Quad, p: (f64, f64)) -> bool {
        let o = order(q);
        (0..4).all(|i| {
            let (a, b) = (o[i], o[(i + 1) % 4]);
            (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0) >= 0.0
        })
    }

    /// Paint the quad (tl, tr, br, bl) with colour c.
    fn fill_quad(img: &mut RgbImage, q: &Quad, c: [u8; 3]) {
        for y in 0..img.height() {
            for x in 0..img.width() {
                if inside(q, (x as f64 + 0.5, y as f64 + 0.5)) {
                    img.put_pixel(x, y, Rgb(c));
                }
            }
        }
    }

    /// A grey desk with a little grain (fixed seed).
    fn desk(w: u32, h: u32, level: u8) -> RgbImage {
        let mut s: u32 = 12345;
        RgbImage::from_fn(w, h, |_, _| {
            s = s.wrapping_mul(1103515245).wrapping_add(12345);
            let v = (level as i32 + ((s >> 16) % 13) as i32 - 6) as u8;
            Rgb([v, v, v.saturating_sub(2)])
        })
    }

    /// Point at (u, v) in the page's own frame: u across the top edge from
    /// tl, v down the page, both in px.
    fn at(tl: (f64, f64), across: (f64, f64), u: f64, v: f64) -> (f64, f64) {
        (tl.0 + u * across.0 - v * across.1, tl.1 + u * across.1 + v * across.0)
    }

    /// Lines of "letters" (dark 4 x 9 px strokes) printed on a tilted page.
    /// Returns the stroke centres.
    fn print_text(img: &mut RgbImage, tl: (f64, f64), across: (f64, f64), width: f64, margin: f64, lines: &[f64]) -> Vec<(f64, f64)> {
        let mut pts = vec![];
        for &v in lines {
            let mut u = margin;
            while u < width - margin - 4.0 {
                for du in 0..4 {
                    for dv in 0..9 {
                        let p = at(tl, across, u + du as f64, v + dv as f64);
                        if p.0 >= 0.0 && p.1 >= 0.0 && (p.0 as u32) < img.width() && (p.1 as u32) < img.height() {
                            img.put_pixel(p.0 as u32, p.1 as u32, Rgb([30, 30, 35]));
                        }
                    }
                }
                pts.push(at(tl, across, u + 2.0, v + 4.5));
                u += if (u as i64 / 7) % 5 == 4 { 14.0 } else { 7.0 }; // letters and spaces
            }
        }
        pts
    }

    /// A long receipt on a grey desk, a little tilted, running off the bottom
    /// of the photo; a pen and a strip of tape lie beside it.
    fn receipt_scene(tape_touches: bool) -> (RgbImage, Quad, Vec<(f64, f64)>) {
        let (w, h) = (1000u32, 1400u32);
        let mut img = desk(w, h, 125);
        let tl = (380.0, 120.0);
        let width = 300.0;
        let across = (0.998, -0.0614); // unit vector along the top edge (~3.5 degrees)
        let down = 1400.0;
        let q = [tl, at(tl, across, width, 0.0), at(tl, across, width, down), at(tl, across, 0.0, down)];
        // tape first, so the receipt lies on top of it
        let tape_x = if tape_touches { 690.0 } else { 720.0 };
        fill_quad(&mut img, &[(tape_x, 480.0), (900.0, 470.0), (905.0, 560.0), (tape_x + 5.0, 570.0)], [250, 250, 248]);
        fill_quad(&mut img, &q, [238, 238, 232]);
        // pen: a dark bar on the desk
        fill_quad(&mut img, &[(150.0, 300.0), (160.0, 296.0), (310.0, 700.0), (300.0, 704.0)], [20, 20, 60]);
        let lines: Vec<f64> = [30.0, 45.0].into_iter().chain((0..40).map(|i| 90.0 + 30.0 * i as f64)).collect();
        let text = print_text(&mut img, tl, across, width, 16.0, &lines);
        let text = text.into_iter().filter(|p| p.1 < h as f64 - 2.0).collect();
        // where the page meets the bottom of the photo
        let bl = q[3];
        let cut = |a: (f64, f64), b: (f64, f64)| {
            let t = (h as f64 - 1.0 - a.1) / (b.1 - a.1);
            (a.0 + t * (b.0 - a.0), h as f64 - 1.0)
        };
        let truth = [q[0], q[1], cut(q[1], q[2]), cut(q[0], bl)];
        (img, truth, text)
    }

    /// A crop of the receipt scene is either none or the receipt itself:
    /// corners in place and every printed letter kept.
    fn crop_is_safe(img: &RgbImage, truth: &Quad, text: &[(f64, f64)]) -> Option<Quad> {
        let q = page_quad(img)?;
        let (o, t) = (order(&q), order(truth));
        for i in 0..4 {
            assert!(dist(o[i], t[i]) < 6.0, "corner {i}: {:?} vs {:?}", o[i], t[i]);
        }
        let lost: Vec<_> = text.iter().filter(|p| !inside(&q, **p)).collect();
        assert!(lost.is_empty(), "the crop cuts {} letters, e.g. {:?}", lost.len(), lost.first());
        Some(q)
    }

    #[test]
    fn long_receipt_on_a_grey_desk_is_cropped_right_or_not_at_all() {
        let (img, truth, text) = receipt_scene(false);
        crop_is_safe(&img, &truth, &text);
    }

    #[test]
    fn receipt_merged_with_a_bright_patch_is_not_squeezed_into_a_quad() {
        let (img, truth, text) = receipt_scene(true);
        // the bright blob is receipt + tape: not a quadrilateral
        if let Some((q, _)) = bright_candidate(&img) {
            assert!(Checker::new(&img).check(&q).is_none(), "blob quad accepted: {q:?}");
        }
        if let Some(q) = crop_is_safe(&img, &truth, &text) {
            assert!(!inside(&q, (850.0, 520.0)), "the tape is in the crop");
        }
    }

    #[test]
    fn a_side_through_the_print_or_across_the_desk_is_rejected() {
        let (img, truth, _) = receipt_scene(false);
        let ck = Checker::new(&img);
        assert!(ck.check(&truth).is_some(), "the real outline must pass");
        // the reported failure: the left side cuts diagonally through the
        // header, the right side runs over bare desk
        let bad = [(470.0, 110.0), (800.0, 90.0), (860.0, 1399.0), (470.0, 1399.0)];
        assert!(ck.check(&bad).is_none(), "skewed outline accepted");
        // left side through the print only
        let through = [(430.0, 117.0), truth[1], truth[2], (500.0, 1399.0)];
        assert!(ck.check(&through).is_none(), "outline through the text accepted");
        // right side across the desk only
        let wide = [truth[0], (820.0, 93.0), (890.0, 1399.0), truth[3]];
        assert!(ck.check(&wide).is_none(), "outline over the desk accepted");
    }

    #[test]
    fn a_printed_page_on_a_dark_desk_is_still_cropped() {
        let mut img = desk(1200, 1000, 45);
        let tl = (320.0, 110.0);
        let across = (0.9962, 0.0872); // 5 degrees
        let (width, down) = (560.0, 760.0);
        let q = [tl, at(tl, across, width, 0.0), at(tl, across, width, down), at(tl, across, 0.0, down)];
        fill_quad(&mut img, &q, [236, 236, 230]);
        let lines: Vec<f64> = (0..24).map(|i| 14.0 + 30.0 * i as f64).collect();
        print_text(&mut img, tl, across, width, 12.0, &lines); // print close to the edges
        let found = page_quad(&img).expect("page found");
        let (o, t) = (order(&found), order(&q));
        for i in 0..4 {
            assert!(dist(o[i], t[i]) < 6.0, "corner {i}: {:?} vs {:?}", o[i], t[i]);
        }
        let (_, steps) = enhance(img, OCR_BLACK);
        assert_eq!(steps, vec!["crop", "light"]);
    }

    #[test]
    fn finds_and_flattens_a_page_on_a_dark_desk() {
        let mut img = RgbImage::from_pixel(1200, 900, Rgb([40, 40, 40]));
        // a tilted bright quadrilateral
        let quad = [(300.0, 100.0), (900.0, 140.0), (860.0, 820.0), (260.0, 780.0)];
        for y in 0..900 {
            for x in 0..1200 {
                let p = (x as f64, y as f64);
                let inside = (0..4).all(|i| {
                    let (a, b) = (quad[i], quad[(i + 1) % 4]);
                    (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0) >= 0.0
                });
                if inside {
                    img.put_pixel(x, y, Rgb([235, 235, 230]));
                }
            }
        }
        let q = bright_page_quad(&img).expect("page found");
        let o = order(&q);
        assert!((o[0].0 - 300.0).abs() < 12.0 && (o[0].1 - 100.0).abs() < 12.0, "{o:?}");
        // refined onto the paper's edges: every corner within a few px
        let r = order(&Checker::new(&img).refine(&q));
        for (p, t) in r.iter().zip([(300.0, 100.0), (900.0, 140.0), (860.0, 820.0), (260.0, 780.0)]) {
            assert!(dist(*p, t) < 4.0, "{r:?}");
        }
        let flat = flatten_page(img);
        assert!(flat.width() > 550 && flat.height() > 600);
        let (e, steps) = enhance(flat, OCR_BLACK);
        assert_eq!(steps, vec!["light"]);
        assert!(e.get_pixel(e.width() / 2, e.height() / 2)[0] > 240);
    }
}
