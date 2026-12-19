//! Optional ffmpeg, looked up on the system (PATH, winget, Homebrew...), for
//! video: list thumbnails, and a playable H.264 copy when the system can't
//! decode a clip (HEVC on Windows without the codec extension).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

pub fn install_hint() -> &'static str {
    if cfg!(target_os = "macos") {
        "Для превью видео в списке нужен ffmpeg: brew install ffmpeg, затем ⟳ (R)"
    } else {
        "Для превью видео и роликов в HEVC нужен ffmpeg: winget install Gyan.FFmpeg, затем ⟳ (R)"
    }
}

fn exe(name: &str) -> String {
    if cfg!(windows) { format!("{name}.exe") } else { name.to_string() }
}

fn candidates() -> Vec<PathBuf> {
    let ff = exe("ffmpeg");
    let mut v: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).map(|d| d.join(&ff)).collect())
        .unwrap_or_default();
    #[cfg(windows)]
    {
        // A running app doesn't see PATH changes made by winget after it started.
        if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            v.push(local.join(r"Microsoft\WinGet\Links").join(&ff));
            if let Ok(rd) = std::fs::read_dir(local.join(r"Microsoft\WinGet\Packages")) {
                for pkg in rd.flatten().filter(|e| e.file_name().to_string_lossy().to_lowercase().contains("ffmpeg")) {
                    for e in walkdir::WalkDir::new(pkg.path()).max_depth(3).into_iter().flatten() {
                        if e.file_name().to_string_lossy().eq_ignore_ascii_case(&ff) {
                            v.push(e.into_path());
                        }
                    }
                }
            }
        }
        if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
            v.push(home.join(r"scoop\shims").join(&ff));
        }
        v.push(PathBuf::from(r"C:\ProgramData\chocolatey\bin").join(&ff));
        v.push(PathBuf::from(r"C:\ffmpeg\bin").join(&ff));
    }
    #[cfg(not(windows))]
    {
        // Apps started from Finder don't get the shell's PATH.
        for d in ["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"] {
            v.push(Path::new(d).join(&ff));
        }
    }
    v
}

static FOUND: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Path to ffmpeg, searched again while it is missing (so installing it
/// doesn't need a restart).
pub fn locate() -> Option<PathBuf> {
    let mut found = FOUND.lock().unwrap();
    if let Some(p) = found.as_ref().filter(|p| p.is_file()) {
        return Some(p.clone());
    }
    *found = candidates().into_iter().find(|p| p.is_file());
    found.clone()
}

fn command(program: &Path) -> Command {
    let mut c = Command::new(program);
    c.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console flashing up
    }
    c
}

/// One frame of a video as JPEG bytes (a second in, or the first frame of a short clip).
pub fn video_frame(path: &Path, max_side: u32) -> Option<Vec<u8>> {
    let ff = locate()?;
    let scale = format!("scale=w='min(iw,{max_side})':h='min(ih,{max_side})':force_original_aspect_ratio=decrease");
    for at in ["1", "0"] {
        let out = command(&ff)
            .args(["-v", "error", "-ss", at, "-i"])
            .arg(path)
            .args(["-frames:v", "1", "-vf", &scale, "-f", "image2pipe", "-c:v", "mjpeg", "-q:v", "4", "-"])
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if out.status.success() && out.stdout.len() > 100 {
            return Some(out.stdout);
        }
    }
    None
}

/// An H.264/AAC copy (max 1080p) that every webview plays.
pub fn transcode(path: &Path, out: &Path) -> Result<(), String> {
    let ff = locate().ok_or_else(|| install_hint().to_string())?;
    let tmp = out.with_extension("part.mp4");
    let res = command(&ff)
        .args(["-v", "error", "-y", "-i"])
        .arg(path)
        .args([
            "-map", "0:v:0", "-map", "0:a:0?",
            "-vf", "scale=w='min(iw,1920)':h='min(ih,1920)':force_original_aspect_ratio=decrease:force_divisible_by=2",
            "-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p",
            "-c:a", "aac", "-b:a", "192k",
            "-movflags", "+faststart",
        ])
        .arg(&tmp)
        .stdout(Stdio::null())
        .output()
        .map_err(|e| format!("Не удалось запустить ffmpeg: {e}"))?;
    if !res.status.success() {
        let _ = std::fs::remove_file(&tmp);
        let err = String::from_utf8_lossy(&res.stderr);
        return Err(format!("ffmpeg: {}", err.lines().last().unwrap_or("ошибка")));
    }
    std::fs::rename(&tmp, out).map_err(|e| e.to_string())
}
