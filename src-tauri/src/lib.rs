mod config;
mod edit;
mod ffmpeg;
mod library;
mod media;
mod meta;
mod raw;
mod serve;
mod update;

use std::path::PathBuf;
use std::sync::Mutex;

use serde::Serialize;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;

use config::Config;

pub struct AppState {
    cfg: Mutex<Config>,
    cfg_path: PathBuf,
    cache: PathBuf,
}

impl AppState {
    fn cfg(&self) -> Config {
        self.cfg.lock().unwrap().clone()
    }

    fn path_of(&self, kind: &str, rel: &str) -> Result<PathBuf, String> {
        let cfg = self.cfg();
        library::resolve(&PathBuf::from(cfg.root(kind)?), rel)
    }
}

#[derive(Serialize)]
struct Lists {
    inbox: Vec<library::Entry>,
    fav: Vec<library::Entry>,
    trash: Vec<library::Entry>,
}

#[tauri::command]
fn get_config(state: State<'_, AppState>) -> Config {
    state.cfg()
}

#[tauri::command]
fn save_config(state: State<'_, AppState>, cfg: Config) -> Result<(), String> {
    cfg.save(&state.cfg_path)?;
    *state.cfg.lock().unwrap() = cfg;
    Ok(())
}

#[tauri::command]
async fn pick_folder(app: AppHandle) -> Option<String> {
    app.dialog().file().blocking_pick_folder().map(|p| p.to_string())
}

#[tauri::command]
async fn scan_all(state: State<'_, AppState>) -> Result<Lists, String> {
    let cfg = state.cfg();
    let roots: Vec<PathBuf> =
        [&cfg.inbox, &cfg.fav, &cfg.trash].iter().filter(|s| !s.is_empty()).map(PathBuf::from).collect();
    let scan = |dir: &str| {
        let root = PathBuf::from(dir);
        let others: Vec<PathBuf> = roots.iter().filter(|r| **r != root).cloned().collect();
        library::scan(&root, &others)
    };
    Ok(Lists { inbox: scan(&cfg.inbox), fav: scan(&cfg.fav), trash: scan(&cfg.trash) })
}

#[tauri::command]
async fn photo_info(state: State<'_, AppState>, kind: String, rel: String) -> Result<meta::Info, String> {
    let path = state.path_of(&kind, &rel)?;
    tauri::async_runtime::spawn_blocking(move || meta::info(&path)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn move_entry(state: State<'_, AppState>, from: String, rel: String, to: String) -> Result<String, String> {
    let cfg = state.cfg();
    let from_root = PathBuf::from(cfg.root(&from)?);
    let to_root = PathBuf::from(cfg.root(&to)?);
    library::move_entry(&from_root, &rel, &to_root)
}

/// The picture for the editor, at most `max_side` px: [width u32 LE][height u32 LE][RGBA...].
/// Same decoding (orientation, RAW preview) as the final save.
#[tauri::command]
async fn edit_source(state: State<'_, AppState>, kind: String, rel: String, max_side: u32) -> Result<tauri::ipc::Response, String> {
    let path = state.path_of(&kind, &rel)?;
    tauri::async_runtime::spawn_blocking(move || {
        let _gate = media::HEAVY.enter();
        let img = media::load(&path, max_side.clamp(256, 8192))?;
        // Full-size dimensions, so the UI can show the output size of a crop.
        let full = meta::info(&path).ok().map(|i| (i.width, i.height)).unwrap_or((img.width(), img.height()));
        let rgba = img.to_rgba8();
        let mut out = Vec::with_capacity(16 + rgba.len());
        for v in [rgba.width(), rgba.height(), full.0, full.1] {
            out.extend(v.to_le_bytes());
        }
        out.extend_from_slice(rgba.as_raw());
        Ok(tauri::ipc::Response::new(out))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Save the edited copy next to the original; returns its relative path.
#[tauri::command]
async fn save_edit(state: State<'_, AppState>, kind: String, rel: String, edit: edit::Edit) -> Result<String, String> {
    let root = PathBuf::from(state.cfg().root(&kind)?);
    let path = library::resolve(&root, &rel)?;
    let dst = tauri::async_runtime::spawn_blocking(move || edit::save(&path, &edit))
        .await
        .map_err(|e| e.to_string())??;
    library::rel_of(&root, &dst).ok_or_else(|| "Некорректный путь".into())
}

/// Where ffmpeg was found (for video thumbnails / HEVC), or how to install it.
#[tauri::command]
fn ffmpeg_status() -> (Option<String>, String) {
    (ffmpeg::locate().map(|p| p.display().to_string()), ffmpeg::install_hint().to_string())
}

/// Make the playable H.264 copy of a video the system can't decode.
#[tauri::command]
async fn prepare_video(state: State<'_, AppState>, kind: String, rel: String) -> Result<(), String> {
    let path = state.path_of(&kind, &rel)?;
    let cache = state.cache.clone();
    tauri::async_runtime::spawn_blocking(move || media::video_copy(&cache, &path).map(|_| ()))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .register_asynchronous_uri_scheme_protocol("flick", |ctx, req, responder| {
            let app = ctx.app_handle().clone();
            std::thread::spawn(move || responder.respond(serve::handle(&app, &req)));
        })
        .setup(|app| {
            let cfg_path = app.path().app_config_dir()?.join("config.json");
            let cache = app.path().app_cache_dir()?;
            let cfg = Config::load(&cfg_path);
            {
                let cache = cache.clone();
                std::thread::spawn(move || media::prune(&cache));
            }
            app.manage(AppState { cfg: Mutex::new(cfg), cfg_path, cache });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            update::check_update,
            update::install_update,
            get_config,
            save_config,
            pick_folder,
            scan_all,
            photo_info,
            move_entry,
            edit_source,
            save_edit,
            ffmpeg_status,
            prepare_video
        ])
        .run(tauri::generate_context!())
        .expect("error while running Flick");
}
