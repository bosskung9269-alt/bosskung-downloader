// Runs yt-dlp: fetches clip info, and downloads one job at a time from a queue.
use crate::formats::{parse_info, VideoInfo};
use crate::progress::{friendly_error, parse_line, Line, FILE_TAG, PROGRESS_TAG};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug, Serialize)]
pub struct Tools {
    pub ytdlp: PathBuf,
    pub ffmpeg_dir: Option<PathBuf>,
    /// bin/deno.exe: YouTube needs a JavaScript runtime to unlock its stream links
    pub deno: Option<PathBuf>,
    /// bin/fpcalc.exe (Chromaprint): audio fingerprints for "which song is this?"
    pub fpcalc: Option<PathBuf>,
}

/// Looks for bin/yt-dlp.exe and bin/ffmpeg.exe next to the app (installed),
/// in the resource folder, or in src-tauri/bin (development).
pub fn find_tools(resource_dir: Option<PathBuf>) -> Tools {
    let mut dirs: Vec<PathBuf> = vec![];
    if let Some(r) = resource_dir {
        dirs.push(r.join("bin"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            dirs.push(d.join("bin"));
        }
    }
    if cfg!(debug_assertions) {
        dirs.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin"));
    }
    let find = |name: &str| dirs.iter().map(|d| d.join(name)).find(|p| p.is_file());
    Tools {
        ytdlp: find("yt-dlp.exe").unwrap_or_else(|| PathBuf::from("yt-dlp")),
        ffmpeg_dir: find("ffmpeg.exe").and_then(|p| p.parent().map(Path::to_path_buf)),
        deno: find("deno.exe"),
        fpcalc: find("fpcalc.exe"),
    }
}

pub fn ytdlp(tools: &Tools) -> Command {
    let mut c = Command::new(&tools.ytdlp);
    // without --encoding, yt-dlp.exe writes to a pipe in the Windows code page and drops Thai
    // letters, so the file path it prints would point at a file that does not exist
    c.args(["--encoding", "utf-8"]);
    if let Some(d) = &tools.deno {
        c.arg("--js-runtimes").arg(format!("deno:{}", d.display()));
    }
    c
        .env("PYTHONUTF8", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    c.creation_flags(CREATE_NO_WINDOW);
    c
}

pub fn last_error(stderr: &str) -> String {
    stderr
        .lines()
        .filter_map(|l| match parse_line(l) {
            Line::Error(e) => Some(e),
            _ => None,
        })
        .last()
        .unwrap_or_else(|| stderr.lines().last().unwrap_or("").to_string())
}

pub fn fetch_info(tools: &Tools, url: &str) -> Result<VideoInfo, String> {
    let url = url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("กรุณาวางลิงก์ที่ขึ้นต้นด้วย http:// หรือ https://".into());
    }
    let out = ytdlp(tools)
        .args(["-J", "--no-playlist", "--no-warnings", "--", url])
        .output()
        .map_err(|e| format!("เปิดตัวโหลด (yt-dlp) ไม่ได้: {e}"))?;
    if !out.status.success() {
        return Err(friendly_error(&last_error(&String::from_utf8_lossy(&out.stderr))));
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(|e| format!("อ่านข้อมูลคลิปไม่ได้: {e}"))?;
    Ok(parse_info(&v))
}

/// What a pasted link turned out to be.
#[derive(Serialize, Debug)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Fetched {
    Video {
        info: VideoInfo,
        /// an earlier download of this clip whose file is still there
        seen: Option<crate::history::Entry>,
        /// the playlist page when the link was `watch?v=…&list=PL…`
        playlist_url: Option<String>,
    },
    Playlist {
        list: crate::formats::PlaylistInfo,
    },
}

pub fn fetch(tools: &Tools, url: &str) -> Result<Fetched, String> {
    let url = url.trim();
    if crate::formats::is_playlist_url(url) {
        return fetch_playlist(tools, url).map(|list| Fetched::Playlist { list });
    }
    let info = fetch_info(tools, url)?;
    let seen = crate::history::find(&info.key, &info.url);
    let playlist_url = crate::formats::playlist_of_watch_url(url).map(|id| format!("https://www.youtube.com/playlist?list={id}"));
    Ok(Fetched::Video { info, seen, playlist_url })
}

/// Lists a playlist or channel quickly (titles only, no formats), up to MAX_PLAYLIST clips.
pub fn fetch_playlist(tools: &Tools, url: &str) -> Result<crate::formats::PlaylistInfo, String> {
    let mut url = url.trim().trim_end_matches('/').to_string();
    // a bare channel page lists its tabs; its videos are under /videos
    let lower = url.to_ascii_lowercase();
    if (lower.contains("youtube.com/@") || lower.contains("/channel/") || lower.contains("youtube.com/c/"))
        && !["/videos", "/shorts", "/streams", "/playlists", "/featured"].iter().any(|t| lower.ends_with(t))
    {
        url.push_str("/videos");
    }
    let end = crate::formats::MAX_PLAYLIST.to_string();
    let out = ytdlp(tools)
        .args(["-J", "--flat-playlist", "--yes-playlist", "--no-warnings", "--playlist-end", &end, "--", &url])
        .output()
        .map_err(|e| format!("เปิดตัวโหลด (yt-dlp) ไม่ได้: {e}"))?;
    if !out.status.success() {
        return Err(friendly_error(&last_error(&String::from_utf8_lossy(&out.stderr))));
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(|e| format!("อ่านข้อมูล Playlist ไม่ได้: {e}"))?;
    let list = crate::formats::parse_playlist(&v);
    if list.entries.is_empty() {
        return Err("Playlist นี้ไม่มีคลิปที่โหลดได้".into());
    }
    Ok(list)
}

/// Runs `yt-dlp -U`; returns its last line.
pub fn update(tools: &Tools) -> Result<String, String> {
    let out = ytdlp(tools).arg("-U").output().map_err(|e| format!("เปิดตัวโหลดไม่ได้: {e}"))?;
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let last = text.lines().map(str::trim).filter(|l| !l.is_empty()).last().unwrap_or("").to_string();
    if out.status.success() {
        Ok(last)
    } else {
        Err(last)
    }
}

pub fn version(tools: &Tools) -> Option<String> {
    let out = ytdlp(tools).arg("--version").output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// What the history keeps about a job (filled in by the page, which already has the clip info).
#[derive(Clone, Debug, Deserialize, Default)]
#[serde(default)]
pub struct Meta {
    pub key: String,
    pub title: String,
    pub platform: String,
    pub thumbnail: Option<String>,
    pub what: String,
}

#[derive(Clone, Debug, Deserialize, Default)]
pub struct Request {
    pub url: String,
    /// yt-dlp -f value; ignored when audio_only
    pub selector: String,
    /// e.g. "1080p60", put in the file name; empty = let yt-dlp fill the height
    pub label: String,
    pub audio_only: bool,
    /// video: "mp4" or "mkv"; audio_only: "mp3", "m4a" or "wav"
    pub container: String,
    pub dir: String,
    /// file name typed by the user (without extension); empty = the clip's title
    #[serde(default)]
    pub name: String,
    /// download only [start, end] seconds
    #[serde(default)]
    pub section: Option<[f64; 2]>,
    /// "title_quality" (default) | "title" | "uploader_title" | "date_title"
    #[serde(default)]
    pub template: String,
    #[serde(default)]
    pub meta: Meta,
}

/// "1:20", "01:02:05", "75", "1:20.5" -> seconds
pub fn parse_time(s: &str) -> Option<f64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let mut total = 0.0;
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() > 3 {
        return None;
    }
    for (i, p) in parts.iter().enumerate() {
        let v: f64 = p.trim().parse().ok().filter(|v: &f64| *v >= 0.0 && v.is_finite())?;
        if i > 0 && v >= 60.0 {
            return None; // minutes/seconds after the first part must be under 60
        }
        total = total * 60.0 + v;
    }
    Some(total)
}

/// 80 -> "1m20s", 3725 -> "1h02m05s", 9 -> "0m09s" (used in file names)
pub fn span_label(secs: f64) -> String {
    let t = secs.round().max(0.0) as u64;
    let (h, m, s) = (t / 3600, t / 60 % 60, t % 60);
    if h > 0 {
        format!("{h}h{m:02}m{s:02}s")
    } else {
        format!("{m}m{s:02}s")
    }
}

/// A name typed by the user, made safe for Windows and for yt-dlp's output template.
pub fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if "\\/:*?\"<>|".contains(c) || c.is_control() { ' ' } else { c })
        .collect();
    let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut cleaned = cleaned.trim_matches(|c: char| c == '.' || c == ' ').to_string();
    while cleaned.len() > 150 {
        cleaned.pop();
    }
    cleaned.replace('%', "%%")
}

