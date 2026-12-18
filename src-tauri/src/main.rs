#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bgremove;
mod upscale;
mod inpaint;
mod cover;
mod deps;
mod downloader;
mod formats;
mod history;
mod presence;
mod progress;
mod settings;
mod songid;
mod stems;
mod subtitle;
mod burn;
mod link;
mod live;
mod updater;

use downloader::{Manager, Request, Tools};
use serde::Serialize;
use std::sync::{Arc, RwLock};
use tauri::{Emitter, Manager as _, State};
use tauri_plugin_dialog::DialogExt;

struct AppState {
    tools: Arc<RwLock<Tools>>,
    jobs: Manager,
    presence: presence::Presence,
    stems: stems::StemQueue,
    bg: bgremove::BgQueue,
    up: upscale::UpQueue,
    ip: Arc<inpaint::Eraser>,
    sub: subtitle::SubQueue,
    cover: cover::job::CoverQueue,
    burner: burn::Burner,
    live: live::session::Live,
    /// Kanit / Prompt from the page's files, for burning subtitles
    fonts: Arc<Vec<(String, Vec<u8>)>>,
    pasted: std::sync::atomic::AtomicU64,
}

/// A bosskung:// link the app was started with, kept until the page asks for it.
#[derive(Default)]
struct StartLink(std::sync::Mutex<Option<link::Link>>);

#[tauri::command]
fn take_link(start: State<'_, StartLink>) -> Option<link::Link> {
    start.0.lock().unwrap().take()
}

