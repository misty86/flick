//! Decoding pictures (orientation applied), list thumbnails and the
//! on-disk cache for them.

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::UNIX_EPOCH;

use image::metadata::Orientation;
use image::{DynamicImage, ImageFormat, RgbImage};

use crate::library::{self, Kind};
use crate::{meta, raw};

pub const THUMB_SIDE: u32 = 400;

// ---------- a small semaphore: heavy decodes run at most N at a time ----------

pub struct Gate {
    free: Mutex<usize>,
    cv: Condvar,
}

pub struct Permit<'a>(&'a Gate);

impl Gate {
    pub const fn new(n: usize) -> Self {
        Gate { free: Mutex::new(n), cv: Condvar::new() }
    }
    pub fn enter(&self) -> Permit<'_> {
        let mut f = self.free.lock().unwrap();
        while *f == 0 {
            f = self.cv.wait(f).unwrap();
        }
        *f -= 1;
        Permit(self)
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        *self.0.free.lock().unwrap() += 1;
        self.0.cv.notify_one();
    }
}

/// Thumbnails: several in parallel, but leave a core for the UI.
pub static THUMBS: Gate = Gate::new(4);
/// Full-size decodes (TIFF view, editor, saving) are memory-heavy.
pub static HEAVY: Gate = Gate::new(2);

// ---------- decoding ----------

fn orient(img: DynamicImage, o: u32) -> DynamicImage {
    let mut img = img;
    if let Some(o) = Orientation::from_exif(o as u8) {
        img.apply_orientation(o);
    }
    img
}

/// A JPEG decoded at 1/2, 1/4 or 1/8 size when that still covers `max_side`
/// (much faster than a full decode), then scaled to fit.
fn jpeg_scaled(bytes: &[u8], max_side: u32) -> Result<DynamicImage, String> {
    let mut d = jpeg_decoder::Decoder::new(Cursor::new(bytes));
    d.read_info().map_err(|e| e.to_string())?;
    let info = d.info().ok_or("пустой JPEG")?;
    let (w, h) = (info.width as u32, info.height as u32);
    let k = (max_side as f64 / w.max(h) as f64).min(1.0);
    let (rw, rh) = (((w as f64 * k).ceil() as u16).max(1), ((h as f64 * k).ceil() as u16).max(1));
    d.scale(rw, rh).map_err(|e| e.to_string())?;
    let px = d.decode().map_err(|e| e.to_string())?;
    let info = d.info().ok_or("пустой JPEG")?;
    let (w, h) = (info.width as u32, info.height as u32);
    let img = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => DynamicImage::ImageRgb8(RgbImage::from_raw(w, h, px).ok_or("JPEG")?),
        jpeg_decoder::PixelFormat::L8 => DynamicImage::ImageLuma8(image::GrayImage::from_raw(w, h, px).ok_or("JPEG")?),
        // CMYK and 16-bit: rare, let the full decoder handle them.
        _ => image::load_from_memory_with_format(bytes, ImageFormat::Jpeg).map_err(|e| e.to_string())?,
    };
    Ok(fit(img, max_side))
}

fn fit(img: DynamicImage, max_side: u32) -> DynamicImage {
    if img.width().max(img.height()) <= max_side {
        img
    } else {
        img.resize(max_side, max_side, image::imageops::FilterType::Triangle)
    }
}

fn is_jpeg(path: &Path) -> bool {
    matches!(library::ext_of(path).as_str(), "jpg" | "jpeg")
}

/// The picture as displayed (orientation applied), at most `max_side`
/// pixels on its long side (`u32::MAX` for full size). RAW: the embedded preview.
pub fn load(path: &Path, max_side: u32) -> Result<DynamicImage, String> {
    let kind = library::kind_of(path).ok_or("Неподдерживаемый формат")?;
    let (img, o) = match kind {
        Kind::Video => return Err("Видео не редактируется".into()),
        Kind::Raw => {
            let p = raw::preview(path)?;
            let img = if max_side == u32::MAX {
                image::load_from_memory_with_format(&p.jpeg, ImageFormat::Jpeg).map_err(|e| e.to_string())?
            } else {
                jpeg_scaled(&p.jpeg, max_side)?
            };
            (img, p.orientation)
        }
        _ if is_jpeg(path) && max_side != u32::MAX => {
            let bytes = fs::read(path).map_err(|e| e.to_string())?;
            (jpeg_scaled(&bytes, max_side)?, meta::orientation(path))
        }
        _ => {
            let img = image::ImageReader::open(path)
                .and_then(|r| r.with_guessed_format())
                .map_err(|e| e.to_string())?
                .decode()
                .map_err(|e| format!("Не удалось декодировать: {e}"))?;
            let img = if max_side == u32::MAX { img } else { fit(img, max_side) };
            (img, meta::orientation(path))
        }
    };
    Ok(orient(img, o))
}