/// The `-o` template: "<pattern>[ (cut)].%(ext)s".
pub fn output_template(req: &Request) -> String {
    let base = match safe_name(&req.name) {
        n if n.is_empty() => "%(title).150B".to_string(),
        n => n,
    };
    let label = req.label.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>();
    let tag = if label.is_empty() { "%(height)sp".to_string() } else { label };
    let mut out = match req.template.as_str() {
        "title" => base,
        "uploader_title" => format!("%(uploader,channel|ไม่ทราบช่อง)s - {base}"),
        "date_title" => format!("%(upload_date>%Y-%m-%d|ไม่ทราบวันที่)s - {base}"),
        _ if req.audio_only => base,
        _ => format!("{base} [{tag}]"),
    };
    if let Some([a, b]) = req.section {
        out.push_str(&format!(" ({}-{})", span_label(a), span_label(b)));
    }
    out.push_str(".%(ext)s");
    out
}

pub fn build_args(req: &Request, ffmpeg_dir: Option<&Path>) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "--no-playlist", "--newline", "--progress", "--no-simulate", "--no-mtime", "--windows-filenames",
        "--progress-template",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    a.push(format!("download:{PROGRESS_TAG}%(progress)j"));
    a.push("--print".into());
    a.push(format!("after_move:{FILE_TAG}%(filepath)s"));
    if let Some(d) = ffmpeg_dir {
        a.push("--ffmpeg-location".into());
        a.push(d.to_string_lossy().into_owned());
    }
    a.push("-P".into());
    a.push(req.dir.clone());
    if let Some([start, end]) = req.section {
        // cut exactly at the chosen times (re-encodes a little around the cuts)
        a.push("--download-sections".into());
        a.push(format!("*{start}-{end}"));
        a.push("--force-keyframes-at-cuts".into());
    }
    let out = output_template(req);
    if req.audio_only {
        let fmt = match req.container.as_str() {
            "m4a" => "m4a",
            "wav" => "wav",
            _ => "mp3",
        };
        // m4a: YouTube's AAC stream is kept as is when it exists (no re-encode)
        let source = if fmt == "m4a" { "bestaudio[ext=m4a]/bestaudio/best" } else { "bestaudio/best" };
        a.extend(["-f", source, "-x", "--audio-format", fmt, "--audio-quality", "0"].map(String::from));
    } else {
        let container = if req.container == "mkv" { "mkv" } else { "mp4" };
        a.extend(["-f".to_string(), req.selector.clone()]);
        a.extend(["--merge-output-format", container, "--remux-video", container].map(String::from));
    }
    a.push("-o".into());
    a.push(out);
    a.push("--".into());
    a.push(req.url.trim().to_string());
    a
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct JobEvent {
    pub id: u64,
    /// queued | downloading | processing | done | error | cancelled
    pub state: String,
    pub percent: Option<f64>,
    pub downloaded: u64,
    pub total: Option<u64>,
    pub speed: Option<f64>,
    pub eta: Option<u64>,
    /// 1 = first stream (video), 2 = second (audio)
    pub part: u32,
    pub message: Option<String>,
    pub file: Option<String>,
}

