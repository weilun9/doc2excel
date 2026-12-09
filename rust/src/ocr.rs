//! OCR: page images -> rows of cells (plus positioned boxes for layout.rs).
//!
//! Engines:
//!   * local    - PaddleOCR PP-OCRv4 models on ONNX Runtime, the same models
//!                and steps as RapidOCR (offline, default; reported as "rapidocr")
//!   * vision   - an OpenAI-compatible vision LLM (online, optional)
//!   * pdf-text - a PDF's own text layer, when it has one (no OCR needed)

use std::io::Cursor;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use base64::Engine as _;
use image::imageops::{self, FilterType};
use image::{Rgb, RgbImage};
use imageproc::geometric_transformations::{warp_into, Border, Interpolation, Projection};
use ndarray::{Array4, ArrayView2};
use ort::session::Session;
use ort::value::Tensor;
use serde_json::json;

use crate::layout::{self, Item};
use crate::structure::{self, OcrResult};
use crate::table::{normalize, Table};
use crate::{config, enhance, llm, pages};

pub const MAX_OCR_SIDE: u32 = 2600;

static DET_MODEL: &[u8] = include_bytes!("../models/ch_PP-OCRv4_det_infer.onnx");
static CLS_MODEL: &[u8] = include_bytes!("../models/ch_ppocr_mobile_v2.0_cls_infer.onnx");
static REC_MODEL: &[u8] = include_bytes!("../models/ch_PP-OCRv4_rec_infer.onnx");

struct Engine {
    det: Mutex<Session>,
    cls: Mutex<Session>,
    rec: Mutex<Session>,
    /// "blank" + the model's character list + " "
    chars: Vec<String>,
}

static ENGINE: OnceLock<Result<Engine, String>> = OnceLock::new();

/// Microsoft's official onnxruntime.dll (rust/fetch-onnxruntime.ps1), carried
/// inside the exe and loaded at run time. Not a static ONNX Runtime: the
/// prebuilt static library the `ort` crate downloads is compiled for AVX
/// CPUs, and its start-up code alone crashed the whole app (0xC000001D,
/// illegal instruction) on CPUs without AVX such as the Pentium G3260.
/// Microsoft's build picks AVX/AVX2 kernels at run time and also runs on
/// SSE-only CPUs (as the Python builds, which used it, did).
const ONNXRUNTIME_DLL: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/vendor/onnxruntime/onnxruntime.dll"));

fn engine() -> Result<&'static Engine, String> {
    ENGINE
        .get_or_init(|| {
            let dll = pages::unpack_dll("onnxruntime", ONNXRUNTIME_DLL).map_err(|e| format!("OCR engine: {e}"))?;
            let env = ort::init_from(&dll)
                .map_err(|e| format!("OCR engine: {e}"))?
                .with_name("doc2excel")
                .with_telemetry(false)
                .build()
                .map_err(|e| e.to_string())?;
            let load = |bytes: &[u8]| -> Result<Session, String> {
                Session::builder(&env).map_err(|e| e.to_string())?.commit_from_memory(bytes).map_err(|e| e.to_string())
            };
            let rec = load(REC_MODEL)?;
            let dict = rec.metadata().map_err(|e| e.to_string())?.custom("character").ok_or("model has no character list")?;
            let mut chars = vec!["blank".to_string()];
            chars.extend(dict.lines().map(str::to_string));
            chars.push(" ".into());
            Ok(Engine { det: Mutex::new(load(DET_MODEL)?), cls: Mutex::new(load(CLS_MODEL)?), rec: Mutex::new(rec), chars })
        })
        .as_ref()
        .map_err(|e| e.clone())
}

/// Load the models in the background so the first document is not slow.
pub fn warm_up() {
    let _ = engine();
}

// ---------------------------------------------------------------- geometry helpers
type Pt = (f64, f64);

