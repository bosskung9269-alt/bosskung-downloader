// Runs yt-dlp: fetches clip info, and downloads one job at a time from a queue.
use crate::formats::{parse_info, VideoInfo};
use crate::progress::{friendly_error, parse_line, Line, FILE_TAG, PROGRESS_TAG};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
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
    }
}

fn ytdlp(tools: &Tools) -> Command {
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

fn last_error(stderr: &str) -> String {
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

#[derive(Clone, Debug, Deserialize)]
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
    if req.audio_only {
        let fmt = match req.container.as_str() {
            "m4a" => "m4a",
            "wav" => "wav",
            _ => "mp3",
        };
        // m4a: YouTube's AAC stream is kept as is when it exists (no re-encode)
        let source = if fmt == "m4a" { "bestaudio[ext=m4a]/bestaudio/best" } else { "bestaudio/best" };
        a.extend(["-f", source, "-x", "--audio-format", fmt, "--audio-quality", "0", "-o", "%(title).150B.%(ext)s"].map(String::from));
    } else {
        let container = if req.container == "mkv" { "mkv" } else { "mp4" };
        let label = req.label.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>();
        let tag = if label.is_empty() { "%(height)sp".to_string() } else { label };
        a.extend(["-f".to_string(), req.selector.clone()]);
        a.extend(["--merge-output-format", container, "--remux-video", container].map(String::from));
        a.push("-o".into());
        a.push(format!("%(title).150B [{tag}].%(ext)s"));
    }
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
}

fn emit(app: &AppHandle, ev: JobEvent) {
    let _ = app.emit("job", ev);
}

impl Manager {
    /// 	ools is shared with the app so programs repaired from the menu are used by the next job.
    pub fn new(app: AppHandle, tools: Arc<std::sync::RwLock<Tools>>) -> Self {
        let (tx, rx) = channel::<Job>();
        let cancelled = Arc::new(Mutex::new(HashSet::new()));
        let running = Arc::new(Mutex::new(HashMap::new()));
        let (c2, r2, app2) = (cancelled.clone(), running.clone(), app.clone());
        std::thread::spawn(move || {
            for job in rx {
                if c2.lock().unwrap().contains(&job.id) {
                    continue;
                }
                let current = tools.read().unwrap().clone();
                let ev = run_job(&app2, &current, &job, &c2, &r2);
                emit(&app2, ev);
            }
        });
        Manager { tx: Mutex::new(tx), next: AtomicU64::new(1), cancelled, running, app }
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
        }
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
        assert!(progress > 0);
        let file = file.expect("no BKFILE line");
        assert!(Path::new(&file).is_file(), "printed path is not a file: {file}");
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
