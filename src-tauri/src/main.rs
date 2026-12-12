#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod deps;
mod downloader;
mod formats;
mod progress;
mod settings;
mod updater;

use downloader::{Manager, Request, Tools};
use serde::Serialize;
use std::sync::{Arc, RwLock};
use tauri::{Emitter, Manager as _, State};
use tauri_plugin_dialog::DialogExt;

struct AppState {
    tools: Arc<RwLock<Tools>>,
    jobs: Manager,
}

#[derive(Serialize)]
struct ToolStatus {
    ytdlp_version: Option<String>,
    ffmpeg: bool,
    /// components that are missing or do not run
    missing: usize,
}

#[tauri::command]
async fn fetch_info(url: String, state: State<'_, AppState>) -> Result<formats::VideoInfo, String> {
    let tools = state.tools.read().unwrap().clone();
    tauri::async_runtime::spawn_blocking(move || downloader::fetch_info(&tools, &url))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
fn start_download(req: Request, state: State<'_, AppState>) -> u64 {
    state.jobs.start(req)
}

#[tauri::command]
fn cancel_download(id: u64, state: State<'_, AppState>) {
    state.jobs.cancel(id)
}

#[tauri::command]
async fn tool_status(state: State<'_, AppState>) -> Result<ToolStatus, String> {
    let tools = state.tools.read().unwrap().clone();
    tauri::async_runtime::spawn_blocking(move || ToolStatus {
        ytdlp_version: downloader::version(&tools),
        ffmpeg: tools.ffmpeg_dir.is_some(),
        missing: deps::status(&tools).iter().filter(|c| !c.ok).count(),
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn update_ytdlp(state: State<'_, AppState>) -> Result<String, String> {
    let tools = state.tools.read().unwrap().clone();
    tauri::async_runtime::spawn_blocking(move || downloader::update(&tools))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn deps_status(state: State<'_, AppState>) -> Result<Vec<deps::Component>, String> {
    let tools = state.tools.read().unwrap().clone();
    tauri::async_runtime::spawn_blocking(move || deps::status(&tools))
        .await
        .map_err(|e| e.to_string())
}

/// Downloads the given components (official sources, checksum-checked) into bin\,
/// emitting "deps" progress, then makes the downloader use them.
#[tauri::command]
async fn install_deps(app: tauri::AppHandle, ids: Vec<String>, state: State<'_, AppState>) -> Result<(), String> {
    let tools = state.tools.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let bin = deps::bin_dir()?;
        let result = ids.iter().try_for_each(|id| {
            deps::install(id, &bin, &|p| {
                let _ = app.emit("deps", p);
            })
        });
        // pick up whatever was installed, even when a later component failed
        *tools.write().unwrap() = downloader::find_tools(app.path().resource_dir().ok());
        result
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Ok(None) = already the latest version.
#[tauri::command]
async fn check_app_update() -> Result<Option<updater::AppUpdate>, String> {
    tauri::async_runtime::spawn_blocking(|| updater::check(env!("CARGO_PKG_VERSION")))
        .await
        .map_err(|e| e.to_string())?
}

#[derive(Serialize, Clone)]
struct UpdateProgress {
    done: u64,
    total: u64,
}

/// Downloads the new setup (emitting "app-update" progress) and returns its path.
#[tauri::command]
async fn download_app_update(app: tauri::AppHandle, update: updater::AppUpdate) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let emit = |done: u64, total: u64| {
            let _ = app.emit("app-update", UpdateProgress { done, total });
        };
        updater::download(&update, &emit).map(|p| p.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Runs the downloaded setup silently; it replaces the files and reopens the app, so this app exits.
#[tauri::command]
fn install_app_update(app: tauri::AppHandle, path: String) -> Result<(), String> {
    let p = std::path::PathBuf::from(&path);
    if p.parent() != Some(std::env::temp_dir().join("bosskung-update").as_path()) || !p.is_file() {
        return Err("ไม่พบไฟล์อัปเดต".into());
    }
    updater::run_setup(&p)?;
    app.exit(0);
    Ok(())
}

#[tauri::command]
fn get_settings() -> settings::Settings {
    settings::load()
}

#[tauri::command]
fn save_settings(value: settings::Settings) -> Result<(), String> {
    settings::save(&value)
}

#[tauri::command]
async fn pick_folder(app: tauri::AppHandle, start: Option<String>) -> Option<String> {
    let mut d = app.dialog().file().set_title("เลือกโฟลเดอร์สำหรับเก็บไฟล์");
    if let Some(s) = start.filter(|s| std::path::Path::new(s).is_dir()) {
        d = d.set_directory(s);
    }
    d.blocking_pick_folder()
        .and_then(|p| p.into_path().ok())
        .map(|p| p.to_string_lossy().into_owned())
}

/// Opens Explorer: a file is shown selected in its folder; a folder is opened
/// (created first only when `create` is set, i.e. the save folder). A missing file
/// opens its folder instead, never creates anything.
#[tauri::command]
fn open_in_explorer(path: String, create: Option<bool>) -> Result<(), String> {
    let p = std::path::Path::new(&path);
    let mut c = std::process::Command::new("explorer");
    if p.is_file() {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.raw_arg(format!("/select,\"{}\"", path));
        }
    } else if p.is_dir() {
        c.arg(p);
    } else if create.unwrap_or(false) {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
        c.arg(p);
    } else if let Some(parent) = p.parent().filter(|d| d.is_dir()) {
        c.arg(parent);
    } else {
        return Err("ไม่พบไฟล์หรือโฟลเดอร์นี้แล้ว".into());
    }
    c.spawn().map(|_| ()).map_err(|e| e.to_string())
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let tools = Arc::new(RwLock::new(downloader::find_tools(app.path().resource_dir().ok())));
            let jobs = Manager::new(app.handle().clone(), tools.clone());
            app.manage(AppState { tools, jobs });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            fetch_info,
            start_download,
            cancel_download,
            tool_status,
            update_ytdlp,
            app_version,
            deps_status,
            install_deps,
            check_app_update,
            download_app_update,
            install_app_update,
            get_settings,
            save_settings,
            pick_folder,
            open_in_explorer
        ])
        .run(tauri::generate_context!())
        .expect("error while running BossKung Downloader");
}