struct Job {
    id: u64,
    req: Request,
}

pub struct Manager {
    tx: Mutex<Sender<Job>>,
    next: AtomicU64,
    cancelled: Arc<Mutex<HashSet<u64>>>,
    /// running job id -> process id
    running: Arc<Mutex<HashMap<u64, u32>>>,
    app: AppHandle,
    gate: Arc<Gate>,
}

fn emit(app: &AppHandle, ev: JobEvent) {
    let _ = app.emit("job", ev);
}

/// A Windows notification for a finished or failed job, only while the window is in the background.
fn notify_done(app: &AppHandle, req: &Request, ev: &JobEvent) {
    use tauri::Manager as _;
    use tauri_plugin_notification::NotificationExt;
    let (head, body) = match ev.state.as_str() {
        "done" => ("โหลดเสร็จแล้ว", if req.meta.title.is_empty() { ev.file.clone().unwrap_or_default() } else { req.meta.title.clone() }),
        "error" => ("โหลดไม่สำเร็จ", format!("{} — {}", req.meta.title, ev.message.clone().unwrap_or_default())),
        _ => return,
    };
    if !crate::settings::load().notify {
        return;
    }
    let focused = app.get_webview_window("main").and_then(|w| w.is_focused().ok()).unwrap_or(false);
    if focused {
        return;
    }
    let _ = app.notification().builder().title(head).body(body).show();
}

