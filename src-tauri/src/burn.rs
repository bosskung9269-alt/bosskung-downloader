// "ซับอัตโนมัติ" → ฝังลงวิดีโอ: FFmpeg's libass draws the subtitles (ASS made by ui/subs.js) onto
// every frame. Or onto a see-through picture of the clip's size and speed: a .mov with alpha
// (QuickTime Animation) to lay over the clip in Premiere / any editor, with the same animation. Thai is shaped by HarfBuzz, so vowels and tone marks sit right. The same filter makes
// the preview frame, so what the page shows is what the video gets. NVIDIA cards encode with NVENC;
// others with x264. The fonts (Kanit, Prompt: OFL) come from the page's own files (ui/fonts).
use crate::downloader::Tools;
use crate::stems::{safe_file_name, unique_file};
use serde::Serialize;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tauri::{AppHandle, Emitter};

pub const FONTS: [&str; 2] = ["fonts/Kanit-Bold.ttf", "fonts/Prompt-Bold.ttf"];

/// Where the subtitle file, fonts and preview frames are written.
pub fn work_root() -> PathBuf {
    crate::subtitle::work_root().join("render")
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Progress {
    pub id: u64,
    /// working | done | error | cancelled
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pct: Option<f64>,
    /// "NVENC" or "x264"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub out: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn hidden(c: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
}

fn exe(tools: &Tools, name: &str) -> Result<PathBuf, String> {
    tools.ffmpeg_dir.as_ref().map(|d| d.join(name)).filter(|p| p.is_file()).ok_or_else(|| "ไม่พบ FFmpeg — ไปที่ ☰ → ส่วนประกอบที่จำเป็น".to_string())
}

/// Writes the ASS file and the fonts into `dir`; FFmpeg then runs inside `dir`, so the filter
/// needs no Windows paths (their ":" and "\" would need escaping inside a filter).
fn stage(dir: &Path, ass: &str, fonts: &[(String, Vec<u8>)]) -> Result<(), String> {
    std::fs::create_dir_all(dir.join("fonts")).map_err(|e| e.to_string())?;
    for (name, bytes) in fonts {
        let to = dir.join(name);
        if std::fs::metadata(&to).map(|m| m.len() as usize != bytes.len()).unwrap_or(true) {
            std::fs::write(&to, bytes).map_err(|e| e.to_string())?;
        }
    }
    std::fs::write(dir.join("subs.ass"), ass).map_err(|e| format!("เขียนไฟล์ซับไม่ได้: {e}"))
}

const FILTER: &str = "ass=subs.ass:fontsdir=fonts";

/// One frame at `t` seconds with the subtitles drawn, as a PNG (at most 1280 wide) in the work folder.
pub fn preview(tools: &Tools, fonts: &[(String, Vec<u8>)], src: &str, ass: &str, t: f64) -> Result<String, String> {
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = work_root();
    stage(&dir, ass, fonts)?;
    for old in std::fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten() {
        if old.file_name().to_string_lossy().starts_with("frame-") {
            let _ = std::fs::remove_file(old.path());
        }
    }
    let out = dir.join(format!("frame-{}.png", N.fetch_add(1, Ordering::SeqCst)));
    let mut c = Command::new(exe(tools, "ffmpeg.exe")?);
    // -copyts keeps the clip's own clock after the fast seek, so the subtitles line up with it
    c.current_dir(&dir)
        .args(["-v", "error", "-y", "-ss", &format!("{:.3}", t.max(0.0)), "-copyts", "-i"])
        .arg(src)
        .args(["-frames:v", "1", "-vf", &format!("{FILTER},scale='min(1280,iw)':-2")])
        .arg(&out)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    hidden(&mut c);
    let r = c.output().map_err(|e| format!("เปิด FFmpeg ไม่ได้: {e}"))?;
    if !out.is_file() {
        return Err(format!("ทำภาพตัวอย่างไม่ได้: {}", String::from_utf8_lossy(&r.stderr).lines().last().unwrap_or("").trim()));
    }
    Ok(out.to_string_lossy().into_owned())
}

/// Whether this computer can encode H.264 on an NVIDIA card (asked once).
pub(crate) fn has_nvenc(ffmpeg: &Path) -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        let mut c = Command::new(ffmpeg);
        c.args(["-v", "error", "-f", "lavfi", "-i", "color=s=256x256:d=0.2", "-c:v", "h264_nvenc", "-f", "null", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        hidden(&mut c);
        c.status().map(|s| s.success()).unwrap_or(false)
    })
}

