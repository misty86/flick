//! Camera RAW (CR2, NEF, ARW, DNG): all four are TIFF containers that carry
//! one or more ready-made JPEG previews next to the sensor data. We pick the
//! largest baseline JPEG and show/edit that; there is no RAW development.

use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub struct Preview {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// EXIF orientation of the camera (1..=8).
    pub orientation: u32,
}

struct Tiff {
    f: File,
    le: bool,
    len: u64,
}

impl Tiff {
    fn read_at(&mut self, off: u64, n: usize) -> Option<Vec<u8>> {
        if off.checked_add(n as u64)? > self.len {
            return None;
        }
        self.f.seek(SeekFrom::Start(off)).ok()?;
        let mut b = vec![0u8; n];
        self.f.read_exact(&mut b).ok()?;
        Some(b)
    }
    fn u16(&self, b: &[u8]) -> u32 {
        let a = [b[0], b[1]];
        (if self.le { u16::from_le_bytes(a) } else { u16::from_be_bytes(a) }) as u32
    }
    fn u32(&self, b: &[u8]) -> u32 {
        let a = [b[0], b[1], b[2], b[3]];
        if self.le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) }
    }
}

#[derive(Default)]
struct Ifd {
    jpeg_off: Option<u32>,
    jpeg_len: Option<u32>,
    compression: Option<u32>,
    strips: Vec<u32>,
    strip_lens: Vec<u32>,
    sub_ifds: Vec<u32>,
    orientation: Option<u32>,
    next: u32,
}

/// Values of a SHORT/LONG entry (inline or at an offset).
fn values(t: &mut Tiff, typ: u32, count: u32, raw: &[u8]) -> Vec<u32> {
    let size = match typ {
        3 => 2,
        4 | 13 => 4,
        _ => return Vec::new(),
    };
    let count = count.min(4096) as usize;
    let total = size * count;
    let data = if total <= 4 { raw[..total].to_vec() } else { t.read_at(t.u32(raw) as u64, total).unwrap_or_default() };
    data.chunks_exact(size).map(|c| if size == 2 { t.u16(c) } else { t.u32(c) }).collect()
}

fn read_ifd(t: &mut Tiff, off: u32) -> Option<Ifd> {
    let nb = t.read_at(off as u64, 2)?;
    let n = t.u16(&nb) as usize;
    if n == 0 || n > 1000 {
        return None;
    }
    let body = t.read_at(off as u64 + 2, n * 12 + 4)?;
    let mut ifd = Ifd::default();
    for e in body[..n * 12].chunks_exact(12) {
        let tag = t.u16(&e[0..2]);
        let typ = t.u16(&e[2..4]);
        let count = t.u32(&e[4..8]);
        if !matches!(tag, 0x0103 | 0x0112 | 0x0111 | 0x0117 | 0x0201 | 0x0202 | 0x014A) {
            continue;
        }
        let vals = values(t, typ, count, &e[8..12]);
        let first = vals.first().copied();
        match tag {
            0x0103 => ifd.compression = first,
            0x0112 => ifd.orientation = first,
            0x0111 => ifd.strips = vals,
            0x0117 => ifd.strip_lens = vals,
            0x0201 => ifd.jpeg_off = first,
            0x0202 => ifd.jpeg_len = first,
            _ => ifd.sub_ifds = vals,
        }
    }
    ifd.next = t.u32(&body[n * 12..]);
    Some(ifd)
}

/// (width, height) of a baseline/progressive JPEG; None for lossless JPEG
/// (that's how DNG and CR2 store the sensor data itself) or garbage.
pub fn jpeg_size(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 4 || b[0] != 0xFF || b[1] != 0xD8 {
        return None;
    }
    let mut i = 2;
    while i + 9 < b.len() {
        if b[i] != 0xFF {
            return None;
        }
        let m = b[i + 1];
        if m == 0xFF {
            i += 1;
            continue;
        }
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        match m {
            0xC0 | 0xC1 | 0xC2 => {
                let h = u16::from_be_bytes([b[i + 5], b[i + 6]]) as u32;
                let w = u16::from_be_bytes([b[i + 7], b[i + 8]]) as u32;
                return (w > 0 && h > 0).then_some((w, h));
            }
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF | 0xDA => return None,
            _ => i += 2 + len,
        }
    }
    None
}