/// Lets at most `limit` downloads run at once; the limit can change while jobs run.
pub struct Gate {
    limit: AtomicUsize,
    running: Mutex<usize>,
    cv: Condvar,
}

impl Gate {
    pub fn new(limit: usize) -> Self {
        Gate { limit: AtomicUsize::new(limit.clamp(1, MAX_PARALLEL)), running: Mutex::new(0), cv: Condvar::new() }
    }
    pub fn set_limit(&self, n: usize) {
        self.limit.store(n.clamp(1, MAX_PARALLEL), Ordering::SeqCst);
        self.cv.notify_all();
    }
    /// Blocks until a slot is free and takes it.
    pub fn enter(&self) {
        let mut r = self.running.lock().unwrap();
        while *r >= self.limit.load(Ordering::SeqCst) {
            r = self.cv.wait(r).unwrap();
        }
        *r += 1;
    }
    pub fn leave(&self) {
        *self.running.lock().unwrap() -= 1;
        self.cv.notify_all();
    }
}

pub const MAX_PARALLEL: usize = 4;

impl Manager {
    /// `tools` is shared with the app so programs repaired from the menu are used by the next job.
    /// MAX_PARALLEL worker threads take jobs from one queue; the gate decides how many run at once.
    pub fn new(app: AppHandle, tools: Arc<std::sync::RwLock<Tools>>, parallel: usize) -> Self {
        let (tx, rx) = channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        let cancelled = Arc::new(Mutex::new(HashSet::new()));
        let running = Arc::new(Mutex::new(HashMap::new()));
        let gate = Arc::new(Gate::new(parallel));
        for _ in 0..MAX_PARALLEL {
            let (rx, tools, gate) = (rx.clone(), tools.clone(), gate.clone());
            let (c2, r2, app2) = (cancelled.clone(), running.clone(), app.clone());
            std::thread::spawn(move || loop {
                gate.enter();
                let job = rx.lock().unwrap().recv();
                let Ok(job) = job else {
                    gate.leave();
                    return; // the app is closing
                };
                if !c2.lock().unwrap().contains(&job.id) {
                    let current = tools.read().unwrap().clone();
                    let ev = run_job(&app2, &current, &job, &c2, &r2);
                    if ev.state == "done" {
                        if let Some(file) = &ev.file {
                            let m = &job.req.meta;
                            let _ = crate::history::add(crate::history::Entry {
                                key: m.key.clone(),
                                url: job.req.url.trim().to_string(),
                                title: if m.title.is_empty() { file.clone() } else { m.title.clone() },
                                platform: m.platform.clone(),
                                thumbnail: m.thumbnail.clone(),
                                file: file.clone(),
                                what: m.what.clone(),
                                date: crate::history::now(),
                            });
                        }
                    }
                    notify_done(&app2, &job.req, &ev);
                    emit(&app2, ev);
                }
                gate.leave();
            });
        }
        Manager { tx: Mutex::new(tx), next: AtomicU64::new(1), cancelled, running, app, gate }
    }

    pub fn set_parallel(&self, n: usize) {
        self.gate.set_limit(n);
    }

    pub fn start(&self, req: Request) -> u64 {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        emit(&self.app, JobEvent { id, state: "queued".into(), ..Default::default() });
        let _ = self.tx.lock().unwrap().send(Job { id, req });
        id
    }

    pub fn cancel(&self, id: u64) {
        self.cancelled.lock().unwrap().insert(id);
        let pid = self.running.lock().unwrap().get(&id).copied();
        match pid {
            Some(pid) => kill_tree(pid), // run_job reports "cancelled" once the process ends
            None => emit(&self.app, JobEvent { id, state: "cancelled".into(), ..Default::default() }),
        }
    }
}

// yt-dlp.exe starts a child process (and ffmpeg); kill the whole tree.
fn kill_tree(pid: u32) {
    let mut c = Command::new("taskkill");
    c.args(["/PID", &pid.to_string(), "/T", "/F"]).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    c.creation_flags(CREATE_NO_WINDOW);
    let _ = c.status();
}