fn convex_hull(mut pts: Vec<Pt>) -> Vec<Pt> {
    pts.sort_by(|a, b| a.partial_cmp(b).unwrap());
    pts.dedup();
    if pts.len() < 3 {
        return pts;
    }
    let cross = |o: Pt, a: Pt, b: Pt| (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0);
    let mut lower: Vec<Pt> = vec![];
    for &p in &pts {
        while lower.len() >= 2 && cross(lower[lower.len() - 2], lower[lower.len() - 1], p) <= 0.0 {
            lower.pop();
        }
        lower.push(p);
    }
    let mut upper: Vec<Pt> = vec![];
    for &p in pts.iter().rev() {
        while upper.len() >= 2 && cross(upper[upper.len() - 2], upper[upper.len() - 1], p) <= 0.0 {
            upper.pop();
        }
        upper.push(p);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

/// Minimum-area rectangle: (corner points, short side, long side).
fn min_area_rect(pts: &[Pt]) -> ([Pt; 4], f64, f64) {
    let hull = convex_hull(pts.to_vec());
    if hull.len() < 3 {
        let (x0, x1) = hull.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |a, p| (a.0.min(p.0), a.1.max(p.0)));
        let (y0, y1) = hull.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |a, p| (a.0.min(p.1), a.1.max(p.1)));
        let (w, h) = (x1 - x0, y1 - y0);
        return ([(x0, y0), (x1, y0), (x1, y1), (x0, y1)], w.min(h), w.max(h));
    }
    let mut best = (f64::INFINITY, [(0.0, 0.0); 4], 0.0, 0.0);
    for i in 0..hull.len() {
        let (a, b) = (hull[i], hull[(i + 1) % hull.len()]);
        let len = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
        if len == 0.0 {
            continue;
        }
        let (ux, uy) = ((b.0 - a.0) / len, (b.1 - a.1) / len);
        let (vx, vy) = (-uy, ux);
        let (mut u0, mut u1, mut v0, mut v1) = (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY);
        for p in &hull {
            let u = p.0 * ux + p.1 * uy;
            let v = p.0 * vx + p.1 * vy;
            u0 = u0.min(u);
            u1 = u1.max(u);
            v0 = v0.min(v);
            v1 = v1.max(v);
        }
        let area = (u1 - u0) * (v1 - v0);
        if area < best.0 {
            let c = |u: f64, v: f64| (u * ux + v * vx, u * uy + v * vy);
            best = (area, [c(u0, v0), c(u1, v0), c(u1, v1), c(u0, v1)], u1 - u0, v1 - v0);
        }
    }
    let (_, corners, w, h) = best;
    (corners, w.min(h), w.max(h))
}

/// RapidOCR's get_mini_boxes ordering: tl, tr, br, bl from x-sorted corners.
fn mini_box(corners: [Pt; 4]) -> [Pt; 4] {
    let mut p = corners.to_vec();
    p.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    let (i1, i4) = if p[1].1 > p[0].1 { (0, 1) } else { (1, 0) };
    let (i2, i3) = if p[3].1 > p[2].1 { (2, 3) } else { (3, 2) };
    [p[i1], p[i2], p[i3], p[i4]]
}

fn polygon_area_perimeter(q: &[Pt; 4]) -> (f64, f64) {
    let (mut a, mut l) = (0.0, 0.0);
    for i in 0..4 {
        let (p, n) = (q[i], q[(i + 1) % 4]);
        a += p.0 * n.1 - n.0 * p.1;
        l += ((n.0 - p.0).powi(2) + (n.1 - p.1).powi(2)).sqrt();
    }
    ((a / 2.0).abs(), l)
}

/// Grow a rectangle by `d` on every side (what the round-joined offset of a
/// rectangle comes to once its minimum-area rectangle is taken again).
fn grow(q: &[Pt; 4], d: f64) -> [Pt; 4] {
    let c = ((q[0].0 + q[2].0) / 2.0, (q[0].1 + q[2].1) / 2.0);
    let ex = |a: Pt, b: Pt| {
        let l = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt().max(1e-9);
        ((b.0 - a.0) / l, (b.1 - a.1) / l, l)
    };
    let (ux, uy, w) = ex(q[0], q[1]);
    let (vx, vy, h) = ex(q[1], q[2]);
    let (hw, hh) = (w / 2.0 + d, h / 2.0 + d);
    let p = |su: f64, sv: f64| (c.0 + su * hw * ux + sv * hh * vx, c.1 + su * hw * uy + sv * hh * vy);
    [p(-1.0, -1.0), p(1.0, -1.0), p(1.0, 1.0), p(-1.0, 1.0)]
}

fn point_in_poly(x: f64, y: f64, q: &[Pt; 4]) -> bool {
    // on or inside a convex quad (cv2.fillPoly includes the outline)
    let mut sign = 0.0f64;
    for i in 0..4 {
        let (a, b) = (q[i], q[(i + 1) % 4]);
        let c = (b.0 - a.0) * (y - a.1) - (b.1 - a.1) * (x - a.0);
        if c.abs() < 1e-9 {
            continue;
        }
        if sign == 0.0 {
            sign = c.signum();
        } else if c.signum() != sign {
            return false;
        }
    }
    true
}

