#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// BossKung Downloader Setup: installs the program, or uninstalls it when started with --uninstall.

mod setup;

use serde::Serialize;
use std::path::PathBuf;
use tauri::{Emitter, Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_dialog::DialogExt;

#[derive(Serialize)]
struct Info {
    mode: &'static str, // "install" | "uninstall"
    version: &'static str,
    dir: String,
    installed: Option<setup::Installed>,
    size: u64,
    has_payload: bool,
}

fn uninstall_mode() -> bool {
    std::env::args().any(|a| a.eq_ignore_ascii_case("--uninstall"))
}

fn own_dir() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())).unwrap_or_default()
}

#[tauri::command]
fn get_info() -> Info {
    let installed = setup::installed();
    let size = setup::dir_size_needed();
    if uninstall_mode() {
        return Info { mode: "uninstall", version: setup::VERSION, dir: own_dir().to_string_lossy().into_owned(), installed, size, has_payload: false };
    }
    let dir = installed.as_ref().map(|i| i.dir.clone()).unwrap_or_else(|| setup::default_dir().to_string_lossy().into_owned());
    Info { mode: "install", version: setup::VERSION, dir, installed, size, has_payload: size > 0 }
}

#[tauri::command]
async fn pick_folder(app: tauri::AppHandle, start: Option<String>) -> Option<String> {
    let mut d = app.dialog().file().set_title("เลือกโฟลเดอร์ที่จะติดตั้ง");
    if let Some(s) = start.map(PathBuf::from) {
        let existing = s.ancestors().find(|p| p.is_dir()).map(|p| p.to_path_buf());
        if let Some(e) = existing {
            d = d.set_directory(e);
        }
    }
    d.blocking_pick_folder()
        .and_then(|p| p.into_path().ok())
        .map(|p| setup::normalize_dir(&p).to_string_lossy().into_owned())
}

#[tauri::command]
fn app_running() -> bool {
    setup::app_running()
}

#[derive(Serialize, Clone)]
struct Progress {
    percent: f64,
    file: String,
}

#[tauri::command]
async fn install(app: tauri::AppHandle, opts: setup::InstallOptions, close_running: bool) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if setup::app_running() {
            if !close_running {
                return Err("APP_RUNNING".to_string());
            }
            setup::close_app();
        }
        let emit = |percent: f64, file: &str| {
            let _ = app.emit("progress", Progress { percent, file: file.to_string() });
        };
        setup::install(&opts, &emit).map(|p| p.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn launch(path: String) -> Result<(), String> {
    let p = PathBuf::from(&path);
    std::process::Command::new(&p)
        .current_dir(p.parent().unwrap_or(&p))
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn uninstall(remove_settings: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || setup::uninstall(&own_dir(), remove_settings))
        .await
        .map_err(|e| e.to_string())?
}

/// Closes the setup. After an uninstall, also removes uninstall.exe and the empty folder.
#[tauri::command]
fn finish(app: tauri::AppHandle, uninstalled: bool) {
    if uninstalled {
        setup::schedule_self_delete(&own_dir());
    }
    app.exit(0);
}

/// `--silent`: install with defaults (or `--uninstall --silent`) without a window; exit code 0 = ok.
fn run_silent() -> ! {
    let result = if uninstall_mode() {
        setup::uninstall(&own_dir(), false).map(|_| setup::schedule_self_delete(&own_dir()))
    } else {
        if setup::app_running() {
            setup::close_app();
        }
        let dir = setup::installed().map(|i| i.dir).unwrap_or_else(|| setup::default_dir().to_string_lossy().into_owned());
        let opts = setup::InstallOptions { dir, desktop: true, start_menu: true };
        setup::install(&opts, &|_, _| {}).map(|exe| {
            // `--relaunch`: the app updated itself, so open the new version again
            if std::env::args().any(|a| a.eq_ignore_ascii_case("--relaunch")) {
                let _ = launch(exe.to_string_lossy().into_owned());
            }
        })
    };
    std::process::exit(if result.is_ok() { 0 } else { 1 })
}

fn main() {
    if std::env::args().any(|a| a.eq_ignore_ascii_case("--silent") || a == "/S") {
        run_silent();
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            // keep the setup's own browser data in temp, not in the user's AppData
            let data = std::env::temp_dir().join("bosskung-setup-webview");
            let title = if uninstall_mode() { "ถอนการติดตั้ง BossKung Downloader" } else { "ติดตั้ง BossKung Downloader" };
            WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title(title)
                .inner_size(780.0, 500.0)
                .resizable(false)
                .maximizable(false)
                .decorations(false)
                .shadow(true)
                .center()
                .background_color(tauri::window::Color(15, 17, 21, 255))
                .data_directory(data)
                .build()?;
            let _ = app.get_webview_window("main");
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![get_info, pick_folder, app_running, install, launch, uninstall, finish])
        .run(tauri::generate_context!())
        .expect("error while running BossKung Downloader Setup");
}