fn show_main(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

#[derive(Serialize)]
struct ToolStatus {
    ytdlp_version: Option<String>,
    ffmpeg: bool,
    /// components that are missing or do not run
    missing: usize,
}

#[tauri::command]
async fn fetch_info(url: String, state: State<'_, AppState>) -> Result<downloader::Fetched, String> {
    let tools = state.tools.read().unwrap().clone();
    tauri::async_runtime::spawn_blocking(move || downloader::fetch(&tools, &url))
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
fn save_settings(value: settings::Settings, state: State<'_, AppState>) -> Result<(), String> {
    state.jobs.set_parallel(value.concurrency as usize);
    settings::save(&value)
}

/// Lists all clips of a playlist (used by "โหลดทั้ง Playlist นี้" on a watch?v=…&list= link).
#[tauri::command]
async fn fetch_playlist(url: String, state: State<'_, AppState>) -> Result<formats::PlaylistInfo, String> {
    let tools = state.tools.read().unwrap().clone();
    tauri::async_runtime::spawn_blocking(move || downloader::fetch_playlist(&tools, &url))
        .await
        .map_err(|e| e.to_string())?
}

/// Windows only shows notifications from an app whose id (AppUserModelID) it knows.
/// Registering the id under HKCU gives the toasts the app's name and icon.
fn register_toast_id() {
    use std::os::windows::process::CommandExt;
    let dir = std::path::PathBuf::from(std::env::var("APPDATA").unwrap_or_default()).join("BossKung Downloader");
    let icon = dir.join("icon.png");
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(&icon, include_bytes!("../icons/128x128@2x.png"));
    let key = r"HKCU\Software\Classes\AppUserModelId\com.bosskung.downloader";
    for (name, value) in [("DisplayName", "BossKung Downloader".to_string()), ("IconUri", icon.to_string_lossy().into_owned())] {
        let _ = std::process::Command::new("reg")
            .args(["add", key, "/v", name, "/t", "REG_EXPAND_SZ", "/d", &value, "/f"])
            .creation_flags(0x0800_0000)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// "เพลงนี้คือเพลงอะไร?" for a link: fingerprints `section` (default first 2 minutes) of its audio.
#[tauri::command]
async fn identify_song(url: String, section: Option<[f64; 2]>, state: State<'_, AppState>) -> Result<Option<songid::Song>, String> {
    let tools = state.tools.read().unwrap().clone();
    tauri::async_runtime::spawn_blocking(move || songid::identify_url(&tools, &url, section))
        .await
        .map_err(|e| e.to_string())?
}

/// The same for a file on this computer.
#[tauri::command]
async fn identify_file(path: String, state: State<'_, AppState>) -> Result<Option<songid::Song>, String> {
    let tools = state.tools.read().unwrap().clone();
    tauri::async_runtime::spawn_blocking(move || songid::identify_file(&tools, std::path::Path::new(&path)))
        .await
        .map_err(|e| e.to_string())?
}

/// Opens a YouTube / Spotify search for a found song in the default browser.
/// Only these two sites: the page never chooses the address itself.
#[tauri::command]
fn open_song_search(site: String, query: String) -> Result<(), String> {
    let url = songid::search_url(&site, &query).ok_or("ไม่รู้จักเว็บนี้")?;
    std::process::Command::new("explorer").arg(url).spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// แยกเสียง: queue a song (link or file); progress comes as "stem-job" events.
#[tauri::command]
fn stems_start(req: stems::StemRequest, state: State<'_, AppState>) -> u64 {
    state.stems.start(req)
}

#[tauri::command]
fn stems_cancel(id: u64, state: State<'_, AppState>) {
    state.stems.cancel(id)
}

/// Bytes the first separation in `mode` still has to download (models + runtime); 0 = ready.
#[tauri::command]
fn stems_missing(mode: stems::Mode) -> u64 {
    stems::missing_bytes(mode)
}

/// Loudness outline of one separated part, for the timeline.
#[tauri::command]
async fn stem_peaks(path: String, state: State<'_, AppState>) -> Result<Vec<f32>, String> {
    let tools = state.tools.read().unwrap().clone();
    tauri::async_runtime::spawn_blocking(move || stems::peaks(&tools, std::path::Path::new(&path), 1200))
        .await
        .map_err(|e| e.to_string())?
}

/// "ดาวน์โหลด" on a separated song: one mixed file or a file per part; returns what was made.
#[tauri::command]
async fn stems_export(req: stems::ExportRequest, state: State<'_, AppState>) -> Result<String, String> {
    let tools = state.tools.read().unwrap().clone();
    tauri::async_runtime::spawn_blocking(move || stems::export(&tools, &req)).await.map_err(|e| e.to_string())?
}

/// The job was removed from the list: delete its parts from the work folder.
#[tauri::command]
fn stems_discard(folder: String) {
    stems::discard(&folder)
}

/// File picker for songs to separate.
#[tauri::command]
async fn pick_audio_file(app: tauri::AppHandle) -> Option<String> {
    app.dialog()
        .file()
        .set_title("เลือกไฟล์เพลง")
        .add_filter("เพลงและวิดีโอ", &["mp3", "wav", "m4a", "flac", "ogg", "opus", "aac", "wma", "mp4", "mkv", "webm", "mov"])
        .blocking_pick_file()
        .and_then(|p| p.into_path().ok())
        .map(|p| p.to_string_lossy().into_owned())
}

// ---------- ตัดพื้นหลัง ----------

#[tauri::command]
fn bg_start(path: String, state: State<'_, AppState>) -> u64 {
    state.bg.start(path)
}

/// "ขยายรูป": scale 2 or 4, kind "photo" or "anime".
#[tauri::command]
fn up_start(path: String, scale: u32, kind: upscale::Kind, state: State<'_, AppState>) -> u64 {
    state.up.start(path, scale, kind)
}

#[tauri::command]
fn up_cancel(id: u64, state: State<'_, AppState>) {
    state.up.cancel(id);
}

/// Bytes to download before the first picture of this kind (0 = ready).
#[tauri::command]
fn up_missing(kind: upscale::Kind) -> u64 {
    upscale::missing_bytes(kind)
}

#[tauri::command]
async fn up_export(items: Vec<upscale::ExportItem>, dir: String) -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || upscale::export(&items, &dir)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn up_discard(file: String) {
    upscale::discard(&file);
}

/// Bytes to download before the first erase (0 = ready).
#[tauri::command]
fn ip_missing() -> u64 {
    inpaint::missing_bytes()
}

/// Lets the page show a picture opened for ลบสิ่งของ.
#[tauri::command]
fn ip_open(path: String, app: tauri::AppHandle) {
    let _ = app.asset_protocol_scope().allow_file(&path);
}

/// The painted mask (PNG, white = remove) as the raw body; the picture's path in x-src.
/// Model download progress goes out as "ip-pack" events.
#[tauri::command]
async fn ip_erase(request: tauri::ipc::Request<'_>, app: tauri::AppHandle, state: State<'_, AppState>) -> Result<inpaint::Done, String> {
    let tauri::ipc::InvokeBody::Raw(data) = request.body() else {
        return Err("ไม่ได้รับส่วนที่ระบาย".into());
    };
    let src = percent_decode(request.headers().get("x-src").and_then(|v| v.to_str().ok()).unwrap_or(""));
    let (data, ip) = (data.clone(), state.ip.clone());
    tauri::async_runtime::spawn_blocking(move || ip.erase(&src, &data, &|pct| { let _ = app.emit("ip-pack", pct); }))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn ip_save(path: String, dir: String, name: String, ext: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || inpaint::save(&path, &dir, &name, &ext)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn ip_discard(file: String) {
    inpaint::discard(&file);
}

/// "ซับอัตโนมัติ": transcribe a video/audio file; progress and the result go out as "sub-job".
#[tauri::command]
fn sub_start(path: String, words: String, state: State<'_, AppState>) -> u64 {
    state.sub.start(path, words)
}

#[tauri::command]
fn sub_cancel(id: u64, state: State<'_, AppState>) {
    state.sub.cancel(id);
}

/// Bytes to download before the first transcription (0 = ready).
#[tauri::command]
fn sub_missing() -> u64 {
    subtitle::missing_bytes()
}

/// Lets the page play a clip opened for subtitles.
#[tauri::command]
fn sub_open(path: String, app: tauri::AppHandle) {
    let _ = app.asset_protocol_scope().allow_file(&path);
}

/// One frame at `t` with the subtitles (ASS from the page) drawn, as the burned video will show it.
#[tauri::command]
async fn sub_preview(path: String, ass: String, t: f64, state: State<'_, AppState>) -> Result<String, String> {
    let tools = state.tools.read().unwrap().clone();
    let fonts = state.fonts.clone();
    tauri::async_runtime::spawn_blocking(move || burn::preview(&tools, &fonts, &path, &ass, t)).await.map_err(|e| e.to_string())?
}

/// Burns the subtitles into "<name> (ซับ).mp4" next to the clip, or with `alpha` makes the see-through
/// "<name> (ซับ พื้นใส).mov" to lay over it in an editor; progress goes out as "sub-burn".
#[tauri::command]
fn sub_burn(path: String, ass: String, name: String, duration: f64, alpha: Option<bool>, app: tauri::AppHandle, state: State<'_, AppState>) -> u64 {
    let tools = state.tools.read().unwrap().clone();
    state.burner.start(app, tools, state.fonts.clone(), path, ass, name, duration, alpha.unwrap_or(false))
}

#[tauri::command]
fn sub_burn_cancel(id: u64, state: State<'_, AppState>) {
    state.burner.cancel(id);
}

// ---- ไลฟ์ ----
fn live_nvenc(state: &AppState) -> bool {
    state.tools.read().unwrap().ffmpeg_dir.as_ref().map(|d| burn::has_nvenc(&d.join("ffmpeg.exe"))).unwrap_or(false)
}

#[tauri::command]
async fn live_devices(state: State<'_, AppState>) -> Result<live::devices::Devices, String> {
    let tools = state.tools.read().unwrap().clone();
    tauri::async_runtime::spawn_blocking(move || live::devices::list(&tools)).await.map_err(|e| e.to_string())
}

/// The saved settings with keys masked, and what will not work as set.
#[tauri::command]
fn live_get_config(state: State<'_, AppState>) -> (live::config::LiveConfig, Vec<String>) {
    let c = live::config::load();
    let w = live::config::warnings(&c, live_nvenc(&state));
    (live::config::masked_copy(&c), w)
}

/// Saves the page's settings (a key sent back masked keeps the stored key); returns the warnings.
#[tauri::command]
fn live_save_config(config: live::config::LiveConfig, state: State<'_, AppState>) -> Result<Vec<String>, String> {
    let c = live::config::with_keys(config, &live::config::load());
    live::config::save(&c)?;
    Ok(live::config::warnings(&c, live_nvenc(&state)))
}

/// Server URL and bitrate to start a new destination with.
#[tauri::command]
fn live_defaults(platform: live::config::Platform, height: u32, fps: u32, vertical: bool) -> (String, u32) {
    (live::config::default_url(platform).to_string(), live::config::default_kbps(height, fps, vertical))
}

#[tauri::command]
fn live_preview(config: live::config::LiveConfig, state: State<'_, AppState>) -> Result<(), String> {
    state.live.preview(live::config::with_keys(config, &live::config::load()))
}

#[tauri::command]
fn live_start(config: live::config::LiveConfig, state: State<'_, AppState>) -> Result<(), String> {
    let c = live::config::with_keys(config, &live::config::load());
    live::config::save(&c)?;
    state.live.start(c)
}

/// ซับสด on / off during a preview or a live (no restart).
#[tauri::command]
fn live_sub_toggle(on: bool, state: State<'_, AppState>) {
    state.live.set_live_sub(on);
}

/// Bytes still to download for ซับสด (0 = ready).
#[tauri::command]
fn live_sub_missing() -> u64 {
    stems::missing_files(&subtitle::live_files())
}

/// Downloads the ซับสด files; progress goes out as "live-sub-pack" (0..100).
#[tauri::command]
async fn live_sub_prepare(app: tauri::AppHandle) -> Result<(), String> {
    use tauri::Emitter;
    tauri::async_runtime::spawn_blocking(move || {
        let pack = stems::ensure_files(subtitle::live_files(), &|pct| {
            let _ = app.emit("live-sub-pack", pct);
        })?;
        // the card's first-use preparation happens now, not during a live
        let _ = app.emit("live-sub-pack", 100.0);
        live::livesub::warm_up(&pack)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// A picture or a video for a ไลฟ์ layer.
// ---------- AI Cover ----------

/// Bytes still to download before a cover can run (0 = ready).
#[tauri::command]
fn cover_missing() -> u64 {
    stems::missing_files(&cover::job::files())
}

#[tauri::command]
fn cover_start(req: cover::job::CoverRequest, state: State<'_, AppState>) -> u64 {
    state.cover.start(req)
}

/// The selected voice's sample with an effects preset on it, to hear before making a cover.
#[tauri::command]
async fn cover_fx_preview(voice: String, fx: String, amount: f32, state: State<'_, AppState>) -> Result<String, String> {
    let tools = state.tools.read().unwrap().clone();
    tauri::async_runtime::spawn_blocking(move || cover::job::fx_preview(&tools, &cover::library::root(), &voice, &fx, amount))
        .await
        .map_err(|e| e.to_string())?
}

/// The key of a song file (None when it can't be told), shown on the key control.
#[tauri::command]
async fn cover_song_key(path: String, state: State<'_, AppState>) -> Result<Option<cover::key::SongKey>, String> {
    let tools = state.tools.read().unwrap().clone();
    tauri::async_runtime::spawn_blocking(move || cover::job::song_key(&tools, std::path::Path::new(&path)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
fn cover_cancel(id: u64, state: State<'_, AppState>) {
    state.cover.cancel(id)
}

#[tauri::command]
fn voices_list() -> Vec<cover::library::Card> {
    cover::library::list(&cover::library::root())
}

#[tauri::command]
async fn voice_import(pth: String, name: String, image: Option<String>) -> Result<cover::library::Card, String> {
    tauri::async_runtime::spawn_blocking(move || {
        cover::library::import(&cover::library::root(), std::path::Path::new(&pth), &name, image.as_deref().map(std::path::Path::new))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn voice_update(id: String, name: Option<String>, fav: Option<bool>, image: Option<String>) -> Result<cover::library::Card, String> {
    cover::library::update(&cover::library::root(), &id, name, fav, image.as_deref().map(std::path::Path::new))
}

#[tauri::command]
fn voice_delete(id: String) -> Result<(), String> {
    cover::library::delete(&cover::library::root(), &id)
}

/// File pickers for the AI Cover tab: "pth" (voice model), "image", "song".
#[tauri::command]
async fn cover_pick(kind: String, app: tauri::AppHandle) -> Option<String> {
    use tauri_plugin_dialog::DialogExt;
    let (label, ext): (&str, &[&str]) = match kind.as_str() {
        "pth" => ("โมเดลเสียง RVC", &["pth"]),
        "image" => ("รูปภาพ", &cover::library::IMAGE_TYPES),
        _ => ("เพลง / วิดีโอ", &["mp3", "wav", "m4a", "flac", "ogg", "opus", "aac", "mp4", "mkv", "mov", "webm"]),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    app.dialog().file().add_filter(label, ext).pick_file(move |f| {
        let _ = tx.send(f.and_then(|f| f.into_path().ok()).map(|p| p.to_string_lossy().into_owned()));
    });
    tauri::async_runtime::spawn_blocking(move || rx.recv().ok().flatten()).await.ok().flatten()
}

#[tauri::command]
async fn live_pick_file(kind: String, app: tauri::AppHandle) -> Option<String> {
    use tauri_plugin_dialog::DialogExt;
    let (label, ext): (&str, &[&str]) = if kind == "video" {
        ("วิดีโอ", &["mp4", "mov", "mkv", "webm", "avi", "gif"])
    } else {
        ("รูปภาพ", &["png", "jpg", "jpeg", "webp", "bmp", "gif"])
    };
    let (tx, rx) = std::sync::mpsc::channel();
    app.dialog().file().add_filter(label, ext).pick_file(move |f| {
        let _ = tx.send(f.and_then(|f| f.into_path().ok()).map(|p| p.to_string_lossy().into_owned()));
    });
    tauri::async_runtime::spawn_blocking(move || rx.recv().ok().flatten()).await.ok().flatten()
}

/// "ใช้กับไลฟ์" / scene switch while previewing or live: the encoder restarts with these scenes.
#[tauri::command]
fn live_apply(config: live::config::LiveConfig, state: State<'_, AppState>) -> Result<(), String> {
    let c = live::config::with_keys(config, &live::config::load());
    live::config::save(&c)?;
    state.live.apply(&c)
}

#[tauri::command]
fn live_stop(state: State<'_, AppState>) {
    state.live.stop();
}

#[tauri::command]
fn live_gains(gains: live::audio::Gains, state: State<'_, AppState>) {
    state.live.set_gains(gains);
}

#[tauri::command]
fn live_toggle(id: String, on: bool, state: State<'_, AppState>) {
    state.live.toggle(&id, on);
}

#[tauri::command]
fn live_status(state: State<'_, AppState>) -> live::session::Status {
    state.live.status()
}

/// Upload speed and advice for the enabled destinations' total bitrate.
#[tauri::command]
async fn live_net_test(total_kbps: u32) -> Result<(u32, String), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let k = live::net::upload_kbps()?;
        Ok((k, live::net::suggest(k, total_kbps)))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn sub_save_srt(text: String, dir: String, name: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || subtitle::save_srt(&text, &dir, &name)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn bg_cancel(id: u64, state: State<'_, AppState>) {
    state.bg.cancel(id);
}

/// Bytes to download before the first picture (0 = ready).
#[tauri::command]
fn bg_missing() -> u64 {
    bgremove::missing_bytes()
}

#[tauri::command]
async fn pick_images(app: tauri::AppHandle) -> Vec<String> {
    app.dialog()
        .file()
        .set_title("เลือกรูปภาพ")
        .add_filter("รูปภาพ", &bgremove::EXTENSIONS)
        .blocking_pick_files()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| p.into_path().ok())
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

/// A picture pasted with Ctrl+V: the page sends its bytes as the raw request body.
#[tauri::command]
async fn bg_paste(request: tauri::ipc::Request<'_>, state: State<'_, AppState>) -> Result<String, String> {
    let tauri::ipc::InvokeBody::Raw(data) = request.body() else {
        return Err("ไม่ได้รับรูปที่วาง".into());
    };
    let n = state.pasted.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let data = data.clone();
    tauri::async_runtime::spawn_blocking(move || bgremove::save_pasted(&data, n)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn bg_export(items: Vec<bgremove::ExportItem>, dir: String) -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || bgremove::export(&items, &dir)).await.map_err(|e| e.to_string())?
}

/// A picture's bytes (raw response), so the editor's canvas can draw and export it.
#[tauri::command]
async fn bg_read(path: String) -> Result<tauri::ipc::Response, String> {
    let data = tauri::async_runtime::spawn_blocking(move || bgremove::read_picture(&path)).await.map_err(|e| e.to_string())??;
    Ok(tauri::ipc::Response::new(data))
}

/// The edited picture as the raw body; folder, name and type in headers (URI-encoded).
#[tauri::command]
async fn bg_save_edited(request: tauri::ipc::Request<'_>) -> Result<String, String> {
    let tauri::ipc::InvokeBody::Raw(data) = request.body() else {
        return Err("ไม่ได้รับรูป".into());
    };
    let header = |k: &str| -> String {
        let v = request.headers().get(k).and_then(|v| v.to_str().ok()).unwrap_or("");
        percent_decode(v)
    };
    let (dir, name, ext, data) = (header("x-dir"), header("x-name"), header("x-ext"), data.clone());
    tauri::async_runtime::spawn_blocking(move || bgremove::save_edited(&data, &dir, &name, &ext)).await.map_err(|e| e.to_string())?
}

/// Undoes encodeURIComponent (headers carry only ASCII).
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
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

#[tauri::command]
fn bg_discard(file: String) {
    bgremove::discard(&file);
}

/// The page sends what Discord should show; the presence thread rate-limits it.
#[tauri::command]
fn set_presence(status: presence::Status, state: State<'_, AppState>) {
    state.presence.set(status);
}

#[tauri::command]
fn history_list() -> Vec<history::Listed> {
    history::list()
}

#[tauri::command]
fn history_remove(file: String) -> Result<(), String> {
    history::remove(&file)
}

#[tauri::command]
fn history_clear() -> Result<(), String> {
    history::clear()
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
        // first: a second copy started by a bosskung:// link hands it over and quits
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_main(app)))
        .plugin(tauri_plugin_deep_link::init())
        .manage(StartLink::default())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .setup(|app| {
            std::thread::spawn(register_toast_id);
            {
                use tauri_plugin_deep_link::DeepLinkExt;
                // our own installer doesn't know about bosskung://: point it at this exe
                // on every start (HKCU\Software\Classes\bosskung; the uninstaller removes it)
                let _ = app.deep_link().register_all();
                let first = app.deep_link().get_current().ok().flatten().unwrap_or_default();
                *app.state::<StartLink>().0.lock().unwrap() = first.iter().find_map(|u| link::parse(u.as_str()));
                let handle = app.handle().clone();
                app.deep_link().on_open_url(move |e| {
                    if let Some(l) = e.urls().iter().find_map(|u| link::parse(u.as_str())) {
                        show_main(&handle);
                        let _ = handle.emit("open-link", l);
                    }
                });
            }
            let tools = Arc::new(RwLock::new(downloader::find_tools(app.path().resource_dir().ok())));
            let jobs = Manager::new(app.handle().clone(), tools.clone(), settings::load().concurrency as usize);
            let stems = stems::StemQueue::new(app.handle().clone(), tools.clone());
            let bg = bgremove::BgQueue::new(app.handle().clone());
            let up = upscale::UpQueue::new(app.handle().clone());
            let ip = Arc::new(inpaint::Eraser::new());
            let sub = subtitle::SubQueue::new(app.handle().clone(), tools.clone());
            let cover = cover::job::CoverQueue::new(app.handle().clone(), tools.clone());
            // voice pictures / samples, and finished covers, play in the page
            let _ = std::fs::create_dir_all(cover::library::root());
            let _ = app.asset_protocol_scope().allow_directory(cover::library::root(), true);
            let _ = app.asset_protocol_scope().allow_directory(cover::job::out_dir(), false);
            let _ = std::fs::create_dir_all(cover::fx::preview_root());
            let _ = app.asset_protocol_scope().allow_directory(cover::fx::preview_root(), false);
            let fonts = Arc::new(burn::FONTS.iter().filter_map(|f| app.asset_resolver().get(f.to_string()).map(|a| (f.to_string(), a.bytes))).collect::<Vec<_>>());
            let _ = app.asset_protocol_scope().allow_directory(burn::work_root(), false);
            let _ = app.asset_protocol_scope().allow_directory(inpaint::work_root(), false);
            let live = live::session::Live::new(app.handle().clone(), tools.clone(), fonts.clone());
            app.manage(AppState { tools, jobs, presence: presence::Presence::start(), stems, bg, up, ip, sub, cover, burner: burn::Burner::new(), live, fonts, pasted: Default::default() });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            fetch_info,
            take_link,
            cover_missing,
            cover_start,
            cover_fx_preview,
            cover_cancel,
            cover_song_key,
            voices_list,
            voice_import,
            voice_update,
            voice_delete,
            cover_pick,
            bg_start,
            up_start,
            up_cancel,
            up_missing,
            up_export,
            up_discard,
            ip_missing,
            ip_open,
            ip_erase,
            ip_save,
            ip_discard,
            sub_start,
            sub_cancel,
            sub_missing,
            sub_open,
            sub_save_srt,
            sub_preview,
            sub_burn,
            sub_burn_cancel,
            live_devices,
            live_get_config,
            live_defaults,
            live_save_config,
            live_preview,
            live_start,
            live_stop,
            live_apply,
            live_pick_file,
            live_sub_toggle,
            live_sub_missing,
            live_sub_prepare,
            live_gains,
            live_toggle,
            live_status,
            live_net_test,
            bg_cancel,
            bg_missing,
            pick_images,
            bg_paste,
            bg_export,
            bg_discard,
            bg_read,
            bg_save_edited,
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
            fetch_playlist,
            history_list,
            set_presence,
            identify_song,
            identify_file,
            open_song_search,
            stems_start,
            stems_cancel,
            stems_missing,
            pick_audio_file,
            stem_peaks,
            stems_export,
            stems_discard,
            history_remove,
            history_clear,
            pick_folder,
            open_in_explorer
        ])
        .build(tauri::generate_context!())
        .expect("error while running BossKung Downloader")
        .run(|app, event| {
            // no stream may keep running after the window is gone
            if let tauri::RunEvent::Exit = event {
                if let Some(s) = app.try_state::<AppState>() {
                    s.live.stop();
                }
            }
        });
}

#[cfg(test)]
mod tests {
    #[test]
    fn decodes_uri_components() {
        assert_eq!(super::percent_decode("%E0%B8%A3%E0%B8%B9%E0%B8%9B%201"), "รูป 1");
        assert_eq!(super::percent_decode("C%3A%5CUsers%5Cyou"), "C:\\Users\\you");
        assert_eq!(super::percent_decode("50%"), "50%");
    }
}
