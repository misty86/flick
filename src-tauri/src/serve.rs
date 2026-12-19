//! The `flick:` protocol the webview loads pictures from:
//!   /thumb/<kind>/<rel>   list thumbnail (cached JPEG)
//!   /view/<kind>/<rel>    the picture for the card (original bytes, or a JPEG for TIFF/RAW)
//!   /file/<kind>/<rel>    original bytes with Range support (video)
//!   /vcopy/<kind>/<rel>   H.264 copy of a video (after video_copy made it)
//! Only files inside the three configured folders are served.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use tauri::http::{header, Request, Response, StatusCode};
use tauri::{AppHandle, Manager};

use crate::library::{self, Kind};
use crate::{media, meta, raw, AppState};

/// Largest piece of a file sent per range request.
const CHUNK: u64 = 4 << 20;

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn mime(path: &Path) -> &'static str {
    match library::ext_of(path).as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        _ => "application/octet-stream",
    }
}

fn reply(status: StatusCode, ctype: &str, body: Vec<u8>) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, ctype)
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(header::CACHE_CONTROL, "max-age=86400")
        .body(body)
        .unwrap()
}

fn not_found(msg: &str) -> Response<Vec<u8>> {
    let mut r = reply(StatusCode::NOT_FOUND, "text/plain; charset=utf-8", msg.as_bytes().to_vec());
    r.headers_mut().insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    r
}

/// A byte range of a file: 206 when asked for a range, else 200 with all of it.
fn ranged(path: &Path, ctype: &str, range: Option<&str>) -> Response<Vec<u8>> {
    let Ok(mut f) = File::open(path) else { return not_found("нет файла") };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let parsed = range.and_then(|r| r.strip_prefix("bytes=")).and_then(|r| {
        let (a, b) = r.split_once('-')?;
        let start: u64 = if a.is_empty() { len.saturating_sub(b.parse().ok()?) } else { a.parse().ok()? };
        let end: u64 = if a.is_empty() || b.is_empty() { len.saturating_sub(1) } else { b.parse::<u64>().ok()?.min(len - 1) };
        Some((start, end))
    });
    let Some((start, end)) = parsed else {
        let mut body = Vec::with_capacity(len as usize);
        if f.read_to_end(&mut body).is_err() {
            return not_found("ошибка чтения");
        }
        let mut r = reply(StatusCode::OK, ctype, body);
        r.headers_mut().insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
        return r;
    };
    if len == 0 || start > end || start >= len {
        return Response::builder()
            .status(StatusCode::RANGE_NOT_SATISFIABLE)
            .header(header::CONTENT_RANGE, format!("bytes */{len}"))
            .body(Vec::new())
            .unwrap();
    }
    let end = end.min(start + CHUNK - 1);
    let mut body = vec![0u8; (end - start + 1) as usize];
    if f.seek(SeekFrom::Start(start)).is_err() || f.read_exact(&mut body).is_err() {
        return not_found("ошибка чтения");
    }
    Response::builder()
        .status(StatusCode::PARTIAL_CONTENT)
        .header(header::CONTENT_TYPE, ctype)
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{len}"))
        .body(body)
        .unwrap()
}

pub fn handle(app: &AppHandle, req: &Request<Vec<u8>>) -> Response<Vec<u8>> {
    let state = app.state::<AppState>();
    let mut parts = req.uri().path().trim_start_matches('/').splitn(3, '/');
    let (Some(op), Some(kind), Some(rel)) = (parts.next(), parts.next(), parts.next()) else {
        return not_found("bad url");
    };
    let rel = pct_decode(rel);
    let path = match state.path_of(kind, &rel) {
        Ok(p) if p.is_file() => p,
        _ => return not_found("нет файла"),
    };
    let range = req.headers().get(header::RANGE).and_then(|v| v.to_str().ok());

    match op {
        "thumb" => match media::thumbnail(&state.cache, &path) {
            Ok(b) => reply(StatusCode::OK, "image/jpeg", b),
            Err(e) => not_found(&e),
        },
        "view" => match library::kind_of(&path) {
            Some(Kind::Web) => ranged(&path, mime(&path), None),
            Some(Kind::Tiff) => match media::tiff_view(&state.cache, &path) {
                Ok(b) => reply(StatusCode::OK, "image/jpeg", b),
                Err(e) => not_found(&e),
            },
            Some(Kind::Raw) => match raw::preview(&path) {
                Ok(p) => reply(StatusCode::OK, "image/jpeg", meta::tag_preview(p.jpeg, p.orientation)),
                Err(e) => not_found(&e),
            },
            _ => not_found("не картинка"),
        },
        "file" => ranged(&path, mime(&path), range),
        "vcopy" => match media::video_copy(&state.cache, &path) {
            Ok(p) => ranged(&p, "video/mp4", range),
            Err(e) => not_found(&e),
        },
        _ => not_found("bad url"),
    }
}
