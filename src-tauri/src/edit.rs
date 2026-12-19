//! The editor's output: geometry (90° turns and flips, straightening, crop)
//! and light/colour, applied to the full-resolution picture. The UI preview
//! (ui/editor.js) uses the very same formulas on a smaller copy.
//!
//! Coordinates: B = the picture as displayed (EXIF orientation applied),
//! W×H. `m` turns/flips B into O (W'×H'). O is then rotated by `angle`
//! (clockwise) about its centre, and `crop` (normalized to O's box) cuts
//! the result. Output pixel -> O box -> un-rotate -> M^T -> B, bilinear.

use std::fs;
use std::path::{Path, PathBuf};

use image::{DynamicImage, ImageFormat, RgbaImage};
use rayon::prelude::*;
use serde::Deserialize;

use crate::library::{self, Kind};
use crate::{media, meta};

pub const JPEG_QUALITY: u8 = 95;

#[derive(Deserialize, Clone, Debug)]
pub struct Edit {
    /// B -> O: quarter turns and flips, row-major 2x2.
    pub m: [i32; 4],
    /// Straightening, degrees, clockwise.
    pub angle: f64,
    /// x, y, w, h normalized to O.
    pub crop: [f64; 4],
    /// Locked crop ratio (width / height in pixels): the height then follows
    /// the width exactly, so 1:1 comes out square.
    #[serde(default)]
    pub ratio: Option<f64>,
    /// All four in -100..=100.
    pub exposure: f64,
    pub contrast: f64,
    pub saturation: f64,
    pub warmth: f64,
}

impl Edit {
    fn has_adjust(&self) -> bool {
        [self.exposure, self.contrast, self.saturation, self.warmth].iter().any(|v| v.abs() > 0.01)
    }
    fn full_crop(&self) -> bool {
        let c = self.crop;
        c[0].abs() < 1e-4 && c[1].abs() < 1e-4 && (c[2] - 1.0).abs() < 1e-4 && (c[3] - 1.0).abs() < 1e-4
    }
    /// Only quarter turns / flips: a JPEG can take those losslessly.
    pub fn orientation_only(&self) -> bool {
        self.angle.abs() < 1e-3 && self.full_crop() && !self.has_adjust()
    }
    pub fn is_noop(&self) -> bool {
        self.orientation_only() && self.m == [1, 0, 0, 1]
    }
    fn swaps(&self) -> bool {
        self.m[0] == 0
    }
}

// ---------- light & colour ----------

fn srgb_to_lin(v: f64) -> f64 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

