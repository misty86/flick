//! Library: scanning the three folders and moving files between them
//! (keeping the sub-folder structure).

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::Serialize;
use walkdir::WalkDir;

/// Shown by the webview as is.
pub const WEB_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "bmp"];
/// Decoded by us, shown as a converted JPEG.
pub const TIFF_EXTS: &[&str] = &["tif", "tiff"];
/// Camera RAW: the embedded JPEG preview is shown.
pub const RAW_EXTS: &[&str] = &["cr2", "nef", "arw", "dng"];
pub const VIDEO_EXTS: &[&str] = &["mp4", "mov"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Web,
    Tiff,
    Raw,
    Video,
}

pub fn ext_of(p: &Path) -> String {
    p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

pub fn kind_of(p: &Path) -> Option<Kind> {
    let ext = ext_of(p);
    let e = ext.as_str();
    if WEB_EXTS.contains(&e) {
        Some(Kind::Web)
    } else if TIFF_EXTS.contains(&e) {
        Some(Kind::Tiff)
    } else if RAW_EXTS.contains(&e) {
        Some(Kind::Raw)
    } else if VIDEO_EXTS.contains(&e) {
        Some(Kind::Video)
    } else {
        None
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

#[derive(Serialize, Clone)]
pub struct Entry {
    pub rel: String,
    pub size: u64,
    /// Modification time, seconds since 1970.
    pub mtime: u64,
}

pub fn rel_of(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    Some(rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"))
}

pub fn mtime_of(md: &fs::Metadata) -> u64 {
    md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0)
}

/// All photos and videos under `root`, as '/'-separated relative paths, sorted.
/// Directories in `exclude` (the other two library folders, if nested) are skipped.
pub fn scan(root: &Path, exclude: &[PathBuf]) -> Vec<Entry> {
    if root.as_os_str().is_empty() || !root.is_dir() {
        return Vec::new();
    }
    let exclude = exclude.to_vec();
    let mut out: Vec<Entry> = WalkDir::new(root)
        .follow_links(true)
        .into_iter()
        .filter_entry(move |e| {
            let name = e.file_name().to_string_lossy();
            // Hidden files, including macOS "._" AppleDouble junk on external drives.
            if e.depth() > 0 && name.starts_with('.') {
                return false;
            }
            !(e.file_type().is_dir() && e.depth() > 0 && exclude.iter().any(|x| same_dir(e.path(), x)))
        })
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file() && kind_of(e.path()).is_some())
        .filter_map(|e| {
            let md = e.metadata().ok()?;
            Some(Entry { rel: rel_of(root, e.path())?, size: md.len(), mtime: mtime_of(&md) })
        })
        .collect();
    out.sort_by_cached_key(|e| e.rel.to_lowercase());
    out
}

/// Join a relative path from the UI onto a root, refusing anything that escapes it.
pub fn resolve(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let relp = Path::new(rel);
    if rel.is_empty() || relp.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err("Недопустимый путь".into());
    }
    Ok(root.join(relp))
}

pub fn unique_target(dst: PathBuf) -> PathBuf {
    if !dst.exists() {
        return dst;
    }
    let stem = dst.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = dst.extension().map(|s| s.to_string_lossy().into_owned());
    let parent = dst.parent().map(Path::to_path_buf).unwrap_or_default();
    (2..)
        .map(|i| {
            let name = match &ext {
                Some(e) => format!("{stem} ({i}).{e}"),
                None => format!("{stem} ({i})"),
            };
            parent.join(name)
        })
        .find(|p| !p.exists())
        .unwrap()
}

fn move_file(src: &Path, dst: &Path) -> io::Result<()> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(rename_err) => {
            // Different drive: copy, then remove the original only once the copy is complete.
            if dst.exists() || !src.exists() {
                return Err(rename_err);
            }
            fs::copy(src, dst)?;
            if let Err(e) = fs::remove_file(src) {
                let _ = fs::remove_file(dst);
                return Err(e);
            }
            Ok(())
        }
    }
}