fn box_score(pred: &ArrayView2<f32>, q: &[Pt; 4]) -> f64 {
    let (h, w) = (pred.nrows() as i64, pred.ncols() as i64);
    let xs = q.iter().map(|p| p.0);
    let ys = q.iter().map(|p| p.1);
    let x0 = (xs.clone().fold(f64::INFINITY, f64::min).floor() as i64).clamp(0, w - 1);
    let x1 = (xs.fold(f64::NEG_INFINITY, f64::max).ceil() as i64).clamp(0, w - 1);
    let y0 = (ys.clone().fold(f64::INFINITY, f64::min).floor() as i64).clamp(0, h - 1);
    let y1 = (ys.fold(f64::NEG_INFINITY, f64::max).ceil() as i64).clamp(0, h - 1);
    let qi: [Pt; 4] = q.map(|p| (p.0.trunc(), p.1.trunc())); // fillPoly takes int32 points
    let (mut sum, mut n) = (0.0f64, 0usize);
    for y in y0..=y1 {
        for x in x0..=x1 {
            if point_in_poly(x as f64, y as f64, &qi) {
                sum += pred[[y as usize, x as usize]] as f64;
                n += 1;
            }
        }
    }
    if n == 0 { 0.0 } else { sum / n as f64 }
}

/// Integer contours of a binary mask (all of them, like cv2.RETR_LIST).
fn contours(mask: &image::GrayImage) -> Vec<Vec<Pt>> {
    imageproc::contours::find_contours::<i32>(mask)
        .into_iter()
        .map(|c| c.points.iter().map(|p| (p.x as f64, p.y as f64)).collect())
        .collect()
}