/// Flatten transparency onto neutral grey and drop to 8-bit RGB.
pub fn to_rgb8(img: &DynamicImage) -> RgbImage {
    if !img.color().has_alpha() {
        return img.to_rgb8();
    }
    let rgba = img.to_rgba8();
    RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let p = rgba.get_pixel(x, y).0;
        let a = p[3] as u32;
        let mix = |c: u8| ((c as u32 * a + 128 * (255 - a) + 127) / 255) as u8;
        image::Rgb([mix(p[0]), mix(p[1]), mix(p[2])])
    })
}

pub fn encode_jpeg(img: &RgbImage, quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
        .encode_image(img)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

// ---------- cache ----------

/// Cache key: file name + size + mtime. Survives moves between the folders
/// (a rename keeps all three); changes when the file does.
fn cache_key(path: &Path, tag: &str) -> Option<String> {
    let md = fs::metadata(path).ok()?;
    let mut h = DefaultHasher::new();
    path.file_name()?.hash(&mut h);
    md.len().hash(&mut h);
    md.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos().hash(&mut h);
    tag.hash(&mut h);
    Some(format!("{:016x}", h.finish()))
}

/// Cached bytes for `path`, produced by `make` on a miss.
fn cached(cache: &Path, sub: &str, path: &Path, ext: &str, make: impl FnOnce() -> Result<Vec<u8>, String>) -> Result<Vec<u8>, String> {
    let key = cache_key(path, sub).ok_or("Файл не найден")?;
    let file = cache.join(sub).join(format!("{key}.{ext}"));
    if let Ok(b) = fs::read(&file) {
        return Ok(b);
    }
    let bytes = make()?;
    if fs::create_dir_all(file.parent().unwrap()).is_ok() {
        let tmp = file.with_extension("tmp");
        if fs::write(&tmp, &bytes).is_ok() {
            let _ = fs::rename(&tmp, &file);
        }
    }
    Ok(bytes)
}

/// List thumbnail (JPEG). Videos need ffmpeg.
pub fn thumbnail(cache: &Path, path: &Path) -> Result<Vec<u8>, String> {
    cached(cache, "thumbs", path, "jpg", || {
        let _p = THUMBS.enter();
        if library::kind_of(path) == Some(Kind::Video) {
            let frame = crate::ffmpeg::video_frame(path, THUMB_SIDE).ok_or("нет ffmpeg")?;
            return Ok(frame);
        }
        let img = load(path, THUMB_SIDE)?;
        encode_jpeg(&to_rgb8(&img), 82)
    })
}

/// Largest side of converted TIFFs shown in the viewer.
const VIEW_SIDE: u32 = 6000;

/// TIFF as a JPEG the webview can show.
pub fn tiff_view(cache: &Path, path: &Path) -> Result<Vec<u8>, String> {
    cached(cache, "view", path, "jpg", || {
        let _p = HEAVY.enter();
        let img = load(path, VIEW_SIDE)?;
        encode_jpeg(&to_rgb8(&img), 92)
    })
}

/// Path of the H.264 copy of a video (made on demand).
pub fn video_copy(cache: &Path, path: &Path) -> Result<PathBuf, String> {
    let key = cache_key(path, "video").ok_or("Файл не найден")?;
    let out = cache.join("video").join(format!("{key}.mp4"));
    // One transcode at a time (and never the same clip twice at once).
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    if !out.is_file() {
        fs::create_dir_all(out.parent().unwrap()).map_err(|e| e.to_string())?;
        crate::ffmpeg::transcode(path, &out)?;
    }
    Ok(out)
}

/// Keep each cache folder under its budget, dropping the least recently written files.
pub fn prune(cache: &Path) {
    for (sub, budget) in [("thumbs", 1u64 << 30), ("view", 2 << 30), ("video", 4 << 30)] {
        let Ok(rd) = fs::read_dir(cache.join(sub)) else { continue };
        let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = rd
            .filter_map(Result::ok)
            .filter_map(|e| {
                let md = e.metadata().ok()?;
                Some((md.modified().ok()?, md.len(), e.path()))
            })
            .collect();
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        files.sort();
        for (_, len, p) in files {
            if total <= budget {
                break;
            }
            if fs::remove_file(&p).is_ok() {
                total -= len;
            }
        }
    }
}
