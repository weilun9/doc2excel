//! Files -> page images. Images (EXIF orientation applied, every frame of a
//! multi-page TIFF), iPhone HEIC photos (through Windows' own decoder) and
//! PDFs (rendered at 200 dpi with PDFium, plus their text layer when present).

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use image::{DynamicImage, ImageDecoder, ImageReader, RgbImage};
use pdfium_render::prelude::*;

use crate::layout::{self, Item};
use crate::{config, enhance};

pub const IMAGE_EXT: &[&str] = &[".jpg", ".jpeg", ".png", ".bmp", ".tif", ".tiff", ".webp", ".gif", ".heic", ".heif"];
pub const PDF_EXT: &[&str] = &[".pdf"];
pub const MAX_PDF_PAGES: usize = 30;

pub fn ext_of(path: &Path) -> String {
    path.extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase())).unwrap_or_default()
}

pub fn is_supported_ext(ext: &str) -> bool {
    IMAGE_EXT.contains(&ext) || PDF_EXT.contains(&ext)
}

pub fn is_image(path: &Path) -> bool {
    IMAGE_EXT.contains(&ext_of(path).as_str())
}

pub fn is_pdf(path: &Path) -> bool {
    PDF_EXT.contains(&ext_of(path).as_str())
}

/// Photos/scanned images get cleaned up first (PDF pages are left alone).
pub fn should_enhance(path: &Path) -> bool {
    is_image(path) && config::get("PHOTO_ENHANCE").to_lowercase() != "off"
}

/// Page images of a file, turned `rotate` degrees clockwise; `enhanced`
/// applies the same clean-up the document was processed with (deterministic,
/// so the preview has the same crop as what was read; display=true darkens
/// the ink for people).
pub fn load_pages(path: &Path, enhanced: bool, rotate: i64, display: bool) -> anyhow::Result<Vec<RgbImage>> {
    let mut pages = load_raw(path)?;
    let r = rotate.rem_euclid(360);
    if r != 0 {
        pages = pages.into_iter().map(|p| rotate_cw(&p, r)).collect();
    }
    if enhanced && is_image(path) {
        let black = if display { enhance::DISPLAY_BLACK } else { enhance::OCR_BLACK };
        pages = pages.into_iter().map(|p| enhance::enhance(p, black).0).collect();
    }
    Ok(pages)
}

pub fn rotate_cw(img: &RgbImage, deg: i64) -> RgbImage {
    match deg.rem_euclid(360) {
        90 => image::imageops::rotate90(img),
        180 => image::imageops::rotate180(img),
        270 => image::imageops::rotate270(img),
        _ => img.clone(),
    }
}

fn load_raw(path: &Path) -> anyhow::Result<Vec<RgbImage>> {
    let ext = ext_of(path);
    if is_pdf(path) {
        return render_pdf(path);
    }
    #[cfg(windows)]
    if matches!(ext.as_str(), ".heic" | ".heif" | ".tif" | ".tiff") {
        // Windows' decoders: HEIC (HEIF extension) and every page of a TIFF.
        match wic::decode_all(path) {
            Ok(p) if !p.is_empty() => return Ok(p),
            Ok(_) => {}
            Err(e) if matches!(ext.as_str(), ".heic" | ".heif") => {
                anyhow::bail!("cannot read HEIC photo (install Microsoft's HEIF Image Extensions): {e}")
            }
            Err(_) => {}
        }
    }
    let _ = ext;
    Ok(vec![decode_image(&std::fs::read(path)?)?])
}

/// Decode an image file's bytes with its EXIF orientation applied.
pub fn decode_image(bytes: &[u8]) -> anyhow::Result<RgbImage> {
    let reader = ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    let mut decoder = reader.into_decoder()?;
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder)?;
    img.apply_orientation(orientation);
    Ok(flatten_alpha(img))
}

/// RGB on a white background (transparent PNGs from screenshots).
fn flatten_alpha(img: DynamicImage) -> RgbImage {
    if !img.color().has_alpha() {
        return img.to_rgb8();
    }
    let rgba = img.to_rgba8();
    RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let p = rgba.get_pixel(x, y).0;
        let a = p[3] as f32 / 255.0;
        let mix = |c: u8| (c as f32 * a + 255.0 * (1.0 - a)).round() as u8;
        image::Rgb([mix(p[0]), mix(p[1]), mix(p[2])])
    })
}

// ---------------------------------------------------------------- PDF
static PDFIUM: OnceLock<Result<Mutex<Pdfium>, String>> = OnceLock::new();

/// pdfium.dll is carried inside the exe and unpacked once into the data folder.
const PDFIUM_DLL: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/vendor/pdfium/bin/pdfium.dll"));

fn pdfium_path() -> std::io::Result<PathBuf> {
    unpack_dll("pdfium", PDFIUM_DLL)
}

/// Write a DLL carried inside the exe to `<data>\bin\<name>-<hash>.dll` (once
/// per content, so versions never mix) and return its path.
pub(crate) fn unpack_dll(name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    use sha2::Digest;
    let h = sha2::Sha256::digest(bytes);
    let tag: String = h.iter().take(6).map(|b| format!("{b:02x}")).collect();
    let dir = config::data_dir().join("bin");
    let path = dir.join(format!("{name}-{tag}.dll"));
    if !path.exists() || std::fs::metadata(&path)?.len() != bytes.len() as u64 {
        std::fs::create_dir_all(&dir)?;
        let tmp = dir.join(format!("{name}-{tag}.{}.tmp", std::process::id()));
        std::fs::write(&tmp, bytes)?;
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp); // another process won the race
        }
    }
    Ok(path)
}