fn lin_to_srgb(v: f64) -> f64 {
    if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

/// Per-channel tone curves (0..=1 floats): white balance and exposure in
/// linear light, then an S-curve for contrast.
fn luts(e: &Edit) -> [[f32; 256]; 3] {
    let ev = 2f64.powf(e.exposure / 50.0); // ±2 stops
    let w = e.warmth / 100.0;
    let gains = [1.0 + 0.2 * w, 1.0, 1.0 - 0.2 * w];
    let a = e.contrast / 100.0;
    let mut out = [[0f32; 256]; 3];
    for (c, lut) in out.iter_mut().enumerate() {
        for (i, slot) in lut.iter_mut().enumerate() {
            let lin = srgb_to_lin(i as f64 / 255.0) * ev * gains[c];
            let s = lin_to_srgb(lin.clamp(0.0, 1.0));
            let smooth = s * s * (3.0 - 2.0 * s);
            *slot = (s + 1.5 * a * (smooth - s)).clamp(0.0, 1.0) as f32;
        }
    }
    out
}

fn adjust(px: &mut [u8], luts: &[[f32; 256]; 3], sat: f32) {
    for p in px.chunks_exact_mut(4) {
        let mut v = [luts[0][p[0] as usize], luts[1][p[1] as usize], luts[2][p[2] as usize]];
        if sat != 0.0 {
            let l = 0.2126 * v[0] + 0.7152 * v[1] + 0.0722 * v[2];
            for c in &mut v {
                *c = (l + (*c - l) * (1.0 + sat)).clamp(0.0, 1.0);
            }
        }
        for c in 0..3 {
            p[c] = (v[c] * 255.0).round() as u8;
        }
    }
}

// ---------- geometry ----------

fn sample(src: &RgbaImage, sx: f64, sy: f64) -> [u8; 4] {
    let (w, h) = (src.width() as i64, src.height() as i64);
    let (x0, y0) = (sx.floor(), sy.floor());
    let (fx, fy) = ((sx - x0) as f32, (sy - y0) as f32);
    let cl = |v: i64, n: i64| v.clamp(0, n - 1) as u32;
    let (xa, xb) = (cl(x0 as i64, w), cl(x0 as i64 + 1, w));
    let (ya, yb) = (cl(y0 as i64, h), cl(y0 as i64 + 1, h));
    let (p00, p10, p01, p11) = (src.get_pixel(xa, ya).0, src.get_pixel(xb, ya).0, src.get_pixel(xa, yb).0, src.get_pixel(xb, yb).0);
    let mut out = [0u8; 4];
    for c in 0..4 {
        let top = p00[c] as f32 * (1.0 - fx) + p10[c] as f32 * fx;
        let bot = p01[c] as f32 * (1.0 - fx) + p11[c] as f32 * fx;
        out[c] = (top * (1.0 - fy) + bot * fy).round() as u8;
    }
    out
}

/// The edited picture. Pure crops and quarter turns copy pixels exactly.
pub fn render(src: &RgbaImage, e: &Edit) -> RgbaImage {
    let (w, h) = (src.width() as f64, src.height() as f64);
    let (ow, oh) = if e.swaps() { (h, w) } else { (w, h) };
    let cw = ((e.crop[2] * ow).round() as u32).clamp(1, ow as u32);
    let ch = match e.ratio.filter(|r| *r > 0.0) {
        Some(r) => (cw as f64 / r).round() as u32,
        None => (e.crop[3] * oh).round() as u32,
    }
    .clamp(1, oh as u32);
    let x0 = ((e.crop[0] * ow).round() as u32).min(ow as u32 - cw) as f64;
    let y0 = ((e.crop[1] * oh).round() as u32).min(oh as u32 - ch) as f64;
    let (sin, cos) = e.angle.to_radians().sin_cos();
    let m = e.m.map(|v| v as f64);
    let straight = e.angle.abs() < 1e-6;

    let mut out = RgbaImage::new(cw, ch);
    out.par_chunks_mut(cw as usize * 4).enumerate().for_each(|(v, row)| {
        for u in 0..cw as usize {
            let qx = x0 + u as f64 + 0.5 - ow / 2.0;
            let qy = y0 + v as f64 + 0.5 - oh / 2.0;
            // Undo the straightening (rotate by -angle).
            let (rx, ry) = if straight { (qx, qy) } else { (qx * cos + qy * sin, -qx * sin + qy * cos) };
            // O -> B: M is orthogonal, so its inverse is its transpose.
            let bx = m[0] * rx + m[2] * ry;
            let by = m[1] * rx + m[3] * ry;
            let px = sample(src, bx + w / 2.0 - 0.5, by + h / 2.0 - 0.5);
            row[u * 4..u * 4 + 4].copy_from_slice(&px);
        }
    });

    if e.has_adjust() {
        let l = luts(e);
        let sat = (e.saturation / 100.0) as f32;
        out.par_chunks_mut(cw as usize * 4).for_each(|row| adjust(row, &l, sat));
    }
    out
}

// ---------- saving ----------

/// Extension of the edited copy: same as the source, except RAW -> jpg
/// (we edit its JPEG preview) and GIF -> png (first frame).
fn out_ext(path: &Path) -> String {
    let ext = library::ext_of(path);
    match library::kind_of(path) {
        Some(Kind::Raw) => "jpg".into(),
        _ if ext == "gif" => "png".into(),
        _ => ext,
    }
}

pub fn copy_path(path: &Path) -> PathBuf {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    library::unique_target(dir.join(format!("{stem}_edit.{}", out_ext(path))))
}

fn keep_mtime(src: &Path, dst: &Path) {
    if let Ok(t) = fs::metadata(src).and_then(|m| m.modified()) {
        if let Ok(f) = fs::File::options().write(true).open(dst) {
            let _ = f.set_modified(t);
        }
    }
}

/// Write the edited copy next to the original (which is never touched).
pub fn save(path: &Path, e: &Edit) -> Result<PathBuf, String> {
    if e.is_noop() {
        return Err("Нет изменений".into());
    }
    let kind = library::kind_of(path).ok_or("Неподдерживаемый формат")?;
    if kind == Kind::Video {
        return Err("Видео не редактируется".into());
    }
    let src_is_jpeg = matches!(library::ext_of(path).as_str(), "jpg" | "jpeg");
    let dst = copy_path(path);

    // Quarter turns / flips of a JPEG: same compressed data, new Orientation tag.
    if src_is_jpeg && e.orientation_only() {
        let bytes = fs::read(path).map_err(|e| e.to_string())?;
        let o = meta::compose(meta::orientation(path), e.m).ok_or("ориентация")?;
        if let Some(out) = meta::with_orientation(&bytes, o) {
            fs::write(&dst, out).map_err(|e| format!("Не удалось сохранить: {e}"))?;
            keep_mtime(path, &dst);
            return Ok(dst);
        }
    }

    let _gate = media::HEAVY.enter();
    let img = media::load(path, u32::MAX)?;
    let alpha = img.color().has_alpha();
    let out = DynamicImage::ImageRgba8(render(&img.to_rgba8(), e));
    drop(img);

    let ext = out_ext(path);
    let written = match ext.as_str() {
        "jpg" | "jpeg" => {
            let mut bytes = media::encode_jpeg(&media::to_rgb8(&out), JPEG_QUALITY)?;
            if src_is_jpeg {
                let src = fs::read(path).map_err(|e| e.to_string())?;
                if let Some(seg) = meta::exif_for_copy(&src) {
                    bytes = meta::insert_segment(bytes, &seg);
                }
            }
            fs::write(&dst, bytes).map_err(|e| e.to_string())
        }
        _ => {
            let fmt = ImageFormat::from_extension(&ext).ok_or("формат")?;
            let out = if alpha { out } else { DynamicImage::ImageRgb8(out.to_rgb8()) };
            out.save_with_format(&dst, fmt).map_err(|e| e.to_string())
        }
    };
    if let Err(err) = written {
        let _ = fs::remove_file(&dst);
        return Err(format!("Не удалось сохранить: {err}"));
    }
    keep_mtime(path, &dst);
    Ok(dst)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(m: [i32; 4], crop: [f64; 4]) -> Edit {
        Edit { m, angle: 0.0, crop, ratio: None, exposure: 0.0, contrast: 0.0, saturation: 0.0, warmth: 0.0 }
    }

    fn pic(w: u32, h: u32) -> RgbaImage {
        RgbaImage::from_fn(w, h, |x, y| image::Rgba([x as u8, y as u8, (x * 3 + y) as u8, 255]))
    }

    #[test]
    fn crop_and_quarter_turns_are_exact() {
        let src = pic(6, 4);
        let out = render(&src, &edit([1, 0, 0, 1], [0.5, 0.25, 0.5, 0.5]));
        assert_eq!(out.dimensions(), (3, 2));
        assert_eq!(out.get_pixel(0, 0), src.get_pixel(3, 1));
        assert_eq!(out.get_pixel(2, 1), src.get_pixel(5, 2));

        // 90° clockwise: output (x, y) = source (y, H-1-x).
        let cw = render(&src, &edit([0, -1, 1, 0], [0.0, 0.0, 1.0, 1.0]));
        assert_eq!(cw.dimensions(), (4, 6));
        for y in 0..6 {
            for x in 0..4 {
                assert_eq!(cw.get_pixel(x, y), src.get_pixel(y, 3 - x));
            }
        }
        // Horizontal flip.
        let fl = render(&src, &edit([-1, 0, 0, 1], [0.0, 0.0, 1.0, 1.0]));
        assert_eq!(fl.get_pixel(0, 2), src.get_pixel(5, 2));
    }

    #[test]
    fn neutral_adjustments_change_nothing() {
        let mut e = edit([1, 0, 0, 1], [0.0, 0.0, 1.0, 1.0]);
        e.exposure = 0.001;
        let l = luts(&e);
        for c in 0..3 {
            for i in 0..256 {
                assert_eq!((l[c][i] * 255.0).round() as usize, i);
            }
        }
    }

    #[test]
    fn straighten_keeps_centre() {
        let src = pic(41, 41);
        let mut e = edit([1, 0, 0, 1], [0.25, 0.25, 0.5, 0.5]);
        e.angle = 10.0;
        let out = render(&src, &e);
        let c = out.get_pixel(out.width() / 2, out.height() / 2);
        let s = src.get_pixel(20, 20);
        assert!((c[0] as i32 - s[0] as i32).abs() <= 1 && (c[1] as i32 - s[1] as i32).abs() <= 1);
    }
}