/// Editor sidecars that belong to a photo: IMG_1.xmp or IMG_1.CR2.xmp.
fn sidecars(src: &Path) -> Vec<PathBuf> {
    let (Some(dir), Some(stem), Some(name)) = (src.parent(), src.file_stem(), src.file_name()) else {
        return Vec::new();
    };
    let stem = stem.to_string_lossy().to_lowercase();
    let name = name.to_string_lossy().to_lowercase();
    // Another photo with the same stem (IMG_1.JPG next to IMG_1.CR2) shares IMG_1.xmp: leave that one alone.
    let shared = fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(Result::ok).any(|e| {
                let p = e.path();
                p != src
                    && kind_of(&p).is_some()
                    && p.file_stem().map(|s| s.to_string_lossy().to_lowercase() == stem).unwrap_or(false)
            })
        })
        .unwrap_or(false);
    let mut wanted = vec![format!("{name}.xmp")];
    if !shared {
        wanted.push(format!("{stem}.xmp"));
    }
    fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.file_name().map(|n| wanted.contains(&n.to_string_lossy().to_lowercase())).unwrap_or(false)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Move `rel` from one root to another, keeping its sub-path (and its .xmp
/// sidecar). Returns the new relative path (it differs if a file with that
/// name existed).
pub fn move_entry(from_root: &Path, rel: &str, to_root: &Path) -> Result<String, String> {
    if to_root.as_os_str().is_empty() {
        return Err("Папка назначения не выбрана в настройках".into());
    }
    let src = resolve(from_root, rel)?;
    if !src.is_file() {
        return Err(format!("Файл не найден: {}", src.display()));
    }
    let dst = unique_target(resolve(to_root, rel)?);
    let dst_dir = dst.parent().ok_or("Некорректный путь")?.to_path_buf();
    fs::create_dir_all(&dst_dir).map_err(|e| format!("Не удалось создать папку: {e}"))?;
    let side = sidecars(&src);
    move_file(&src, &dst).map_err(|e| format!("Не удалось перенести: {e}"))?;

    let renamed = dst.file_stem() != src.file_stem();
    for s in side {
        let name = s.file_name().unwrap().to_string_lossy().into_owned();
        // Keep the sidecar matching a renamed "IMG_1 (2).jpg".
        let name = if renamed {
            let (src_stem, dst_stem) = (src.file_stem().unwrap().to_string_lossy(), dst.file_stem().unwrap().to_string_lossy());
            format!("{dst_stem}{}", &name[src_stem.len().min(name.len())..])
        } else {
            name
        };
        let target = dst_dir.join(name);
        if !target.exists() {
            let _ = move_file(&s, &target);
        }
    }

    if let Some(src_dir) = src.parent() {
        // Remove directories left completely empty, up to (not including) the root.
        let mut dir = src_dir.to_path_buf();
        while dir != from_root && dir.starts_with(from_root) {
            if fs::remove_dir(&dir).is_err() {
                break;
            }
            match dir.parent() {
                Some(p) => dir = p.to_path_buf(),
                None => break,
            }
        }
    }

    rel_of(to_root, &dst).ok_or_else(|| "Некорректный путь".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_rejects_escapes() {
        let root = Path::new("photos");
        assert!(resolve(root, "../secret.jpg").is_err());
        assert!(resolve(root, "").is_err());
        assert!(resolve(root, "2024/Trip/IMG_1.jpg").is_ok());
    }

    #[test]
    fn move_keeps_structure_sidecars_and_undo_works() {
        let base = std::env::temp_dir().join(format!("flick-test-{}", std::process::id()));
        let (inbox, fav) = (base.join("inbox"), base.join("fav"));
        let trip = inbox.join("2024").join("Trip");
        fs::create_dir_all(&trip).unwrap();
        fs::write(trip.join("IMG_1.CR2"), b"raw").unwrap();
        fs::write(trip.join("IMG_1.CR2.xmp"), b"x").unwrap();
        fs::write(trip.join("IMG_2.jpg"), b"j").unwrap();
        fs::write(trip.join("IMG_2.xmp"), b"x").unwrap();
        fs::write(trip.join("notes.txt"), b"t").unwrap();

        let rel = move_entry(&inbox, "2024/Trip/IMG_1.CR2", &fav).unwrap();
        assert_eq!(rel, "2024/Trip/IMG_1.CR2");
        assert!(fav.join("2024/Trip/IMG_1.CR2.xmp").is_file());
        assert!(!trip.join("IMG_1.CR2.xmp").exists());
        assert_eq!(scan(&inbox, &[]).len(), 1);

        let rel2 = move_entry(&inbox, "2024/Trip/IMG_2.jpg", &fav).unwrap();
        assert!(fav.join("2024/Trip/IMG_2.xmp").is_file());
        // The folder still holds notes.txt, so it stays.
        assert!(trip.join("notes.txt").is_file());

        // Undo back into the inbox.
        move_entry(&fav, &rel2, &inbox).unwrap();
        assert!(trip.join("IMG_2.jpg").is_file() && trip.join("IMG_2.xmp").is_file());

        // Name collision gets a suffix instead of overwriting; the sidecar follows the new name.
        fs::write(fav.join("2024/Trip/IMG_2.jpg"), b"other").unwrap();
        let rel3 = move_entry(&inbox, "2024/Trip/IMG_2.jpg", &fav).unwrap();
        assert_eq!(rel3, "2024/Trip/IMG_2 (2).jpg");
        assert!(fav.join("2024/Trip/IMG_2 (2).xmp").is_file());

        let _ = fs::remove_dir_all(&base);
    }
}