/// Largest embedded JPEG preview of a TIFF-based RAW file.
pub fn preview(path: &Path) -> Result<Preview, String> {
    let f = File::open(path).map_err(|e| format!("Не удалось открыть: {e}"))?;
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut t = Tiff { f, le: true, len };
    let head = t.read_at(0, 8).ok_or("Файл слишком короткий")?;
    t.le = match &head[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return Err("Неизвестный формат RAW".into()),
    };
    if t.u16(&head[2..4]) != 42 {
        return Err("Неизвестный формат RAW".into());
    }

    let mut queue = vec![t.u32(&head[4..8])];
    let mut seen = HashSet::new();
    let mut orientation = None;
    let mut cands: Vec<(u64, usize)> = Vec::new();
    let mut is_ifd0 = true;
    while let Some(off) = queue.pop() {
        if off == 0 || !seen.insert(off) || seen.len() > 64 {
            continue;
        }
        let Some(ifd) = read_ifd(&mut t, off) else { continue };
        if is_ifd0 {
            orientation = ifd.orientation;
            is_ifd0 = false;
        }
        if let (Some(o), Some(l)) = (ifd.jpeg_off, ifd.jpeg_len) {
            cands.push((o as u64, l as usize));
        }
        if matches!(ifd.compression, Some(6) | Some(7)) && ifd.strips.len() == 1 && ifd.strip_lens.len() == 1 {
            cands.push((ifd.strips[0] as u64, ifd.strip_lens[0] as usize));
        }
        queue.extend(ifd.sub_ifds.iter().copied());
        queue.push(ifd.next);
    }

    let mut best: Option<Preview> = None;
    for (off, n) in cands {
        if n < 64 || n > 200 << 20 {
            continue;
        }
        // Size check on the header first: lossless raw data can be huge.
        let Some(head) = t.read_at(off, n.min(64 << 10)) else { continue };
        let Some((w, h)) = jpeg_size(&head) else { continue };
        if best.as_ref().map(|b| (w as u64 * h as u64) <= (b.width as u64 * b.height as u64)).unwrap_or(false) {
            continue;
        }
        let Some(jpeg) = t.read_at(off, n) else { continue };
        best = Some(Preview { jpeg, width: w, height: h, orientation: 1 });
    }
    let mut p = best.ok_or("В RAW нет встроенного JPEG-превью")?;
    p.orientation = orientation.filter(|o| (1..=8).contains(o)).unwrap_or(1);
    Ok(p)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A tiny little-endian TIFF: IFD0 (orientation 6, small JPEG via 0x201)
    /// with one SubIFD holding a bigger JPEG strip.
    pub fn fake_raw(small: &[u8], big: &[u8]) -> Vec<u8> {
        let mut v = b"II*\0".to_vec();
        v.extend(8u32.to_le_bytes());
        let ifd0_entries = 4u16;
        let ifd0_len = 2 + ifd0_entries as u32 * 12 + 4;
        let sub_off = 8 + ifd0_len;
        let sub_entries = 3u16;
        let sub_len = 2 + sub_entries as u32 * 12 + 4;
        let small_off = sub_off + sub_len;
        let big_off = small_off + small.len() as u32;
        let ent = |v: &mut Vec<u8>, tag: u16, typ: u16, val: u32| {
            v.extend(tag.to_le_bytes());
            v.extend(typ.to_le_bytes());
            v.extend(1u32.to_le_bytes());
            v.extend(val.to_le_bytes());
        };
        v.extend(ifd0_entries.to_le_bytes());
        ent(&mut v, 0x0112, 3, 6);
        ent(&mut v, 0x014A, 4, sub_off);
        ent(&mut v, 0x0201, 4, small_off);
        ent(&mut v, 0x0202, 4, small.len() as u32);
        v.extend(0u32.to_le_bytes());
        v.extend(sub_entries.to_le_bytes());
        ent(&mut v, 0x0103, 3, 7);
        ent(&mut v, 0x0111, 4, big_off);
        ent(&mut v, 0x0117, 4, big.len() as u32);
        v.extend(0u32.to_le_bytes());
        v.extend(small);
        v.extend(big);
        v
    }

    pub fn jpeg(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, y| image::Rgb([(x * 7) as u8, (y * 5) as u8, 90]));
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90).encode_image(&img).unwrap();
        out
    }

    #[test]
    fn picks_largest_preview_and_orientation() {
        let (small, big) = (jpeg(16, 12), jpeg(64, 48));
        let path = std::env::temp_dir().join(format!("flick-raw-{}.dng", std::process::id()));
        std::fs::write(&path, fake_raw(&small, &big)).unwrap();
        let p = preview(&path).unwrap();
        assert_eq!((p.width, p.height, p.orientation), (64, 48, 6));
        assert_eq!(p.jpeg, big);
        let _ = std::fs::remove_file(&path);
    }
}
