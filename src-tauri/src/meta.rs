//! EXIF: what the card shows (date, camera, exposure), orientation, and
//! small surgery on a JPEG's EXIF block (lossless rotation via the
//! Orientation tag, carrying EXIF over to edited copies).

use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use exif::{In, Tag, Value};
use serde::Serialize;

use crate::library::{self, Kind};

#[derive(Serialize, Default)]
pub struct Info {
    /// "image", "raw" or "video".
    pub kind: &'static str,
    pub format: String,
    /// As displayed (orientation applied); 0 if unknown.
    pub width: u32,
    pub height: u32,
    pub size: u64,
    pub taken: Option<String>,
    pub camera: Option<String>,
    pub lens: Option<String>,
    /// "f/1.8 · 1/120 s · ISO 200 · 26 mm"
    pub exposure: Option<String>,
    /// RAW: size of the embedded preview the app shows.
    pub preview: Option<(u32, u32)>,
}

fn read_exif(path: &Path) -> Option<exif::Exif> {
    let mut r = BufReader::new(File::open(path).ok()?);
    exif::Reader::new().read_from_container(&mut r).ok()
}

fn ascii(e: &exif::Exif, tag: Tag) -> Option<String> {
    match &e.get_field(tag, In::PRIMARY)?.value {
        Value::Ascii(v) => v
            .iter()
            .map(|s| String::from_utf8_lossy(s).trim_matches(char::from(0)).trim().to_string())
            .find(|s| !s.is_empty()),
        _ => None,
    }
}

fn shown(e: &exif::Exif, tag: Tag) -> Option<String> {
    let f = e.get_field(tag, In::PRIMARY)?;
    let s = f.display_value().with_unit(e).to_string();
    (!s.is_empty()).then_some(s)
}

/// "1/125 s", "1/1280 s", "2.5 s"
fn exposure_time(e: &exif::Exif) -> Option<String> {
    let Value::Rational(v) = &e.get_field(Tag::ExposureTime, In::PRIMARY)?.value else { return None };
    let r = v.first()?;
    if r.num == 0 || r.denom == 0 {
        return None;
    }
    let t = r.num as f64 / r.denom as f64;
    Some(if t >= 0.3 {
        format!("{} s", ((t * 10.0).round() / 10.0))
    } else {
        format!("1/{} s", (1.0 / t).round())
    })
}

/// EXIF orientation (1..=8) of a regular image file; 1 when absent.
pub fn orientation(path: &Path) -> u32 {
    read_exif(path)
        .and_then(|e| e.get_field(Tag::Orientation, In::PRIMARY).and_then(|f| f.value.get_uint(0)))
        .filter(|o| (1..=8).contains(o))
        .unwrap_or(1)
}

pub fn swaps_axes(orientation: u32) -> bool {
    (5..=8).contains(&orientation)
}

pub fn info(path: &Path) -> Result<Info, String> {
    let md = std::fs::metadata(path).map_err(|e| format!("Файл не найден: {e}"))?;
    let kind = library::kind_of(path).ok_or("Неподдерживаемый формат")?;
    let ext = library::ext_of(path);
    let mut info = Info {
        kind: match kind {
            Kind::Raw => "raw",
            Kind::Video => "video",
            _ => "image",
        },
        format: match ext.as_str() {
            "jpg" | "jpeg" => "JPEG".into(),
            "tif" | "tiff" => "TIFF".into(),
            e => e.to_uppercase(),
        },
        size: md.len(),
        ..Default::default()
    };
    if kind == Kind::Video {
        return Ok(info);
    }

    let exif = read_exif(path);
    let orient = exif
        .as_ref()
        .and_then(|e| e.get_field(Tag::Orientation, In::PRIMARY).and_then(|f| f.value.get_uint(0)))
        .unwrap_or(1);

    if kind == Kind::Raw {
        if let Ok(p) = crate::raw::preview(path) {
            let (w, h) = if swaps_axes(p.orientation) { (p.height, p.width) } else { (p.width, p.height) };
            info.preview = Some((w, h));
            info.width = w;
            info.height = h;
        }
    } else if let Ok((w, h)) = image::ImageReader::open(path)
        .and_then(|r| r.with_guessed_format())
        .map_err(|e| e.to_string())
        .and_then(|r| r.into_dimensions().map_err(|e| e.to_string()))
    {
        (info.width, info.height) = if swaps_axes(orient) { (h, w) } else { (w, h) };
    }

    if let Some(e) = &exif {
        info.taken = ascii(e, Tag::DateTimeOriginal)
            .or_else(|| ascii(e, Tag::DateTime))
            // "2024:07:12 18:43:10" -> "2024-07-12 18:43"
            .map(|s| {
                let s: String = s.chars().take(16).collect();
                s.replacen(':', "-", 2)
            });
        let make = ascii(e, Tag::Make);
        let model = ascii(e, Tag::Model);
        info.camera = match (make, model) {
            // "Canon" + "Canon EOS R6" -> "Canon EOS R6"; "SONY" + "ILCE-7M3" -> "SONY ILCE-7M3"
            (Some(mk), Some(md)) => {
                let brand = mk.split_whitespace().next().unwrap_or("").to_lowercase();
                Some(if md.to_lowercase().starts_with(&brand) { md } else { format!("{mk} {md}") })
            }
            (a, b) => a.or(b),
        };
        info.lens = ascii(e, Tag::LensModel);
        let parts: Vec<String> = [
            shown(e, Tag::FNumber),
            exposure_time(e),
            e.get_field(Tag::PhotographicSensitivity, In::PRIMARY)
                .and_then(|f| f.value.get_uint(0))
                .map(|v| format!("ISO {v}")),
            shown(e, Tag::FocalLength),
        ]
        .into_iter()
        .flatten()
        .collect();
        if !parts.is_empty() {
            info.exposure = Some(parts.join(" · "));
        }
    }
    Ok(info)
}

