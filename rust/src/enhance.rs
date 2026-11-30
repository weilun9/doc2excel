//! Photo clean-up before OCR / AI, in the spirit of document-scanner apps:
//!
//!   crop   find the sheet of paper and warp it flat (brightness and edge
//!          detectors; the largest plausible outline wins)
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

/// Corners of the large bright region (paper on a darker desk), or None.
pub fn bright_page_quad(img: &RgbImage) -> Option<Quad> {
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
    Some(to_quad(&approx).map(|(x, y)| (x / scale, y / scale)))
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
    match bright_page_quad(&img).and_then(|q| warp_quad(&img, &q)) {
        Some(w) => w,
        None => img,
    }
}

/// Four page corners from edges (white paper on a light desk, where a
/// brightness threshold sees no outline).
fn edge_quad(img: &RgbImage) -> Option<Quad> {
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
        if let Some(q) = best_quad(&contours, sh, sw) {
            return Some(q.map(|(x, y)| (x / scale, y / scale)));
        }
    }
    None
}

fn best_quad(contours: &[imageproc::contours::Contour<i32>], sh: f64, sw: f64) -> Option<Quad> {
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
                if plausible_page(&order(&q)) && contour_area(&approx).abs() > 0.9 * area {
                    return Some(q);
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

/// Warp the page flat. The LARGEST plausible outline of the two detectors
/// wins: the sheet is always the outermost quadrilateral.
fn crop(img: &RgbImage) -> Option<RgbImage> {
    let mut best: Option<(Quad, f64)> = None;
    for q in [bright_page_quad(img), edge_quad(img)].into_iter().flatten() {
        let o = order(&q);
        if !plausible_page(&o) {
            continue;
        }
        let a = quad_area(&o);
        if best.as_ref().is_none_or(|(_, ba)| a > *ba) {
            best = Some((q, a));
        }
    }
    warp_quad(img, &best?.0)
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
        let flat = flatten_page(img);
        assert!(flat.width() > 550 && flat.height() > 600);
        let (e, steps) = enhance(flat, OCR_BLACK);
        assert_eq!(steps, vec!["light"]);
        assert!(e.get_pixel(e.width() / 2, e.height() / 2)[0] > 240);
    }
}