/// cv2.resize(..., INTER_LINEAR): bilinear with half-pixel centres and no
/// anti-aliasing. The models were trained on images resized this way; an
/// area filter blurs thin strokes and costs characters and spaces.
pub fn resize_rgb(img: &RgbImage, w: u32, h: u32) -> RgbImage {
    let (w, h) = (w.max(1), h.max(1));
    if img.dimensions() == (w, h) {
        return img.clone();
    }
    let (sw, sh) = img.dimensions();
    let (fx, fy) = (sw as f32 / w as f32, sh as f32 / h as f32);
    let src = img.as_raw();
    let taps = |d: u32, f: f32, n: u32| -> (usize, usize, f32) {
        let s = ((d as f32 + 0.5) * f - 0.5).max(0.0);
        let i0 = (s.floor() as u32).min(n - 1);
        let i1 = (i0 + 1).min(n - 1);
        (i0 as usize, i1 as usize, s - i0 as f32)
    };
    let xs: Vec<_> = (0..w).map(|x| taps(x, fx, sw)).collect();
    let mut out = vec![0u8; (w * h * 3) as usize];
    for y in 0..h {
        let (y0, y1, wy) = taps(y, fy, sh);
        for (x, &(x0, x1, wx)) in xs.iter().enumerate() {
            for c in 0..3 {
                let p = |yy: usize, xx: usize| src[(yy * sw as usize + xx) * 3 + c] as f32;
                let top = p(y0, x0) * (1.0 - wx) + p(y0, x1) * wx;
                let bot = p(y1, x0) * (1.0 - wx) + p(y1, x1) * wx;
                out[(y as usize * w as usize + x) * 3 + c] = (top * (1.0 - wy) + bot * wy).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    RgbImage::from_raw(w, h, out).unwrap()
}

fn round32(v: f64) -> u32 {
    ((v / 32.0).round() * 32.0) as u32
}

// ---------------------------------------------------------------- detection
fn detect(e: &Engine, img: &RgbImage) -> Result<Vec<[Pt; 4]>, String> {
    let (w, h) = img.dimensions();
    // limit_type "min", limit_side_len 736
    let ratio = if w.min(h) < 736 { 736.0 / w.min(h) as f64 } else { 1.0 };
    let rw = round32((w as f64 * ratio).trunc());
    let rh = round32((h as f64 * ratio).trunc());
    if rw == 0 || rh == 0 {
        return Ok(vec![]);
    }
    let resized = resize_rgb(img, rw, rh);
    let mut input = Array4::<f32>::zeros((1, 3, rh as usize, rw as usize));
    for (x, y, p) in resized.enumerate_pixels() {
        for c in 0..3 {
            input[[0, c, y as usize, x as usize]] = (p[c] as f32 / 255.0 - 0.5) / 0.5;
        }
    }
    let mut det = e.det.lock().unwrap();
    let out = det.run(ort::inputs![Tensor::from_array(input).map_err(|e| e.to_string())?]).map_err(|e| e.to_string())?;
    let arr = out[0].try_extract_array::<f32>().map_err(|e| e.to_string())?;
    let shape = arr.shape().to_vec();
    let (ph, pw) = (shape[2], shape[3]);
    let pred = arr.to_shape((ph, pw)).map_err(|e| e.to_string())?.to_owned();
    drop(out);
    drop(det);
    let pred = pred.view();

    // threshold 0.3, then 2x2 dilation
    let mut mask = image::GrayImage::new(pw as u32, ph as u32);
    for y in 0..ph {
        for x in 0..pw {
            let on = |yy: usize, xx: usize| pred[[yy, xx]] > 0.3;
            let v = on(y, x) || (x > 0 && on(y, x - 1)) || (y > 0 && on(y - 1, x)) || (x > 0 && y > 0 && on(y - 1, x - 1));
            if v {
                mask.put_pixel(x as u32, y as u32, image::Luma([255]));
            }
        }
    }
    let mut boxes = vec![];
    for c in contours(&mask).into_iter().take(1000) {
        let (corners, sside, _) = min_area_rect(&c);
        if sside < 3.0 {
            continue;
        }
        let pts = mini_box(corners);
        if box_score(&pred, &pts) < 0.5 {
            continue;
        }
        let (area, perim) = polygon_area_perimeter(&pts);
        let grown = grow(&pts, area * 1.6 / perim.max(1e-9));
        let (corners2, sside2, _) = min_area_rect(&grown);
        if sside2 < 5.0 {
            continue;
        }
        let b = mini_box(corners2).map(|p| {
            (
                (p.0 / pw as f64 * w as f64).round().clamp(0.0, w as f64),
                (p.1 / ph as f64 * h as f64).round().clamp(0.0, h as f64),
            )
        });
        // order_points_clockwise + clip + size filter
        let mut xs = b.to_vec();
        xs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        let mut left = [xs[0], xs[1]];
        let mut right = [xs[2], xs[3]];
        left.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
        right.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
        let q = [left[0], right[0], right[1], left[1]]
            .map(|p| (p.0.clamp(0.0, (w - 1) as f64).trunc(), p.1.clamp(0.0, (h - 1) as f64).trunc()));
        let d = |a: Pt, b: Pt| ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt();
        if d(q[0], q[1]) as i64 <= 3 || d(q[0], q[3]) as i64 <= 3 {
            continue;
        }
        boxes.push(q);
    }
    // top to bottom, then left to right for boxes on one line
    boxes.sort_by(|a, b| (a[0].1, a[0].0).partial_cmp(&(b[0].1, b[0].0)).unwrap());
    for i in 0..boxes.len().saturating_sub(1) {
        let mut j = i as i64;
        while j >= 0 {
            let ju = j as usize;
            if (boxes[ju + 1][0].1 - boxes[ju][0].1).abs() < 10.0 && boxes[ju + 1][0].0 < boxes[ju][0].0 {
                boxes.swap(ju, ju + 1);
                j -= 1;
            } else {
                break;
            }
        }
    }
    Ok(boxes)
}

fn crop_box(img: &RgbImage, q: &[Pt; 4]) -> RgbImage {
    let d = |a: Pt, b: Pt| ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt();
    let w = d(q[0], q[1]).max(d(q[2], q[3])) as u32;
    let h = d(q[0], q[3]).max(d(q[1], q[2])) as u32;
    let (w, h) = (w.max(1), h.max(1));
    let f = |p: Pt| (p.0 as f32, p.1 as f32);
    let mut out = RgbImage::new(w, h);
    if let Some(proj) = Projection::from_control_points(q.map(f), [(0.0, 0.0), (w as f32, 0.0), (w as f32, h as f32), (0.0, h as f32)]) {
        warp_into(img, proj, Interpolation::Bicubic, Border::Replicate, &mut out);
    }
    if h as f64 / w as f64 >= 1.5 {
        out = imageops::rotate270(&out); // np.rot90: counter-clockwise
    }
    out
}

/// Resize to height 48 keeping the aspect ratio, normalise, pad to `width`.
fn norm_line(img: &RgbImage, width: usize, batch: &mut Array4<f32>, n: usize) {
    let (w, h) = img.dimensions();
    let ratio = w as f64 / h as f64;
    let rw = ((48.0 * ratio).ceil() as usize).min(width).max(1);
    let r = resize_rgb(img, rw as u32, 48);
    for (x, y, p) in r.enumerate_pixels() {
        for c in 0..3 {
            batch[[n, c, y as usize, x as usize]] = (p[c] as f32 / 255.0 - 0.5) / 0.5;
        }
    }
}

fn order_by_ratio(imgs: &[RgbImage]) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..imgs.len()).collect();
    let r = |i: usize| imgs[i].width() as f64 / imgs[i].height() as f64;
    idx.sort_by(|&a, &b| r(a).partial_cmp(&r(b)).unwrap());
    idx
}

/// Turn text lines the classifier sees upside down (label "180", score > 0.9).
fn classify(e: &Engine, imgs: &mut [RgbImage]) -> Result<(), String> {
    let idx = order_by_ratio(imgs);
    for chunk in idx.chunks(6) {
        let mut batch = Array4::<f32>::zeros((chunk.len(), 3, 48, 192));
        for (n, &i) in chunk.iter().enumerate() {
            norm_line(&imgs[i], 192, &mut batch, n);
        }
        let mut cls = e.cls.lock().unwrap();
        let out = cls.run(ort::inputs![Tensor::from_array(batch).map_err(|e| e.to_string())?]).map_err(|e| e.to_string())?;
        let probs = out[0].try_extract_array::<f32>().map_err(|e| e.to_string())?;
        for (n, &i) in chunk.iter().enumerate() {
            let (p0, p1) = (probs[[n, 0]], probs[[n, 1]]);
            if p1 > p0 && p1 > 0.9 {
                imgs[i] = imageops::rotate180(&imgs[i]);
            }
        }
    }
    Ok(())
}

fn recognize(e: &Engine, imgs: &[RgbImage]) -> Result<Vec<(String, f64)>, String> {
    let idx = order_by_ratio(imgs);
    let mut res = vec![(String::new(), 0.0); imgs.len()];
    for chunk in idx.chunks(6) {
        let mut max_ratio = 320.0 / 48.0;
        for &i in chunk {
            max_ratio = f64::max(max_ratio, imgs[i].width() as f64 / imgs[i].height() as f64);
        }
        let width = (48.0 * max_ratio) as usize;
        let mut batch = Array4::<f32>::zeros((chunk.len(), 3, 48, width));
        for (n, &i) in chunk.iter().enumerate() {
            norm_line(&imgs[i], width, &mut batch, n);
        }
        let mut rec = e.rec.lock().unwrap();
        let out = rec.run(ort::inputs![Tensor::from_array(batch).map_err(|e| e.to_string())?]).map_err(|e| e.to_string())?;
        let probs = out[0].try_extract_array::<f32>().map_err(|e| e.to_string())?;
        let shape = probs.shape().to_vec();
        let (steps, classes) = (shape[1], shape[2]);
        for (n, &i) in chunk.iter().enumerate() {
            let mut text = String::new();
            let mut confs = vec![];
            let mut prev = usize::MAX;
            for t in 0..steps {
                let (mut best, mut bp) = (0usize, f32::NEG_INFINITY);
                for c in 0..classes {
                    let p = probs[[n, t, c]];
                    if p > bp {
                        bp = p;
                        best = c;
                    }
                }
                if best != 0 && best != prev {
                    if let Some(ch) = e.chars.get(best) {
                        text.push_str(ch);
                    }
                    confs.push(bp as f64);
                }
                prev = best;
            }
            let score = if confs.is_empty() { 0.0 } else { confs.iter().sum::<f64>() / confs.len() as f64 };
            res[i] = (text, score);
        }
    }
    Ok(res)
}

/// The RapidOCR pipeline on one RGB image: [(quad, text, score)].
pub fn rapid(img: &RgbImage) -> Result<Vec<([[f64; 2]; 4], String, f64)>, String> {
    let e = engine()?;
    let (raw_w, raw_h) = img.dimensions();
    // max_side_len 2000 / min_side_len 30, sides rounded to multiples of 32
    let mut work = img.clone();
    let (mut rx, mut ry) = (1.0, 1.0);
    let m = raw_w.max(raw_h);
    if m > 2000 {
        let r = 2000.0 / m as f64;
        let (nw, nh) = (round32((raw_w as f64 * r).trunc()), round32((raw_h as f64 * r).trunc()));
        work = resize_rgb(img, nw, nh);
        rx = raw_w as f64 / nw as f64;
        ry = raw_h as f64 / nh as f64;
    }
    if work.width().min(work.height()) < 30 {
        let (w, h) = work.dimensions();
        let r = 30.0 / w.min(h) as f64;
        let (nw, nh) = (round32((w as f64 * r).trunc()), round32((h as f64 * r).trunc()));
        work = resize_rgb(img, nw, nh);
        rx = raw_w as f64 / nw as f64;
        ry = raw_h as f64 / nh as f64;
    }
    // letterbox very flat images
    let (w, h) = work.dimensions();
    let mut pad = 0u32;
    if h <= 30 || w as f64 / h as f64 > 8.0 {
        let new_h = ((w as f64 / 8.0) as u32).max(30) * 2;
        pad = new_h.abs_diff(h) / 2;
        let mut b = RgbImage::from_pixel(w, h + 2 * pad, Rgb([0, 0, 0]));
        imageops::replace(&mut b, &work, 0, pad as i64);
        work = b;
    }
    let boxes = detect(e, &work)?;
    if boxes.is_empty() {
        return Ok(vec![]);
    }
    let mut crops: Vec<RgbImage> = boxes.iter().map(|q| crop_box(&work, q)).collect();
    classify(e, &mut crops)?;
    let texts = recognize(e, &crops)?;
    let mut out = vec![];
    for (q, (t, s)) in boxes.iter().zip(texts) {
        if s < 0.5 {
            continue;
        }
        let quad = q.map(|p| {
            [((p.0) * rx).clamp(0.0, raw_w as f64), ((p.1 - pad as f64) * ry).clamp(0.0, raw_h as f64)]
        });
        out.push((quad, t, s));
    }
    Ok(out)
}

// ---------------------------------------------------------------- pages
fn shrink(img: &RgbImage, side: u32) -> RgbImage {
    let (w, h) = img.dimensions();
    let s = w.max(h);
    if s <= side {
        return img.clone();
    }
    let r = side as f64 / s as f64;
    imageops::resize(img, (w as f64 * r) as u32, (h as f64 * r) as u32, FilterType::Lanczos3)
}

fn is_cjk(c: char) -> bool {
    ('\u{3400}'..='\u{9fff}').contains(&c)
}

/// The recogniser sometimes drops spaces ("A4CopierPaper80gsm(box)"). Restore
/// the obvious ones: CJK/Latin boundaries, and camel-case joins or "word("
/// inside long space-free runs.
pub fn respace(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut s = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 {
            let p = chars[i - 1];
            if (is_cjk(p) && c.is_ascii_alphanumeric()) || (p.is_ascii_alphanumeric() && is_cjk(c)) {
                s.push(' ');
            }
        }
        s.push(c);
    }
    s.split(' ')
        .map(|tok| {
            if tok.chars().count() < 12 {
                return tok.to_string();
            }
            let t: Vec<char> = tok.chars().collect();
            let mut out = String::new();
            for (i, &c) in t.iter().enumerate() {
                if i > 0 {
                    let p = t[i - 1];
                    let low_up = p.is_ascii_lowercase() && c.is_ascii_uppercase() && t.get(i + 1).is_some_and(|n| n.is_ascii_lowercase());
                    let paren = c == '(' && p.is_ascii_alphanumeric();
                    if low_up || paren {
                        out.push(' ');
                    }
                }
                out.push(c);
            }
            out
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// OCR one page: (rows of cells, positioned boxes). Phone photos are
/// flattened first (paper outline -> straight rectangle).
pub fn rapid_page(img: &RgbImage) -> Result<(Vec<Vec<String>>, Vec<Item>), String> {
    let flat = enhance::flatten_page(shrink(img, MAX_OCR_SIDE));
    let result = rapid(&flat)?;
    if result.is_empty() {
        return Ok((vec![], vec![]));
    }
    let mut items = layout::items_from_ocr(&result);
    for it in items.iter_mut() {
        it.t = respace(&it.t);
    }
    let rows = layout::lines_to_rows(&items);
    for it in items.iter_mut() {
        // keep stored state small
        for v in [&mut it.x0, &mut it.x1, &mut it.y0, &mut it.y1] {
            *v = (*v * 10.0).round() / 10.0;
        }
    }
    Ok((rows, items))
}

const MAX_HINT_CHARS: usize = 8000;

/// The one-step vision prompt, with the local OCR text of the page as a reference.
fn vision_prompt(ocr_hint: &str) -> String {
    let base = vision_base_prompt();
    let hint = ocr_hint.trim();
    if hint.is_empty() {
        return base;
    }
    let hint: String = hint.chars().take(MAX_HINT_CHARS).collect();
    base + "\nReference: local OCR text of this same page, read before you. It can misread \
characters, merge or split columns and order lines differently, so take the layout \
from the image. Use it to double-check what is hard to read in the image: every digit \
of numbers, amounts, dates, codes and barcodes, and the spelling of names. Where the \
image and this text disagree, trust the image.\n<<<OCR\n"
        + &hint
        + "\nOCR>>>"
}

fn vision_base_prompt() -> String {
    let rules = structure::SCHEMA_RULES.replacen(
        "Return ONLY a JSON object with this shape:\n{",
        "Return ONLY a JSON object with this shape:\n{\n  \"lines\": [\"Invoice No: | INV-001\"],",
        1,
    );
    "This image is one page of a scanned or photographed business document. Read it \
and build the table directly from what you SEE: use the printed column positions, \
keep a blank cell blank, and keep a description that wraps over several printed \
lines in ONE row.\n\
Also return \"lines\": every printed line top to bottom, columns separated by ' | ', \
numbers/dates/codes exactly as printed.\n\
Handwriting next to a line: a handwritten barcode goes in a column named \
\"Handwritten Barcode\", a handwritten price in \"Handwritten Price\". A line that is \
crossed out by hand: leave it OUT of rows.\n"
        .to_string()
        + &rules
}

/// One call per page: the vision model returns the transcription AND the table.
/// `ocr_hint`: the local OCR text of the page, given to the model to check against.
pub fn vision_page(img: &RgbImage, ocr_hint: &str) -> Result<(Vec<Vec<String>>, Table), llm::LlmError> {
    let prompt = vision_prompt(ocr_hint);
    let img = shrink(img, 2000);
    let mut buf = Cursor::new(vec![]);
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 88)
        .encode_image(&img)
        .map_err(|e| llm::LlmError(e.to_string()))?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(buf.into_inner());
    let (base, key, model) = (config::get("VISION_BASE_URL"), config::get("VISION_API_KEY"), config::get("VISION_MODEL"));
    let content = if llm::is_gemini_native(&base) {
        // Gemini's own API: high image resolution and a strict JSON schema.
        llm::gemini_interaction(&base, &key, &model, &prompt, &b64, vision_schema(), 240, 8000)?
    } else {
        llm::chat(
            &base,
            &key,
            &model,
            json!([{"role": "user", "content": [
                {"type": "text", "text": prompt},
                {"type": "image_url", "image_url": {"url": format!("data:image/jpeg;base64,{b64}")}},
            ]}]),
            true,
            240,
            8000,
        )?
    };
    let data = structure::extract_json(&content).map_err(|e| llm::LlmError(format!("vision reply was not JSON: {e}")))?;
    let mut rows = vec![];
    if let Some(lines) = data.get("lines").and_then(|l| l.as_array()) {
        for line in lines {
            let cells: Vec<String> =
                crate::table::pystr(line).split('|').map(|c| c.trim().to_string()).filter(|c| !c.is_empty()).collect();
            if !cells.is_empty() {
                rows.push(cells);
            }
        }
    }
    Ok((rows, normalize(&data)))
}

/// The shape vision_prompt() asks for, as a JSON schema (Gemini enforces it).
fn vision_schema() -> serde_json::Value {
    let strings = json!({"type": "array", "items": {"type": "string"}});
    json!({
        "type": "object",
        "properties": {
            "lines": strings,
            "doc_type": {"type": "string"},
            "title": {"type": "string"},
            "fields": {"type": "array", "items": {
                "type": "object",
                "properties": {"key": {"type": "string"}, "value": {"type": "string"}},
                "required": ["key", "value"],
            }},
            "columns": strings,
            "rows": {"type": "array", "items": strings},
        },
        "required": ["lines", "doc_type", "title", "fields", "columns", "rows"],
    })
}

pub fn choose_engine() -> &'static str {
    let mode = config::get("OCR_MODE").to_lowercase();
    if mode == "local" {
        return "rapidocr";
    }
    if mode == "vision" {
        return if llm::vision_ready() { "vision" } else { "rapidocr" };
    }
    if llm::vision_ready() && llm::is_reachable(&config::get("VISION_BASE_URL")) {
        "vision"
    } else {
        "rapidocr"
    }
}

pub fn rows_to_text(pages: &[Vec<Vec<String>>]) -> String {
    let mut parts = vec![];
    for (n, rows) in pages.iter().enumerate() {
        if pages.len() > 1 {
            parts.push(format!("--- page {} ---", n + 1));
        }
        parts.extend(rows.iter().map(|r| r.join(" | ")));
    }
    parts.join("\n")
}

/// OCR a document. `progress(page, pages, engine)` is called per page.
/// `light_on_fallback`: the pages were only cropped for the vision model; if
/// it fails, local OCR gets the lighting clean-up it would normally have had.
pub fn run(
    path: &Path,
    imgs: &[RgbImage],
    light_on_fallback: bool,
    mut progress: impl FnMut(usize, usize, &str),
) -> Result<(String, OcrResult), String> {
    if pages::is_pdf(path) {
        if let Some((rows, boxes)) = pages::pdf_text(path).map_err(|e| e.to_string())? {
            let text = rows_to_text(&rows);
            let has_boxes = boxes.iter().any(|b| !b.is_empty());
            return Ok((
                "pdf-text".into(),
                OcrResult { text, pages: rows, boxes: has_boxes.then_some(boxes), vision_tables: None },
            ));
        }
    }
    let mut engine = choose_engine();
    let (mut out_pages, mut boxes, mut tables) = (vec![], vec![], vec![]);
    for (i, img) in imgs.iter().enumerate() {
        progress(i + 1, imgs.len(), engine);
        let local_read = |img: &RgbImage| if light_on_fallback { rapid_page(&enhance::light_only(img)) } else { rapid_page(img) };
        let mut local = None;
        if engine == "vision" {
            // Read the page locally first: the vision model checks digits and codes
            // against this text, and it is the fallback if the vision call fails.
            local = local_read(img).ok();
            let hint = local.as_ref().map(|(rows, _)| rows_to_text(std::slice::from_ref(rows))).unwrap_or_default();
            match vision_page(img, &hint) {
                Ok((rows, table)) => {
                    out_pages.push(rows);
                    boxes.push(vec![]);
                    tables.push(Some(table));
                    continue;
                }
                Err(_) => engine = "rapidocr", // fall back for this and the remaining pages
            }
        }
        let (rows, items) = match local {
            Some(read) => read,
            None => local_read(img)?,
        };
        out_pages.push(rows);
        boxes.push(items);
        tables.push(None);
    }
    let text = rows_to_text(&out_pages);
    let has_boxes = boxes.iter().any(|b: &Vec<Item>| !b.is_empty());
    let vision_tables = (!tables.is_empty() && tables.iter().all(Option::is_some)).then(|| tables.into_iter().flatten().collect());
    Ok((engine.to_string(), OcrResult { text, pages: out_pages, boxes: has_boxes.then_some(boxes), vision_tables }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vision_prompt_carries_the_ocr_hint() {
        assert_eq!(vision_prompt(""), vision_base_prompt());
        assert_eq!(vision_prompt("   "), vision_base_prompt());
        let p = vision_prompt("Barcode | 9556001234567");
        assert!(p.starts_with(&vision_base_prompt()));
        assert!(p.contains("Barcode | 9556001234567") && p.contains("trust the image"));
        let long = vision_prompt(&"x".repeat(50_000));
        assert!(long.len() < vision_base_prompt().len() + MAX_HINT_CHARS + 1000);
    }

    #[test]
    fn respace_restores_obvious_spaces() {
        assert_eq!(respace("发票No123"), "发票 No123");
        assert_eq!(respace("A4CopierPaper80gsm(box)"), "A4Copier Paper80gsm (box)");
        assert_eq!(respace("short(x)"), "short(x)");
    }

    #[test]
    fn min_area_rect_of_a_rotated_square() {
        let pts = vec![(0.0, 5.0), (5.0, 0.0), (10.0, 5.0), (5.0, 10.0)];
        let (_, s, l) = min_area_rect(&pts);
        assert!((s - 50f64.sqrt()).abs() < 1e-6 && (l - 50f64.sqrt()).abs() < 1e-6);
    }
}