// ---------- orientation algebra ----------

/// 2x2 matrices on centred (x right, y down) coordinates, stored -> displayed,
/// for EXIF orientations 1..=8.
pub const ORIENT: [[i32; 4]; 8] = [
    [1, 0, 0, 1],   // 1 normal
    [-1, 0, 0, 1],  // 2 mirror horizontal
    [-1, 0, 0, -1], // 3 rotate 180
    [1, 0, 0, -1],  // 4 mirror vertical
    [0, 1, 1, 0],   // 5 transpose
    [0, -1, 1, 0],  // 6 rotate 90 CW
    [0, -1, -1, 0], // 7 transverse
    [0, 1, -1, 0],  // 8 rotate 90 CCW
];

pub fn mat_mul(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
    [a[0] * b[0] + a[1] * b[2], a[0] * b[1] + a[1] * b[3], a[2] * b[0] + a[3] * b[2], a[2] * b[1] + a[3] * b[3]]
}

/// The orientation that shows the stored pixels as `m` applied to how
/// orientation `o` shows them.
pub fn compose(o: u32, m: [i32; 4]) -> Option<u32> {
    let t = mat_mul(m, ORIENT[(o.clamp(1, 8) - 1) as usize]);
    ORIENT.iter().position(|x| *x == t).map(|i| i as u32 + 1)
}

// ---------- JPEG EXIF block ----------

/// Byte range of the APP1 "Exif" segment (marker included) in a JPEG.
fn exif_segment(jpeg: &[u8]) -> Option<(usize, usize)> {
    if jpeg.len() < 4 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 {
        return None;
    }
    let mut i = 2;
    while i + 4 <= jpeg.len() && jpeg[i] == 0xFF {
        let m = jpeg[i + 1];
        if m == 0xDA || m == 0xD9 {
            break;
        }
        let len = u16::from_be_bytes([jpeg[i + 2], jpeg[i + 3]]) as usize;
        let end = i + 2 + len;
        if end > jpeg.len() {
            break;
        }
        if m == 0xE1 && jpeg[i + 4..end].starts_with(b"Exif\0\0") {
            return Some((i, end));
        }
        i = end;
    }
    None
}

struct TiffView<'a> {
    b: &'a mut [u8],
    le: bool,
}

impl TiffView<'_> {
    fn new(b: &mut [u8]) -> Option<TiffView<'_>> {
        let le = match b.get(0..2)? {
            b"II" => true,
            b"MM" => false,
            _ => return None,
        };
        Some(TiffView { b, le })
    }
    fn u16(&self, at: usize) -> Option<u16> {
        let s = self.b.get(at..at + 2)?;
        Some(if self.le { u16::from_le_bytes([s[0], s[1]]) } else { u16::from_be_bytes([s[0], s[1]]) })
    }
    fn u32(&self, at: usize) -> Option<u32> {
        let s = self.b.get(at..at + 4)?;
        let a = [s[0], s[1], s[2], s[3]];
        Some(if self.le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) })
    }
    fn put_u16(&mut self, at: usize, v: u16) {
        let bytes = if self.le { v.to_le_bytes() } else { v.to_be_bytes() };
        self.b[at..at + 2].copy_from_slice(&bytes);
    }
    fn ifd0(&self) -> Option<(usize, usize)> {
        let off = self.u32(4)? as usize;
        let n = self.u16(off)? as usize;
        (off + 2 + n * 12 + 4 <= self.b.len()).then_some((off, n))
    }
    /// Set IFD0's Orientation (SHORT) in place; false if the tag isn't there.
    fn set_orientation(&mut self, o: u16) -> bool {
        let Some((off, n)) = self.ifd0() else { return false };
        for k in 0..n {
            let e = off + 2 + k * 12;
            if self.u16(e) == Some(0x0112) && self.u16(e + 2) == Some(3) {
                self.put_u16(e + 8, o);
                return true;
            }
        }
        false
    }
    /// Unlink IFD1 (the embedded thumbnail), which no longer matches an edited picture.
    fn drop_thumbnail(&mut self) {
        if let Some((off, n)) = self.ifd0() {
            let at = off + 2 + n * 12;
            self.b[at..at + 4].copy_from_slice(&[0; 4]);
        }
    }
}