fn remove_leftovers(files: &HashSet<String>) {
    for f in files {
        for p in [f.clone(), format!("{f}.part"), format!("{f}.ytdl")] {
            for _ in 0..10 {
                if !Path::new(&p).exists() || std::fs::remove_file(&p).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

/// YouTube now and then refuses a stream link with 403 Forbidden; a fresh run gets new
/// links and usually works, so such errors are retried a few times before giving up.
const ATTEMPTS: u32 = 3;

pub fn is_retryable(err_text: &str) -> bool {
    let e = err_text.to_ascii_lowercase();
    e.contains("http error 403") || e.contains("forbidden") || e.contains("http error 5") || e.contains("timed out")
}

fn run_job(
    app: &AppHandle,
    tools: &Tools,
    job: &Job,
    cancelled: &Arc<Mutex<HashSet<u64>>>,
    running: &Arc<Mutex<HashMap<u64, u32>>>,
) -> JobEvent {
    let mut attempt = 1;
    loop {
        let (ev, retry) = run_once(app, tools, job, cancelled, running);
        if !retry || attempt >= ATTEMPTS || cancelled.lock().unwrap().contains(&job.id) {
            return ev;
        }
        attempt += 1;
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// One yt-dlp run; the flag says whether the failure is worth another try.
fn run_once(
    app: &AppHandle,
    tools: &Tools,
    job: &Job,
    cancelled: &Arc<Mutex<HashSet<u64>>>,
    running: &Arc<Mutex<HashMap<u64, u32>>>,
) -> (JobEvent, bool) {
    let id = job.id;
    let fail = |m: String| JobEvent { id, state: "error".into(), message: Some(m), ..Default::default() };
    if let Err(e) = std::fs::create_dir_all(&job.req.dir) {
        return (fail(format!("สร้างโฟลเดอร์ปลายทางไม่ได้: {e}")), false);
    }
    let mut child = match ytdlp(tools).args(build_args(&job.req, tools.ffmpeg_dir.as_deref())).spawn() {
        Ok(c) => c,
        Err(e) => return (fail(format!("เปิดตัวโหลด (yt-dlp) ไม่ได้: {e}")), false),
    };
    running.lock().unwrap().insert(id, child.id());

    let stderr = child.stderr.take().unwrap();
    let err_thread = std::thread::spawn(move || {
        let mut all = String::new();
        for l in BufReader::new(stderr).lines().map_while(Result::ok) {
            all.push_str(&l);
            all.push('\n');
        }
        all
    });

    let mut ev = JobEvent { id, state: "downloading".into(), part: 1, ..Default::default() };
    emit(app, ev.clone());
    let mut files: Vec<String> = vec![];
    let mut temp: HashSet<String> = HashSet::new();
    let mut last_emit = Instant::now() - Duration::from_secs(1);
    let mut final_file: Option<String> = None;

    for line in BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok) {
        match parse_line(&line) {
            Line::Progress { finished, downloaded, total, speed, eta, filename, tmpfilename } => {
                if let Some(f) = &filename {
                    if !files.contains(f) {
                        files.push(f.clone());
                    }
                    temp.insert(f.clone());
                }
                if let Some(t) = tmpfilename {
                    temp.insert(t);
                }
                ev.part = files.len().max(1) as u32;
                ev.downloaded = downloaded;
                ev.total = total;
                ev.speed = speed;
                ev.eta = eta;
                ev.percent = total.filter(|t| *t > 0).map(|t| (downloaded as f64 / t as f64 * 100.0).min(100.0));
                if finished {
                    ev.state = "processing".into();
                    ev.percent = Some(100.0);
                    emit(app, ev.clone());
                } else {
                    ev.state = "downloading".into();
                    if last_emit.elapsed() >= Duration::from_millis(150) {
                        last_emit = Instant::now();
                        emit(app, ev.clone());
                    }
                }
            }
            Line::File(f) => final_file = Some(f),
            _ => {}
        }
    }
    let status = child.wait();
    running.lock().unwrap().remove(&id);
    let err_text = err_thread.join().unwrap_or_default();

    if cancelled.lock().unwrap().contains(&id) {
        remove_leftovers(&temp);
        return (JobEvent { id, state: "cancelled".into(), ..Default::default() }, false);
    }
    match (status, final_file) {
        (Ok(s), Some(f)) if s.success() => (JobEvent { id, state: "done".into(), percent: Some(100.0), file: Some(f), ..Default::default() }, false),
        (Ok(s), None) if s.success() => (fail("โหลดเสร็จแต่ไม่พบไฟล์ปลายทาง".into()), false),
        _ => {
            let last = last_error(&err_text);
            (fail(friendly_error(&last)), is_retryable(&last))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(audio: bool) -> Request {
        Request {
            url: " https://youtu.be/x ".into(),
            selector: "299+bestaudio[ext=m4a]/299+bestaudio/299".into(),
            label: "1080p60".into(),
            audio_only: audio,
            container: "mp4".into(),
            dir: "D:\\Videos".into(),
            ..Default::default()
        }
    }

    #[test]
    fn gate_limits_parallel_jobs() {
        use std::sync::atomic::AtomicUsize;
        let gate = Arc::new(Gate::new(2));
        let (now, peak) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let handles: Vec<_> = (0..5)
            .map(|_| {
                let (g, now, peak) = (gate.clone(), now.clone(), peak.clone());
                std::thread::spawn(move || {
                    g.enter();
                    let n = now.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(n, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(60));
                    now.fetch_sub(1, Ordering::SeqCst);
                    g.leave();
                })
            })
            .collect();
        handles.into_iter().for_each(|h| h.join().unwrap());
        assert_eq!(peak.load(Ordering::SeqCst), 2);
        gate.set_limit(9);
        assert_eq!(gate.limit.load(Ordering::SeqCst), MAX_PARALLEL);
    }

    #[test]
    fn times() {
        assert_eq!(parse_time("1:20"), Some(80.0));
        assert_eq!(parse_time("01:02:05"), Some(3725.0));
        assert_eq!(parse_time("75"), Some(75.0));
        assert_eq!(parse_time("0:09.5"), Some(9.5));
        assert_eq!(parse_time("1:75"), None);
        assert_eq!(parse_time("a:b"), None);
        assert_eq!(parse_time(""), None);
        assert_eq!(span_label(80.0), "1m20s");
        assert_eq!(span_label(3725.0), "1h02m05s");
    }

    #[test]
    fn cut_args_and_names() {
        let mut r = req(false);
        r.section = Some([80.0, 125.0]);
        let a = build_args(&r, None);
        assert_eq!(after(&a, "--download-sections"), "*80-125");
        assert!(a.contains(&"--force-keyframes-at-cuts".to_string()));
        assert_eq!(after(&a, "-o"), "%(title).150B [1080p60] (1m20s-2m05s).%(ext)s");

        r.section = None;
        r.name = "เพลง: ดี/มาก? 100%".into();
        assert_eq!(after(&build_args(&r, None), "-o"), "เพลง ดี มาก 100%% [1080p60].%(ext)s");
        for (t, want) in [
            ("title", "เพลง ดี มาก 100%%.%(ext)s"),
            ("uploader_title", "%(uploader,channel|ไม่ทราบช่อง)s - เพลง ดี มาก 100%%.%(ext)s"),
            ("date_title", "%(upload_date>%Y-%m-%d|ไม่ทราบวันที่)s - เพลง ดี มาก 100%%.%(ext)s"),
        ] {
            r.template = t.into();
            assert_eq!(after(&build_args(&r, None), "-o"), want);
        }
        assert_eq!(safe_name(" ...  "), "");
        assert!(safe_name(&"ก".repeat(200)).len() <= 150);
    }

    fn after<'a>(a: &'a [String], flag: &str) -> &'a str {
        let i = a.iter().position(|x| x == flag).unwrap_or_else(|| panic!("{flag} missing"));
        &a[i + 1]
    }

    #[test]
    fn video_args() {
        let a = build_args(&req(false), Some(Path::new("C:\\app\\bin")));
        assert_eq!(after(&a, "-f"), "299+bestaudio[ext=m4a]/299+bestaudio/299");
        assert_eq!(after(&a, "--merge-output-format"), "mp4");
        assert_eq!(after(&a, "-o"), "%(title).150B [1080p60].%(ext)s");
        assert_eq!(after(&a, "-P"), "D:\\Videos");
        assert_eq!(after(&a, "--ffmpeg-location"), "C:\\app\\bin");
        assert_eq!(after(&a, "--print"), "after_move:BKFILE %(filepath)s");
        assert_eq!(a[a.len() - 2..], ["--".to_string(), "https://youtu.be/x".to_string()]);
    }

    #[test]
    fn audio_args() {
        let a = build_args(&req(true), None);
        assert_eq!(after(&a, "-f"), "bestaudio/best");
        assert_eq!(after(&a, "--audio-format"), "mp3");
        assert!(a.contains(&"-x".to_string()));
        assert!(!a.contains(&"--merge-output-format".to_string()));
        assert!(!a.contains(&"--ffmpeg-location".to_string()));
    }

    #[test]
    fn retries_only_temporary_errors() {
        assert!(is_retryable("ERROR: unable to download video data: HTTP Error 403: Forbidden"));
        assert!(is_retryable("ERROR: HTTP Error 503: Service Unavailable"));
        assert!(!is_retryable("ERROR: [youtube] abc: Private video. Sign in if you've been granted access"));
        assert!(!is_retryable("ERROR: Unsupported URL: https://example.com"));
    }

    #[test]
    fn audio_formats() {
        let mut r = req(true);
        for (asked, got) in [("wav", "wav"), ("m4a", "m4a"), ("mp4", "mp3"), ("anything", "mp3")] {
            r.container = asked.into();
            assert_eq!(after(&build_args(&r, None), "--audio-format"), got);
        }
        r.container = "m4a".into();
        assert_eq!(after(&build_args(&r, None), "-f"), "bestaudio[ext=m4a]/bestaudio/best");
    }

    /// Real network test: BK_URL=<link> [BK_PICK=label|mp3] cargo test live -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live() {
        let url = std::env::var("BK_URL").expect("set BK_URL");
        let tools = find_tools(None);
        let info = fetch_info(&tools, &url).unwrap_or_else(|e| panic!("fetch: {e}"));
        println!("{} | {} | {:?}s", info.platform, info.title, info.duration);
        for q in &info.qualities {
            println!("  {:8} {:6} {:>10?}  {}", q.label, q.codec, q.size, q.selector);
        }
        let pick = std::env::var("BK_PICK").unwrap_or_default();
        let audio = pick == "mp3";
        let q = info.qualities.iter().find(|q| q.label == pick).or(info.qualities.first());
        let dir = std::env::temp_dir().join("bosskung-live");
        let req = Request {
            url: info.url.clone(),
            selector: q.map(|q| q.selector.clone()).unwrap_or_else(|| "b".into()),
            label: if audio { String::new() } else { q.map(|q| q.label.clone()).unwrap_or_default() },
            audio_only: audio,
            container: "mp4".into(),
            dir: dir.to_string_lossy().into_owned(),
            // BK_CUT=10-20 downloads only that range
            section: std::env::var("BK_CUT").ok().and_then(|c| {
                let (a, b) = c.split_once('-')?;
                Some([parse_time(a)?, parse_time(b)?])
            }),
            ..Default::default()
        };
        let out = ytdlp(&tools).args(build_args(&req, tools.ffmpeg_dir.as_deref())).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let mut progress = 0;
        let mut file = None;
        for l in text.lines() {
            match parse_line(l) {
                Line::Progress { .. } => progress += 1,
                Line::File(f) => file = Some(f),
                _ => {}
            }
        }
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        println!("progress lines: {progress}\nFILE: {}", file.clone().unwrap_or_default());
        // a cut range goes through ffmpeg, which may not report progress lines
        assert!(progress > 0 || req.section.is_some());
        let file = file.expect("no BKFILE line");
        assert!(Path::new(&file).is_file(), "printed path is not a file: {file}");
    }

    /// BK_LIST=<playlist link> cargo test live_playlist -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_playlist() {
        let url = std::env::var("BK_LIST").expect("set BK_LIST");
        let p = fetch_playlist(&find_tools(None), &url).unwrap_or_else(|e| panic!("{e}"));
        println!("{} ({}) - {} clips", p.title, p.platform, p.entries.len());
        for e in p.entries.iter().take(5) {
            println!("  {:?}s {} {}", e.duration, e.key, e.title);
        }
        assert!(!p.entries.is_empty());
        assert!(p.entries.iter().all(|e| e.url.starts_with("https://")));
    }

    #[test]
    fn mkv_and_empty_label() {
        let mut r = req(false);
        r.container = "mkv".into();
        r.label = "".into();
        let a = build_args(&r, None);
        assert_eq!(after(&a, "--remux-video"), "mkv");
        assert_eq!(after(&a, "-o"), "%(title).150B [%(height)sp].%(ext)s");
    }
}