/// The first sound track's codec ("" when there is none).
fn audio_codec(tools: &Tools, src: &str) -> String {
    let Ok(probe) = exe(tools, "ffprobe.exe") else { return String::new() };
    let mut c = Command::new(probe);
    c.args(["-v", "error", "-select_streams", "a:0", "-show_entries", "stream=codec_name", "-of", "csv=p=0"]).arg(src).stdin(Stdio::null());
    hidden(&mut c);
    c.output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
}

/// FFmpeg arguments for the see-through video: input (transparent canvas) and output.
pub fn overlay_args(w: u32, h: u32, fps: &str, duration: f64) -> Vec<String> {
    vec![
        "-f".into(), "lavfi".into(), "-i".into(),
        format!("color=c=black@0:s={w}x{h}:r={fps}:d={duration:.3},format=rgba"),
        "-vf".into(), format!("{FILTER}:alpha=1"),
        "-c:v".into(), "qtrle".into(), "-pix_fmt".into(), "argb".into(),
    ]
}

/// The clip's picture size and frame rate ("30000/1001"); 1920x1080 at 30 for sound-only files.
fn video_shape(tools: &Tools, src: &str) -> (u32, u32, String) {
    let fallback = (1920, 1080, "30".to_string());
    let Ok(probe) = exe(tools, "ffprobe.exe") else { return fallback };
    let mut c = Command::new(probe);
    c.args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height,r_frame_rate", "-of", "csv=p=0"]).arg(src).stdin(Stdio::null());
    hidden(&mut c);
    let out = c.output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    let f: Vec<&str> = out.split(',').collect();
    match (f.first().and_then(|x| x.parse().ok()), f.get(1).and_then(|x| x.parse().ok()), f.get(2)) {
        (Some(w), Some(h), Some(r)) if w > 0 && h > 0 && r.contains('/') && !r.starts_with('0') => (w, h, r.to_string()),
        _ => fallback,
    }
}

/// FFmpeg arguments after the input: subtitles drawn, even size (H.264 needs it), the sound copied
/// when MP4 can hold it as it is.
pub fn encode_args(nvenc: bool, audio: &str) -> Vec<String> {
    let mut a: Vec<String> = vec!["-vf".into(), format!("{FILTER},scale=trunc(iw/2)*2:trunc(ih/2)*2,format=yuv420p")];
    if nvenc {
        a.extend(["-c:v", "h264_nvenc", "-preset", "p5", "-rc", "vbr", "-cq", "19", "-b:v", "0"].map(String::from));
    } else {
        a.extend(["-c:v", "libx264", "-preset", "medium", "-crf", "18"].map(String::from));
    }
    match audio {
        "" => a.push("-an".into()),
        "aac" | "mp3" => a.extend(["-c:a", "copy"].map(String::from)),
        _ => a.extend(["-c:a", "aac", "-b:a", "192k"].map(String::from)),
    }
    a.extend(["-movflags", "+faststart"].map(String::from));
    a
}

/// "<seconds>" from FFmpeg's "-progress" line "out_time_us=12345678".
pub fn progress_seconds(line: &str) -> Option<f64> {
    let v = line.strip_prefix("out_time_us=").or_else(|| line.strip_prefix("out_time_ms="))?;
    v.trim().parse::<f64>().ok().filter(|x| *x >= 0.0).map(|us| us / 1_000_000.0)
}

pub struct Burner {
    next: AtomicU64,
    running: Arc<Mutex<Option<(u64, Child)>>>,
    cancelled: Arc<Mutex<Vec<u64>>>,
}

impl Burner {
    pub fn new() -> Self {
        Burner { next: AtomicU64::new(1), running: Arc::new(Mutex::new(None)), cancelled: Arc::new(Mutex::new(Vec::new())) }
    }