fn with_pdfium<T>(f: impl FnOnce(&Pdfium) -> anyhow::Result<T>) -> anyhow::Result<T> {
    let p = PDFIUM.get_or_init(|| {
        let path = pdfium_path().map_err(|e| e.to_string())?;
        Pdfium::bind_to_library(&path).map(|b| Mutex::new(Pdfium::new(b))).map_err(|e| e.to_string())
    });
    match p {
        Ok(m) => f(&m.lock().unwrap()),
        Err(e) => anyhow::bail!("PDF engine: {e}"),
    }
}

fn render_pdf(path: &Path) -> anyhow::Result<Vec<RgbImage>> {
    with_pdfium(|pdfium| {
        let doc = pdfium.load_pdf_from_file(path, None)?;
        let cfg = PdfRenderConfig::new().scale_page_by_factor(200.0 / 72.0);
        let mut out = vec![];
        for (i, page) in doc.pages().iter().enumerate() {
            if i >= MAX_PDF_PAGES {
                break;
            }
            out.push(flatten_alpha(page.render_with_config(&cfg)?.as_image()?));
        }
        Ok(out)
    })
}

/// (rows per page, positioned boxes per page) from a PDF text layer, or None
/// if the PDF is a scan. Uses PDFium's text-run rectangles, so columns come
/// from real x positions instead of counting spaces.
pub fn pdf_text(path: &Path) -> anyhow::Result<Option<(Vec<Vec<Vec<String>>>, Vec<Vec<Item>>)>> {
    with_pdfium(|pdfium| {
        let doc = pdfium.load_pdf_from_file(path, None)?;
        let (mut pages, mut boxes) = (vec![], vec![]);
        let mut total = 0usize;
        for (i, page) in doc.pages().iter().enumerate() {
            if i >= MAX_PDF_PAGES {
                break;
            }
            let tp = page.text()?;
            let text = tp.all();
            total += text.trim().chars().count();
            let ph = page.height().value as f64;
            let mut items = vec![];
            for seg in tp.segments().iter() {
                let t = seg.text();
                let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
                if t.is_empty() {
                    continue;
                }
                let b = seg.bounds();
                let r1 = |v: f32| (v as f64 * 10.0).round() / 10.0;
                items.push(Item {
                    x0: r1(b.left().value),
                    x1: r1(b.right().value),
                    y0: ((ph - b.top().value as f64) * 10.0).round() / 10.0,
                    y1: ((ph - b.bottom().value as f64) * 10.0).round() / 10.0,
                    t,
                    s: 1.0,
                });
            }
            let rows = if !items.is_empty() {
                layout::lines_to_rows(&items)
            } else {
                text.replace('\r', "")
                    .split('\n')
                    .map(split_spaces)
                    .filter(|c| !c.is_empty())
                    .collect()
            };
            pages.push(rows);
            boxes.push(items);
        }
        Ok(if total > 40 { Some((pages, boxes)) } else { None })
    })
}

/// Split on runs of 2+ spaces or tabs (how PDF text layers align columns).
fn split_spaces(line: &str) -> Vec<String> {
    let re = regex::Regex::new(r"\t+| {2,}").unwrap();
    re.split(line.trim()).map(|c| c.trim().to_string()).filter(|c| !c.is_empty()).collect()
}

// ---------------------------------------------------------------- Windows Imaging Component
#[cfg(windows)]
mod wic {
    use std::path::Path;

    use image::RgbImage;
    use windows::core::HSTRING;
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::*;

    struct ComGuard;
    impl Drop for ComGuard {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    /// Every frame of an image file through Windows' own codecs.
    pub fn decode_all(path: &Path) -> windows::core::Result<Vec<RgbImage>> {
        unsafe {
            let _g = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok().then_some(ComGuard);
            let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let decoder = factory.CreateDecoderFromFilename(
                &HSTRING::from(path.as_os_str()),
                None,
                windows::Win32::Foundation::GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )?;
            let n = decoder.GetFrameCount()?;
            let mut out = vec![];
            for i in 0..n.min(super::MAX_PDF_PAGES as u32) {
                let frame = decoder.GetFrame(i)?;
                let conv = factory.CreateFormatConverter()?;
                conv.Initialize(&frame, &GUID_WICPixelFormat24bppRGB, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
                let (mut w, mut h) = (0u32, 0u32);
                conv.GetSize(&mut w, &mut h)?;
                let stride = w * 3;
                let mut buf = vec![0u8; (stride * h) as usize];
                conv.CopyPixels(std::ptr::null(), stride, &mut buf)?;
                let img = RgbImage::from_raw(w, h, buf).unwrap();
                out.push(super::rotate_by_exif(img, orientation(&frame)));
            }
            Ok(out)
        }
    }

    fn orientation(frame: &IWICBitmapFrameDecode) -> u16 {
        unsafe {
            let Ok(q) = frame.GetMetadataQueryReader() else { return 1 };
            let mut v = PROPVARIANT::default();
            if q.GetMetadataByName(&HSTRING::from("System.Photo.Orientation"), &mut v).is_err() {
                return 1;
            }
            u16::try_from(&v).unwrap_or(1)
        }
    }
}

/// EXIF orientation value (1..8) -> upright image.
#[allow(dead_code)]
fn rotate_by_exif(img: RgbImage, o: u16) -> RgbImage {
    use image::imageops::*;
    match o {
        2 => flip_horizontal(&img),
        3 => rotate180(&img),
        4 => flip_vertical(&img),
        5 => rotate90(&flip_horizontal(&img)),
        6 => rotate90(&img),
        7 => rotate270(&flip_horizontal(&img)),
        8 => rotate270(&img),
        _ => img,
    }
}
