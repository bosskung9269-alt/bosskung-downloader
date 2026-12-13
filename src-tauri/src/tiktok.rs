//! "TikTok คมชัด": re-encodes a clip so it survives TikTok's own compression better —
//! upscaled to 2K or 4K (Lanczos, a touch of sharpening), high-bitrate H.264 High, AAC 320k,
//! fast start. TikTok re-encodes everything it gets; a sharper, richer source tends to keep
//! a better copy, but nothing can promise that.

use crate::downloader::Tools;
use crate::stems::{safe_file_name, unique_file};
use serde::Serialize;
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use tauri::{AppHandle, Emitter};

pub const EXTENSIONS: [&str; 10] = ["mp4", "mov", "mkv", "webm", "avi", "m4v", "flv", "wmv", "3gp", "ts"];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Quality {
    K2,
    K4,
    /// 1080p, constant 60 fps: what TikTok plays back as "1080p60"
    P1080x60,
}

impl Quality {
    pub fn parse(s: &str) -> Quality {
        match s {
            "4k" => Quality::K4,
            "1080p60" => Quality::P1080x60,
            _ => Quality::K2,
        }
    }
    /// long side in pixels
    fn long(self) -> u32 {
        match self {
            Quality::K2 => 2560,
            Quality::K4 => 3840,
            Quality::P1080x60 => 1920,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Quality::K2 => "2K",
            Quality::K4 => "4K",
            Quality::P1080x60 => "1080p60",
        }
    }
    /// (target, max) video bitrate in Mbit/s
    fn rates(self) -> (u32, u32) {
        match self {
            Quality::K2 => (24, 36),
            Quality::K4 => (50, 72),
            Quality::P1080x60 => (20, 30),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Encoder {
    Nvenc,
    Qsv,
    Amf,
    X264,
}

impl Encoder {
    fn label(self) -> &'static str {
        match self {
            Encoder::Nvenc => "การ์ดจอ NVIDIA",
            Encoder::Qsv => "การ์ดจอ Intel",
            Encoder::Amf => "การ์ดจอ AMD",
            Encoder::X264 => "CPU",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Info {
    pub width: u32,
    pub height: u32,
    pub duration: f64,
    pub fps: f64,
    pub audio: bool,
}

#[derive(Clone, Serialize, Default)]
pub struct Progress {
    pub id: u64,
    /// queued | working | done | error | cancelled
    pub state: String,
    pub pct: Option<f64>,
    pub device: Option<String>,
    pub out: Option<String>,
    pub size_in: Option<u64>,
    pub size_out: Option<u64>,
    /// "1080×1920 → 2160×3840 · 30 fps · 0:42"
    pub detail: Option<String>,
    pub error: Option<String>,
}

fn emit(app: &AppHandle, p: Progress) {
    let _ = app.emit("tt-job", p);
}

/// A Windows notification when a clip is finished or failed and the window is not in front.
fn notify(app: &AppHandle, path: &str, p: &Progress) {
    use tauri::Manager as _;
    use tauri_plugin_notification::NotificationExt;
    let name = Path::new(path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let (head, body) = match p.state.as_str() {
        "done" => ("ทำคลิป TikTok เสร็จแล้ว", format!("{name} — พร้อมอัปโหลดลง TikTok")),
        "error" => ("ทำคลิป TikTok ไม่สำเร็จ", format!("{name} — {}", p.error.clone().unwrap_or_default())),
        _ => return,
    };
    if !crate::settings::load().notify {
        return;
    }
    if app.get_webview_window("main").and_then(|w| w.is_focused().ok()).unwrap_or(false) {
        return;
    }
    let _ = app.notification().builder().title(head).body(body).show();
}

fn hidden(exe: PathBuf) -> Command {
    let mut c = Command::new(exe);
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    c
}

fn tool(tools: &Tools, name: &str) -> Result<PathBuf, String> {
    tools
        .ffmpeg_dir
        .as_ref()
        .map(|d| d.join(name))
        .filter(|p| p.is_file())
        .ok_or_else(|| "ไม่พบ FFmpeg — ไปที่ ☰ → ส่วนประกอบที่จำเป็น".to_string())
}

// ---------- reading the clip ----------

fn ratio(s: &str) -> f64 {
    let mut it = s.split('/');
    let a: f64 = it.next().and_then(|v| v.trim().parse().ok()).unwrap_or(0.0);
    let b: f64 = it.next().and_then(|v| v.trim().parse().ok()).unwrap_or(1.0);
    if b == 0.0 { 0.0 } else { a / b }
}

/// ffprobe -of json -> what the clip is. Turned phone clips (rotation ±90) count as turned.
pub fn parse_probe(json: &str) -> Result<Info, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|_| "อ่านข้อมูลคลิปไม่ได้".to_string())?;
    let streams = v["streams"].as_array().cloned().unwrap_or_default();
    let video = streams
        .iter()
        .find(|s| s["codec_type"] == "video" && s["disposition"]["attached_pic"].as_i64().unwrap_or(0) == 0)
        .ok_or("ไฟล์นี้ไม่มีภาพวิดีโอ")?;
    let (mut w, mut h) = (video["width"].as_u64().unwrap_or(0) as u32, video["height"].as_u64().unwrap_or(0) as u32);
    if w == 0 || h == 0 {
        return Err("อ่านขนาดภาพของคลิปไม่ได้".into());
    }
    let mut rot = video["tags"]["rotate"].as_str().and_then(|r| r.parse::<i64>().ok()).unwrap_or(0);
    if let Some(sd) = video["side_data_list"].as_array() {
        for d in sd {
            if let Some(r) = d["rotation"].as_i64() {
                rot = r;
            }
        }
    }
    if rot.rem_euclid(180) == 90 {
        std::mem::swap(&mut w, &mut h);
    }
    let mut fps = ratio(video["avg_frame_rate"].as_str().unwrap_or("0/1"));
    if !(1.0..=240.0).contains(&fps) {
        fps = ratio(video["r_frame_rate"].as_str().unwrap_or("0/1"));
    }
    let duration = v["format"]["duration"]
        .as_str()
        .and_then(|d| d.parse().ok())
        .or_else(|| video["duration"].as_str().and_then(|d| d.parse().ok()))
        .unwrap_or(0.0);
    let audio = streams.iter().any(|s| s["codec_type"] == "audio");
    Ok(Info { width: w, height: h, duration, fps, audio })
}

fn probe(tools: &Tools, file: &Path) -> Result<Info, String> {
    let out = hidden(tool(tools, "ffprobe.exe")?)
        .args(["-v", "error", "-show_streams", "-show_format", "-of", "json"])
        .arg(file)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err("เปิดคลิปนี้ไม่ได้ (ไฟล์อาจเสียหาย หรือไม่ใช่วิดีโอ)".into());
    }
    parse_probe(&String::from_utf8_lossy(&out.stdout))
}

/// Long side = the quality's size, aspect kept, both sides even.
pub fn target_size(w: u32, h: u32, q: Quality) -> (u32, u32) {
    let even = |v: f64| ((v / 2.0).round() as u32 * 2).max(2);
    let mut k = q.long() as f64 / w.max(h) as f64;
    if q == Quality::P1080x60 {
        k = k.min(1080.0 / w.min(h) as f64); // short side 1080 at most (a square clip is 1080×1080)
    }
    (even(w as f64 * k), even(h as f64 * k))
}

// ---------- encoding ----------

/// The first H.264 encoder that really works here, tried once at the largest size we make.
fn encoder(ffmpeg: &Path) -> Encoder {
    static PICK: OnceLock<Encoder> = OnceLock::new();
    *PICK.get_or_init(|| {
        for (e, name) in [(Encoder::Nvenc, "h264_nvenc"), (Encoder::Qsv, "h264_qsv"), (Encoder::Amf, "h264_amf")] {
            let ok = hidden(ffmpeg.to_path_buf())
                .args(["-v", "error", "-f", "lavfi", "-i", "color=c=gray:s=2160x3840:r=30", "-frames:v", "3", "-pix_fmt", "yuv420p", "-c:v", name, "-f", "null", "-"])
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            if ok {
                return e;
            }
        }
        Encoder::X264
    })
}

pub fn video_filter(info: &Info, q: Quality) -> String {
    let (w, h) = target_size(info.width, info.height, q);
    let mut f = format!("scale={w}:{h}:flags=lanczos");
    if w > info.width {
        f.push_str(",unsharp=5:5:0.5:5:5:0.0"); // upscaled: bring the edges back a little
    }
    f.push_str(",format=yuv420p");
    f
}

pub fn encoder_args(e: Encoder, q: Quality, fps: f64) -> Vec<String> {
    let (b, max) = q.rates();
    let gop = ((fps.clamp(1.0, 60.0)) * 2.0).round().max(2.0) as u32; // a key frame every 2 s
    let mut a: Vec<String> = match e {
        Encoder::Nvenc => vec!["-c:v", "h264_nvenc", "-preset", "p6", "-tune", "hq", "-rc", "vbr", "-cq", "17", "-spatial-aq", "1", "-temporal-aq", "1", "-bf", "2"],
        Encoder::Qsv => vec!["-c:v", "h264_qsv", "-preset", "slower", "-global_quality", "18"],
        Encoder::Amf => vec!["-c:v", "h264_amf", "-quality", "quality", "-rc", "vbr_peak"],
        Encoder::X264 => vec!["-c:v", "libx264", "-preset", "medium", "-crf", "17"],
    }
    .into_iter()
    .map(String::from)
    .collect();
    a.extend(
        [
            "-b:v".into(),
            format!("{b}M"),
            "-maxrate".into(),
            format!("{max}M"),
            "-bufsize".into(),
            format!("{}M", max * 2),
            "-profile:v".into(),
            "high".into(),
            "-g".into(),
            gop.to_string(),
            "-color_primaries".into(),
            "bt709".into(),
            "-color_trc".into(),
            "bt709".into(),
            "-colorspace".into(),
            "bt709".into(),
        ],
    );
    if e == Encoder::X264 {
        a.extend(["-level".into(), "5.2".into()]);
    }
    a
}

/// The frame rate we write. 1080p60: a steady 60 when the clip has ~50 fps or more (phone clips
/// wander around 59.x, and a wandering rate is what makes TikTok drop to 30); slower clips keep
/// their own rate, because repeating frames would not make them any smoother.
pub fn out_fps(info: &Info, q: Quality) -> (f64, bool) {
    if q == Quality::P1080x60 && info.fps >= 47.0 {
        (60.0, true)
    } else {
        (info.fps.min(60.0), false)
    }
}

/// "out_time_us=12345678" -> 12.345678 s
pub fn parse_progress(line: &str) -> Option<f64> {
    let v = line.strip_prefix("out_time_us=").or_else(|| line.strip_prefix("out_time_ms="))?;
    v.trim().parse::<f64>().ok().filter(|t| *t >= 0.0).map(|t| t / 1e6)
}

fn clock(s: f64) -> String {
    let s = s.round() as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

pub fn output_name(src: &Path, q: Quality) -> String {
    let stem = src.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "คลิป".into());
    format!("{} (TikTok {})", safe_file_name(&stem), q.label())
}

struct Job {
    id: u64,
    path: String,
    quality: Quality,
    dir: String,
}

type Running = Arc<Mutex<Option<(u64, Child)>>>;

pub struct TikTokQueue {
    tx: Mutex<Sender<Job>>,
    next: AtomicU64,
    cancelled: Arc<Mutex<HashSet<u64>>>,
    running: Running,
    app: AppHandle,
}

impl TikTokQueue {
    pub fn new(app: AppHandle, tools: Arc<RwLock<Tools>>) -> Self {
        let (tx, rx) = channel::<Job>();
        let cancelled = Arc::new(Mutex::new(HashSet::new()));
        let running: Running = Arc::new(Mutex::new(None));
        let (c2, r2, app2) = (cancelled.clone(), running.clone(), app.clone());
        std::thread::spawn(move || {
            for job in rx {
                if c2.lock().unwrap().contains(&job.id) {
                    continue;
                }
                let id = job.id;
                let t = tools.read().unwrap().clone();
                let report = |mut p: Progress| {
                    p.id = id;
                    emit(&app2, p)
                };
                let mut done = run(&t, &job, &r2, &report).unwrap_or_else(|e| Progress { state: "error".into(), error: Some(e), ..Default::default() });
                if c2.lock().unwrap().contains(&id) {
                    done = Progress { state: "cancelled".into(), ..Default::default() };
                }
                done.id = id;
                notify(&app2, &job.path, &done);
                emit(&app2, done);
            }
        });
        TikTokQueue { tx: Mutex::new(tx), next: AtomicU64::new(1), cancelled, running, app }
    }

    pub fn start(&self, path: String, quality: Quality, dir: String) -> u64 {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        emit(&self.app, Progress { id, state: "queued".into(), ..Default::default() });
        let _ = self.tx.lock().unwrap().send(Job { id, path, quality, dir });
        id
    }

    pub fn cancel(&self, id: u64) {
        self.cancelled.lock().unwrap().insert(id);
        if let Some((rid, child)) = self.running.lock().unwrap().as_mut() {
            if *rid == id {
                let _ = child.kill();
            }
        }
    }
}

fn run(tools: &Tools, job: &Job, running: &Running, report: &dyn Fn(Progress)) -> Result<Progress, String> {
    let src = Path::new(&job.path);
    let size_in = std::fs::metadata(src).map_err(|e| format!("เปิดคลิปไม่ได้: {e}"))?.len();
    let info = probe(tools, src)?;
    let ffmpeg = tool(tools, "ffmpeg.exe")?;
    let enc = encoder(&ffmpeg);
    let (w, h) = target_size(info.width, info.height, job.quality);
    let (fps, cfr60) = out_fps(&info, job.quality);
    let mut detail = format!("{}×{} → {w}×{h} · {} fps · {}", info.width, info.height, fps.round(), clock(info.duration));
    if job.quality == Quality::P1080x60 && !cfr60 {
        detail.push_str(&format!(" · ต้นฉบับ {} fps ทำเป็น 60 จริงไม่ได้", info.fps.round()));
    }
    report(Progress { state: "working".into(), pct: Some(0.0), device: Some(enc.label().into()), detail: Some(detail.clone()), size_in: Some(size_in), ..Default::default() });

    let dir = Path::new(&job.dir);
    std::fs::create_dir_all(dir).map_err(|e| format!("สร้างโฟลเดอร์ไม่ได้: {e}"))?;
    let out = unique_file(dir, &output_name(src, job.quality), "mp4");
    let part = out.with_extension("mp4.part");

    let mut c = hidden(ffmpeg);
    c.args(["-hide_banner", "-nostats", "-v", "error", "-y", "-i"]).arg(src);
    c.args(["-map", "0:v:0", "-map", "0:a:0?", "-vf", &video_filter(&info, job.quality)]);
    if cfr60 {
        c.args(["-fps_mode", "cfr", "-r", "60"]);
    } else {
        c.args(["-fpsmax", "60"]);
    }
    c.args(encoder_args(enc, job.quality, fps));
    c.args(["-c:a", "aac", "-b:a", "320k", "-ar", "48000", "-ac", "2"]);
    c.args(["-movflags", "+faststart", "-map_metadata", "0", "-f", "mp4", "-progress", "pipe:1"]).arg(&part);
    let mut child = c.spawn().map_err(|e| format!("เปิด FFmpeg ไม่ได้: {e}"))?;
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let err = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    *running.lock().unwrap() = Some((job.id, child));

    let mut last = std::time::Instant::now();
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        if let Some(t) = parse_progress(&line) {
            if info.duration > 0.0 && last.elapsed().as_millis() > 300 {
                last = std::time::Instant::now();
                report(Progress { state: "working".into(), pct: Some((t / info.duration * 100.0).min(99.5)), device: Some(enc.label().into()), detail: Some(detail.clone()), size_in: Some(size_in), ..Default::default() });
            }
        }
    }
    let status = running.lock().unwrap().take().map(|(_, mut c)| c.wait());
    let stderr = err.join().unwrap_or_default();
    let ok = matches!(status, Some(Ok(s)) if s.success());
    if !ok {
        let _ = std::fs::remove_file(&part);
        let why = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("FFmpeg หยุดทำงาน").to_string();
        return Err(format!("แปลงคลิปไม่สำเร็จ: {why}"));
    }
    std::fs::rename(&part, &out).map_err(|e| format!("บันทึกไฟล์ไม่ได้: {e}"))?;
    let size_out = std::fs::metadata(&out).map(|m| m.len()).ok();
    Ok(Progress {
        state: "done".into(),
        pct: Some(100.0),
        device: Some(enc.label().into()),
        out: Some(out.to_string_lossy().into_owned()),
        size_in: Some(size_in),
        size_out,
        detail: Some(detail),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_keep_aspect_and_stay_even() {
        assert_eq!(target_size(1080, 1920, Quality::K2), (1440, 2560));
        assert_eq!(target_size(1080, 1920, Quality::K4), (2160, 3840));
        assert_eq!(target_size(1920, 1080, Quality::K4), (3840, 2160));
        assert_eq!(target_size(720, 1280, Quality::K2), (1440, 2560));
        assert_eq!(target_size(1080, 1920, Quality::P1080x60), (1080, 1920));
        assert_eq!(target_size(2160, 3840, Quality::P1080x60), (1080, 1920));
        assert_eq!(target_size(1920, 1080, Quality::P1080x60), (1920, 1080));
        assert_eq!(target_size(1440, 1440, Quality::P1080x60), (1080, 1080));
        let (w, h) = target_size(886, 1920, Quality::K2);
        assert!(w % 2 == 0 && h == 2560, "{w}x{h}");
    }

    #[test]
    fn probe_reads_size_fps_audio_and_turned_phone_clips() {
        let j = r#"{"streams":[
            {"codec_type":"video","width":1920,"height":1080,"avg_frame_rate":"30000/1001","side_data_list":[{"rotation":-90}],"disposition":{"attached_pic":0}},
            {"codec_type":"audio"}],"format":{"duration":"42.5"}}"#;
        let i = parse_probe(j).unwrap();
        assert_eq!((i.width, i.height), (1080, 1920));
        assert!((i.fps - 29.97).abs() < 0.01 && i.audio && i.duration == 42.5);
        let cover_only = r#"{"streams":[{"codec_type":"video","width":500,"height":500,"disposition":{"attached_pic":1}}],"format":{}}"#;
        assert!(parse_probe(cover_only).is_err());
    }

    #[test]
    fn steady_60_only_for_fast_clips() {
        let i = |fps| Info { width: 1080, height: 1920, duration: 1.0, fps, audio: true };
        assert_eq!(out_fps(&i(59.94), Quality::P1080x60), (60.0, true));
        assert_eq!(out_fps(&i(50.0), Quality::P1080x60), (60.0, true));
        assert_eq!(out_fps(&i(29.97), Quality::P1080x60), (29.97, false));
        assert_eq!(out_fps(&i(120.0), Quality::K4), (60.0, false));
        assert_eq!(Quality::parse("1080p60"), Quality::P1080x60);
    }

    #[test]
    fn filter_sharpens_only_when_upscaling() {
        let small = Info { width: 1080, height: 1920, duration: 1.0, fps: 30.0, audio: true };
        assert!(video_filter(&small, Quality::K4).contains("unsharp"));
        let big = Info { width: 2160, height: 3840, ..small };
        assert!(!video_filter(&big, Quality::K4).contains("unsharp"));
        assert!(video_filter(&big, Quality::K2).starts_with("scale=1440:2560"));
    }

    #[test]
    fn args_progress_and_names() {
        let a = encoder_args(Encoder::Nvenc, Quality::K4, 60.0).join(" ");
        assert!(a.contains("h264_nvenc") && a.contains("-b:v 50M") && a.contains("-profile:v high") && a.contains("-g 120"), "{a}");
        assert!(encoder_args(Encoder::X264, Quality::K2, 25.0).join(" ").contains("-level 5.2"));
        assert_eq!(parse_progress("out_time_us=12500000"), Some(12.5));
        assert_eq!(parse_progress("out_time_us=N/A"), None);
        assert_eq!(parse_progress("frame=10"), None);
        assert_eq!(output_name(Path::new(r"C:\v\เต้น: ใหม่.mov"), Quality::K2), "เต้น  ใหม่ (TikTok 2K)");
    }

    /// Real encode with the bundled FFmpeg: `cargo test --release live_tiktok -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_tiktok() {
        let bin = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin");
        let tools = Tools { ytdlp: bin.join("yt-dlp.exe"), ffmpeg_dir: Some(bin.clone()), deno: None, fpcalc: None };
        let d = std::env::temp_dir().join(format!("bk-tt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let src = d.join("ต้นฉบับ.mp4");
        let ok = hidden(bin.join("ffmpeg.exe"))
            .args(["-v", "error", "-f", "lavfi", "-i", "testsrc2=s=720x1280:r=30:d=4", "-f", "lavfi", "-i", "sine=f=440:d=4", "-shortest", "-c:v", "libx264", "-c:a", "aac"])
            .arg(&src)
            .status()
            .unwrap();
        assert!(ok.success());
        let src60 = d.join("60fps.mp4");
        let ok = hidden(bin.join("ffmpeg.exe"))
            .args(["-v", "error", "-f", "lavfi", "-i", "testsrc2=s=1080x1920:r=60000/1001:d=3", "-f", "lavfi", "-i", "sine=d=3", "-shortest", "-c:v", "libx264", "-c:a", "aac"])
            .arg(&src60)
            .status()
            .unwrap();
        assert!(ok.success());
        let job = Job { id: 2, path: src60.to_string_lossy().into(), quality: Quality::P1080x60, dir: d.to_string_lossy().into() };
        let p = run(&tools, &job, &Arc::new(Mutex::new(None)), &|_| {}).unwrap();
        let out = PathBuf::from(p.out.unwrap());
        let info = probe(&tools, &out).unwrap();
        println!("1080p60 -> {}x{} {:.3} fps {:.2}s, {} KB", info.width, info.height, info.fps, info.duration, p.size_out.unwrap() / 1024);
        assert_eq!((info.width, info.height), (1080, 1920));
        assert!((info.fps - 60.0).abs() < 0.01, "{}", info.fps);
        for q in [Quality::K2, Quality::K4] {
            let job = Job { id: 1, path: src.to_string_lossy().into(), quality: q, dir: d.to_string_lossy().into() };
            let t = std::time::Instant::now();
            let p = run(&tools, &job, &Arc::new(Mutex::new(None)), &|_| {}).unwrap();
            let out = PathBuf::from(p.out.unwrap());
            let info = probe(&tools, &out).unwrap();
            println!("{:?} {} {:?} -> {}x{} {:.1}s audio={} in {:.1}s, {} KB", q, p.device.unwrap(), out.file_name().unwrap(), info.width, info.height, info.duration, info.audio, t.elapsed().as_secs_f64(), p.size_out.unwrap() / 1024);
            assert_eq!((info.width, info.height), target_size(720, 1280, q));
            assert!(info.audio && (info.duration - 4.0).abs() < 0.2);
            assert!(!out.with_extension("mp4.part").exists());
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