    /// Starts making "<name> (ซับ).mp4" (or, with `alpha`, the see-through "<name> (ซับ พื้นใส).mov")
    /// next to the clip; progress goes out as "sub-burn".
    #[allow(clippy::too_many_arguments)]
    pub fn start(&self, app: AppHandle, tools: Tools, fonts: Arc<Vec<(String, Vec<u8>)>>, src: String, ass: String, name: String, duration: f64, alpha: bool) -> u64 {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (running, cancelled) = (self.running.clone(), self.cancelled.clone());
        std::thread::spawn(move || {
            let emit = |mut p: Progress| {
                p.id = id;
                let _ = app.emit("sub-burn", p);
            };
            let stop = || cancelled.lock().unwrap().contains(&id);
            let mut out_file = None;
            let r = burn(&tools, &fonts, &src, &ass, &name, duration, alpha, id, &running, &mut out_file, &|pct, enc| {
                emit(Progress { state: "working".into(), pct: Some(pct), encoder: Some(enc.into()), ..Default::default() })
            }, &stop);
            match r {
                _ if stop() => {
                    if let Some(f) = out_file {
                        let _ = std::fs::remove_file(f);
                    }
                    emit(Progress { state: "cancelled".into(), ..Default::default() })
                }
                Ok((out, enc)) => emit(Progress { state: "done".into(), pct: Some(100.0), out: Some(out), encoder: Some(enc.into()), ..Default::default() }),
                Err(e) => {
                    if let Some(f) = out_file {
                        let _ = std::fs::remove_file(f);
                    }
                    emit(Progress { state: "error".into(), error: Some(e), ..Default::default() })
                }
            }
        });
        id
    }