/// A minimal APP1 Exif segment holding just the Orientation tag.
fn orientation_segment(o: u16) -> Vec<u8> {
    let mut tiff = b"II*\0".to_vec();
    tiff.extend(8u32.to_le_bytes());
    tiff.extend(1u16.to_le_bytes());
    tiff.extend(0x0112u16.to_le_bytes());
    tiff.extend(3u16.to_le_bytes());
    tiff.extend(1u32.to_le_bytes());
    tiff.extend((o as u32).to_le_bytes());
    tiff.extend(0u32.to_le_bytes());
    let mut seg = vec![0xFF, 0xE1];
    seg.extend(((2 + 6 + tiff.len()) as u16).to_be_bytes());
    seg.extend(b"Exif\0\0");
    seg.extend(tiff);
    seg
}

/// The same JPEG, untouched pixel data, with EXIF Orientation set to `o`.
/// None when the file has EXIF without an Orientation tag (adding one
/// would mean rewriting the whole block).
pub fn with_orientation(jpeg: &[u8], o: u32) -> Option<Vec<u8>> {
    match exif_segment(jpeg) {
        Some((s, e)) => {
            let mut out = jpeg.to_vec();
            let mut t = TiffView::new(&mut out[s + 10..e])?;
            t.set_orientation(o as u16).then_some(out)
        }
        None => {
            if jpeg.len() < 2 || jpeg[0..2] != [0xFF, 0xD8] {
                return None;
            }
            let mut out = Vec::with_capacity(jpeg.len() + 40);
            out.extend(&jpeg[..2]);
            out.extend(orientation_segment(o as u16));
            out.extend(&jpeg[2..]);
            Some(out)
        }
    }
}

/// A RAW preview carries no EXIF of its own: give it the camera's orientation
/// so the webview shows it upright. Existing Exif segments are replaced.
pub fn tag_preview(jpeg: Vec<u8>, o: u32) -> Vec<u8> {
    if o == 1 {
        return jpeg;
    }
    let mut body = jpeg;
    while let Some((s, e)) = exif_segment(&body) {
        body.drain(s..e);
    }
    with_orientation(&body, o).unwrap_or(body)
}

/// The source JPEG's EXIF, ready to put into an edited copy: orientation
/// reset to normal (the pixels are already upright), thumbnail dropped.
pub fn exif_for_copy(src_jpeg: &[u8]) -> Option<Vec<u8>> {
    let (s, e) = exif_segment(src_jpeg)?;
    let mut seg = src_jpeg[s..e].to_vec();
    {
        let mut t = TiffView::new(&mut seg[10..])?;
        t.set_orientation(1);
        t.drop_thumbnail();
    }
    Some(seg)
}

/// Put an APP1 segment right after SOI of an encoded JPEG.
pub fn insert_segment(jpeg: Vec<u8>, seg: &[u8]) -> Vec<u8> {
    if jpeg.len() < 2 {
        return jpeg;
    }
    let mut out = Vec::with_capacity(jpeg.len() + seg.len());
    out.extend(&jpeg[..2]);
    out.extend(seg);
    out.extend(&jpeg[2..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orientation_composition() {
        let cw = [0, -1, 1, 0];
        let flip_h = [-1, 0, 0, 1];
        assert_eq!(compose(1, cw), Some(6));
        assert_eq!(compose(6, cw), Some(3));
        assert_eq!(compose(3, cw), Some(8));
        assert_eq!(compose(8, cw), Some(1));
        assert_eq!(compose(1, flip_h), Some(2));
        assert_eq!(compose(6, flip_h), Some(5));
        // Every orientation is reachable and the table is a group.
        for o in 1..=8 {
            for m in ORIENT {
                assert!(compose(o, m).is_some());
            }
        }
    }

    #[test]
    fn lossless_orientation_round_trip() {
        let jpeg = crate::raw::tests::jpeg(40, 20);
        let rotated = with_orientation(&jpeg, 6).unwrap();
        let path = std::env::temp_dir().join(format!("flick-orient-{}.jpg", std::process::id()));
        std::fs::write(&path, &rotated).unwrap();
        assert_eq!(orientation(&path), 6);
        // Pixel data untouched: everything after our segment is the original.
        assert_eq!(&rotated[rotated.len() - (jpeg.len() - 2)..], &jpeg[2..]);
        // Patching an existing tag keeps the size.
        let again = with_orientation(&rotated, 3).unwrap();
        assert_eq!(again.len(), rotated.len());
        std::fs::write(&path, &again).unwrap();
        assert_eq!(orientation(&path), 3);
        let copy = exif_for_copy(&again).unwrap();
        let out = insert_segment(jpeg.clone(), &copy);
        std::fs::write(&path, &out).unwrap();
        assert_eq!(orientation(&path), 1);
        let _ = std::fs::remove_file(&path);
    }
}