    pub fn cancel(&self, id: u64) {
        self.cancelled.lock().unwrap().push(id);
        if let Some((rid, child)) = self.running.lock().unwrap().as_mut() {
            if *rid == id {
                let _ = child.kill();
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn burn(
    tools: &Tools,
    fonts: &[(String, Vec<u8>)],
    src: &str,
    ass: &str,
    name: &str,
    duration: f64,
    alpha: bool,
    id: u64,
    running: &Mutex<Option<(u64, Child)>>,
    out_file: &mut Option<PathBuf>,
    report: &dyn Fn(f64, &str),
    stop: &dyn Fn() -> bool,
) -> Result<(String, &'static str), String> {
    let ffmpeg = exe(tools, "ffmpeg.exe")?;
    let dir = crate::subtitle::work_root().join(format!("burn-{id}"));
    stage(&dir, ass, fonts)?;
    let src_dir = Path::new(src).parent().ok_or("ไม่พบโฟลเดอร์ของคลิป")?;
    let out = if alpha {
        unique_file(src_dir, &format!("{} (ซับ พื้นใส)", safe_file_name(name)), "mov")
    } else {
        unique_file(src_dir, &format!("{} (ซับ)", safe_file_name(name)), "mp4")
    };
    *out_file = Some(out.clone());
    let shape = if alpha { Some(video_shape(tools, src)) } else { None };
    let audio = if alpha { String::new() } else { audio_codec(tools, src) };
    let mut tries = vec![true, false];
    if alpha || !has_nvenc(&ffmpeg) {
        tries.remove(0);
    }
    let mut last = String::new();
    for nvenc in tries {
        let enc = if alpha { "alpha" } else if nvenc { "NVENC" } else { "x264" };
        report(0.0, enc);
        let mut c = Command::new(&ffmpeg);
        c.current_dir(&dir).args(["-v", "error", "-y", "-nostats", "-progress", "pipe:1"]);
        match &shape {
            Some((w, h, fps)) => c.args(overlay_args(*w, *h, fps, duration)),
            None => c.arg("-i").arg(src).args(encode_args(nvenc, &audio)),
        };
        c.arg(&out);
        c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        hidden(&mut c);
        let mut child = c.spawn().map_err(|e| format!("เปิด FFmpeg ไม่ได้: {e}"))?;
        let (stdout, stderr) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        *running.lock().unwrap() = Some((id, child));
        let errs = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = std::io::Read::read_to_string(&mut BufReader::new(stderr), &mut s);
            s
        });
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(t) = progress_seconds(&line) {
                if duration > 0.0 {
                    report((t / duration * 100.0).clamp(0.0, 99.5), enc);
                }
            }
        }
        let status = running.lock().unwrap().take().map(|(_, mut ch)| ch.wait());
        let err_text = errs.join().unwrap_or_default();
        if stop() {
            return Err("cancelled".into());
        }
        if matches!(status, Some(Ok(s)) if s.success()) {
            let _ = std::fs::remove_dir_all(&dir);
            return Ok((out.to_string_lossy().into_owned(), enc));
        }
        last = err_text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
    }
    let _ = std::fs::remove_dir_all(&dir);
    Err(format!("ฝังซับไม่สำเร็จ: {last}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fonts() -> Vec<(String, Vec<u8>)> {
        let ui = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ui");
        FONTS.iter().map(|f| (f.to_string(), std::fs::read(ui.join(f)).unwrap())).collect()
    }

    #[test]
    fn progress_lines() {
        assert_eq!(progress_seconds("out_time_us=2500000"), Some(2.5));
        assert_eq!(progress_seconds("out_time_us=N/A"), None);
        assert_eq!(progress_seconds("frame=12"), None);
    }

    #[test]
    fn encoder_and_sound_choices() {
        let a = encode_args(true, "aac").join(" ");
        assert!(a.contains("h264_nvenc") && a.contains("-c:a copy") && a.contains("ass=subs.ass:fontsdir=fonts"));
        let b = encode_args(false, "opus").join(" ");
        assert!(b.contains("libx264") && b.contains("-c:a aac"));
        assert!(encode_args(false, "").contains(&"-an".to_string()));
    }

    #[test]
    fn see_through_video_keeps_the_clip_shape() {
        let a = overlay_args(1080, 1920, "30000/1001", 12.5).join(" ");
        assert!(a.contains("color=c=black@0:s=1080x1920:r=30000/1001:d=12.500,format=rgba"), "{a}");
        assert!(a.contains("ass=subs.ass:fontsdir=fonts:alpha=1") && a.contains("qtrle") && a.contains("argb"));
    }

    #[test]
    fn fonts_and_subtitles_are_staged() {
        let dir = std::env::temp_dir().join(format!("bk-burn-{}", std::process::id()));
        stage(&dir, "[Script Info]", &fonts()).unwrap();
        assert!(dir.join("fonts/Kanit-Bold.ttf").is_file() && dir.join("subs.ass").is_file());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Real burn: BK_CLIP = a clip, BK_ASS = an .ass file; writes "<clip dir>/burn-test (ซับ).mp4"
    /// and a preview frame, and prints where.
    #[test]
    #[ignore]
    fn live_burn() {
        let bin = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin");
        let tools = Tools { ytdlp: bin.join("yt-dlp.exe"), ffmpeg_dir: Some(bin), deno: None, fpcalc: None };
        let clip = std::env::var("BK_CLIP").unwrap();
        let ass = std::fs::read_to_string(std::env::var("BK_ASS").unwrap()).unwrap();
        let t = std::time::Instant::now();
        let png = preview(&tools, &fonts(), &clip, &ass, 6.0).unwrap();
        println!("preview {png} in {:.2}s", t.elapsed().as_secs_f64());
        let t = std::time::Instant::now();
        let mut out = None;
        let (file, enc) = burn(&tools, &fonts(), &clip, &ass, "burn-test", 15.0, false, 99, &Mutex::new(None), &mut out, &|_, _| {}, &|| false).unwrap();
        println!("{enc}: {file} in {:.1}s", t.elapsed().as_secs_f64());
        let t = std::time::Instant::now();
        let (file, enc) = burn(&tools, &fonts(), &clip, &ass, "burn-test", 15.0, true, 98, &Mutex::new(None), &mut out, &|_, _| {}, &|| false).unwrap();
        println!("{enc}: {file} in {:.1}s", t.elapsed().as_secs_f64());
    }
}
