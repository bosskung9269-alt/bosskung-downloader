// A ไลฟ์ session: the preview (encoder with only the MJPEG preview, sound meters) and the live run
// (encoder + one pusher per destination, sound into the encoder). Each pusher reconnects on its own;
// a refused stream key stops that destination instead of retrying forever. Every child process is
// killed on stop and when the app exits.
use super::audio::{Audio, Gains, Levels};
use super::config::LiveConfig;
use super::{devices, graph};
use crate::downloader::Tools;
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum DestState {
    Off,
    Connecting,
    /// `slow`: the upload cannot keep up (ffmpeg speed under 0.95x)
    Live { kbps: u32, secs: u64, slow: bool },
    Retrying { in_secs: u32, reason: String },
    Failed { reason: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// the platform refused the stream key
    Auth,
    Network,
    Other,
}

/// Seconds before reconnect attempt `attempt` (1-based): 2, 4, 8, 16, then 30.
pub fn backoff(attempt: u32) -> u32 {
    match attempt {
        0 | 1 => 2,
        2 => 4,
        3 => 8,
        4 => 16,
        _ => 30,
    }
}

/// Why a pusher ended, from the last lines it wrote.
pub fn classify_exit(stderr_tail: &str) -> Exit {
    let s = stderr_tail.to_lowercase();
    // status codes only as words ("401 Unauthorized", "returned 403"), never inside port numbers
    let code = |c: &str| s.split(|ch: char| !ch.is_ascii_alphanumeric()).any(|w| w == c);
    let auth = ["bad stream key", "unauthorized", "forbidden", "invalid stream key", "netstream.publish.badname", "authentication"];
    let net = ["connection refused", "timed out", "-10054", "-10060", "-10061", "network is unreachable", "broken pipe", "connection reset", "i/o error", "end of file", "failed to resolve", "could not connect"];
    if code("401") || code("403") || auth.iter().any(|k| s.contains(k)) {
        Exit::Auth
    } else if net.iter().any(|k| s.contains(k)) {
        Exit::Network
    } else {
        Exit::Other
    }
}

/// What a pusher's ending leads to: retry later, or give up with a reason the user can act on.
pub fn after_pusher_exit(exit: Exit, attempt: u32) -> DestState {
    match exit {
        Exit::Auth => DestState::Failed { reason: "stream key ไม่ถูก หรือหมดอายุ — ขอ key ใหม่แล้วใส่อีกครั้ง".into() },
        Exit::Network => DestState::Retrying { in_secs: backoff(attempt), reason: "เน็ตหลุด".into() },
        Exit::Other => DestState::Retrying { in_secs: backoff(attempt), reason: "การเชื่อมต่อหลุด".into() },
    }
}

/// A run that streamed at least this long was really accepted by the platform.
pub const GOOD_RUN_SECS: u64 = 15;

/// Reconnect rules for one destination across its runs.
#[derive(Default)]
pub struct Retry {
    attempt: u32,
    /// runs in a row that got data out but were dropped before GOOD_RUN_SECS
    short: u32,
}

impl Retry {
    /// After a pusher ended: `ran_secs` = how long it streamed, `got_output` = whether any data went out.
    pub fn after(&mut self, exit: Exit, ran_secs: u64, got_output: bool) -> DestState {
        if ran_secs >= GOOD_RUN_SECS {
            self.attempt = 0;
            self.short = 0;
        } else if got_output {
            // the server took the connection and then dropped it: a refused key often looks like this
            self.short += 1;
        }
        self.attempt += 1;
        if exit != Exit::Auth && self.short >= 3 {
            return DestState::Failed {
                reason: "เชื่อมต่อได้แล้วหลุดทันที 3 ครั้งติด — stream key อาจไม่ถูก หรือ server ปฏิเสธ ตรวจ key แล้วเริ่มใหม่".into(),
            };
        }
        after_pusher_exit(exit, self.attempt)
    }
}

#[derive(Debug, PartialEq)]
pub enum Decision {
    Restart { drop_camera: bool, whole_screen: bool, note: String },
    Stop { reason: String },
}

/// The encoder is restarted once (without the camera if the camera failed, on the whole screen if
/// the window is gone); a second failure stops the live.
#[derive(Default)]
pub struct EncoderPolicy {
    restarts: u32,
}

impl EncoderPolicy {
    pub fn next(&mut self, stderr_tail: &str) -> Decision {
        let last = stderr_tail.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
        if self.restarts >= 1 {
            return Decision::Stop { reason: format!("การจับภาพหยุดทำงาน: {last}") };
        }
        self.restarts += 1;
        let s = stderr_tail.to_lowercase();
        let drop_camera = s.contains("dshow") || s.contains("video=") || s.contains("could not run graph");
        let whole_screen = s.contains("gfxcapture") || s.contains("capture source");
        let note = if drop_camera {
            "กล้องใช้งานไม่ได้ (อาจถูกโปรแกรมอื่นใช้อยู่หรือหลุด) — ไลฟ์ต่อโดยไม่มีกล้อง".to_string()
        } else if whole_screen {
            "หน้าต่างที่เลือกถูกปิดหรือย่อ — เปลี่ยนไปจับทั้งจอแทน".to_string()
        } else {
            format!("การจับภาพสะดุด เริ่มใหม่อัตโนมัติ ({last})")
        };
        Decision::Restart { drop_camera, whole_screen, note }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Report {
    pub kbps: u32,
    pub secs: u64,
    pub slow: bool,
}

/// Pusher `-progress` lines -> a Report at each "progress=" line. kbps is what went out per second of
/// wall clock since the last report (ffmpeg's own bitrate= is an average over stream time, which hides
/// a slow upload).
#[derive(Default)]
pub struct Progress {
    size: u64,
    secs: u64,
    speed: Option<f32>,
    last: Option<(u64, f64)>,
    kbps: u32,
}

impl Progress {
    /// `now` = seconds on a steady clock.
    pub fn line(&mut self, l: &str, now: f64) -> Option<Report> {
        let (k, v) = l.trim().split_once('=')?;
        match k {
            "total_size" => {
                if let Ok(x) = v.parse() {
                    self.size = x;
                }
            }
            "out_time_us" => {
                if let Ok(x) = v.parse::<u64>() {
                    self.secs = x / 1_000_000;
                }
            }
            "speed" => self.speed = v.trim_end_matches('x').trim().parse().ok(),
            "progress" => {
                if let Some((size, at)) = self.last {
                    if now - at > 0.0 {
                        self.kbps = (self.size.saturating_sub(size) as f64 * 8.0 / 1000.0 / (now - at)) as u32;
                    }
                }
                self.last = Some((self.size, now));
                let slow = self.secs >= 5 && self.speed.is_some_and(|s| s < 0.95);
                return Some(Report { kbps: self.kbps, secs: self.secs, slow });
            }
            _ => {}
        }
        None
    }
}

/// Watches the encoder's frame count: no new frame for STALL_SECS (START_GRACE_SECS before the
/// first one) means the capture froze (a minimised or unchanging window sends nothing).
pub const STALL_SECS: f64 = 8.0;
pub const START_GRACE_SECS: f64 = 15.0;

#[derive(Default)]
pub struct Stall {
    frame: u64,
    since: f64,
}

impl Stall {
    /// A frame count from the stats at `now` (seconds since the encoder started).
    pub fn frame(&mut self, frame: u64, now: f64) {
        if frame > self.frame {
            self.frame = frame;
            self.since = now;
        }
    }
    pub fn stalled(&self, now: f64) -> bool {
        if self.frame == 0 {
            now > START_GRACE_SECS
        } else {
            now - self.since > STALL_SECS
        }
    }
}

/// The frame count in an encoder "-stats" line.
pub fn parse_frame(line: &str) -> Option<u64> {
    line.trim_start().strip_prefix("frame=")?.split_whitespace().next()?.parse().ok()
}

/// The ffmpeg input number in an error line ("[in#2/dshow @ …]"), to know which camera went away.
pub fn camera_input(line: &str) -> Option<usize> {
    let i = line.find("[in#")? + 4;
    let rest = &line[i..];
    let end = rest.find('/')?;
    rest[..end].parse().ok()
}

/// An encoder error line saying the camera went away during the run.
pub fn camera_lost(line: &str) -> bool {
    let l = line.to_lowercase();
    l.contains("dshow") && ["i/o error", "device lost", "error during demuxing", "could not read", "device removed"].iter().any(|k| l.contains(k))
}

/// `nvidia-smi --query-gpu=utilization.gpu,utilization.encoder --format=csv,noheader,nounits` -> (card %, encoder %).
pub fn parse_gpu(out: &str) -> Option<(u32, u32)> {
    let mut it = out.lines().next()?.split(',').map(|s| s.trim().trim_end_matches('%').trim().parse::<u32>());
    match (it.next(), it.next()) {
        (Some(Ok(g)), Some(Ok(e))) => Some((g, e)),
        _ => None,
    }
}

/// The card's load now (NVIDIA only; None elsewhere).
fn gpu_load() -> Option<(u32, u32)> {
    use std::os::windows::process::CommandExt;
    let out = Command::new("nvidia-smi")
        .args(["--query-gpu=utilization.gpu,utilization.encoder", "--format=csv,noheader,nounits"])
        .stdin(Stdio::null())
        .creation_flags(0x0800_0000)
        .output()
        .ok()?;
    parse_gpu(&String::from_utf8_lossy(&out.stdout))
}

/// Encoder "-stats" line: (fps, dropped frames).
pub fn parse_stats(line: &str) -> Option<(f32, u64)> {
    if !line.trim_start().starts_with("frame=") {
        return None;
    }
    let field = |name: &str| -> Option<&str> {
        let i = line.find(name)? + name.len();
        line[i..].split_whitespace().next()
    };
    let fps = field("fps=")?.parse().ok()?;
    let drop = field("drop=").and_then(|v| v.parse().ok()).unwrap_or(0);
    Some((fps, drop))
}

/// Whole JPEG pictures taken off the front of `buf` (the encoder's MJPEG preview stream).
pub fn split_jpegs(buf: &mut Vec<u8>) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let Some(start) = buf.windows(2).position(|w| w == [0xFF, 0xD8]) else {
            buf.clear();
            break;
        };
        let Some(end) = buf[start + 2..].windows(2).position(|w| w == [0xFF, 0xD9]).map(|i| start + 2 + i + 2) else {
            buf.drain(..start);
            break;
        };
        out.push(buf[start..end].to_vec());
        buf.drain(..end);
    }
    out
}

pub fn base64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    s
}

/// The session's child processes: stop / drop kills them all.
#[derive(Default)]
pub struct Kids(Mutex<Vec<Child>>);

impl Kids {
    /// Starts `c` (no console window) and keeps it; returns its process id.
    pub fn spawn(&self, c: &mut Command) -> std::io::Result<u32> {
        let child = self.start(c)?;
        let id = child.id();
        self.0.lock().unwrap().push(child);
        Ok(id)
    }

    /// Starts `c` and hands it back, still killed by `kill_all` through its id.
    pub fn start(&self, c: &mut Command) -> std::io::Result<Child> {
        use std::os::windows::io::AsRawHandle;
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
        let child = c.spawn()?;
        let job = app_job();
        if job != 0 {
            // SAFETY: both handles are valid; failure only means no crash protection for this child.
            unsafe { windows_sys::Win32::System::JobObjects::AssignProcessToJobObject(job as _, child.as_raw_handle() as _) };
        }
        Ok(child)
    }

    /// Keeps a child started with `start`, so `kill_all` ends it too.
    pub fn adopt(&self, child: Child) {
        self.0.lock().unwrap().push(child);
    }

    pub fn kill_all(&self) {
        for mut k in self.0.lock().unwrap().drain(..) {
            let _ = k.kill();
            let _ = k.wait();
        }
    }
}

/// The app's job object: every live ffmpeg is put in it, and Windows kills them all when the app's
/// last handle to it closes (the app exits, crashes or is killed from Task Manager).
fn app_job() -> isize {
    use std::sync::OnceLock;
    use windows_sys::Win32::System::JobObjects::{
        CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    static JOB: OnceLock<isize> = OnceLock::new();
    *JOB.get_or_init(|| {
        // SAFETY: plain Win32 calls on a job handle this function owns for the life of the process.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return 0;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(job, JobObjectExtendedLimitInformation, &info as *const _ as _, std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32);
            job as isize
        }
    })
}

/// Whether `child` is in the app's kill-on-close job.
#[cfg(test)]
pub fn in_app_job(child: &Child) -> bool {
    use std::os::windows::io::AsRawHandle;
    let mut inside = 0;
    // SAFETY: the child's process handle is valid while `child` lives.
    unsafe { windows_sys::Win32::System::JobObjects::IsProcessInJob(child.as_raw_handle() as _, app_job() as _, &mut inside) };
    inside != 0
}

impl Drop for Kids {
    fn drop(&mut self) {
        self.kill_all();
    }
}


impl Kids {
    /// Waits for process `pid` to end; None when `stop` was set first (the process is left to kill_all).
    pub fn wait(&self, pid: u32, stop: &dyn Fn() -> bool) -> Option<ExitStatus> {
        loop {
            {
                let mut v = self.0.lock().unwrap();
                match v.iter_mut().position(|k| k.id() == pid) {
                    None => return None,
                    Some(i) => {
                        if let Ok(Some(st)) = v[i].try_wait() {
                            v.remove(i);
                            return Some(st);
                        }
                    }
                }
            }
            if stop() {
                return None;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    pub fn kill(&self, pid: u32) {
        if let Some(k) = self.0.lock().unwrap().iter_mut().find(|k| k.id() == pid) {
            let _ = k.kill();
        }
    }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DestStatus {
    pub id: String,
    pub state: DestState,
}

/// What the tab shows ("live-state", every second).
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub running: bool,
    pub preview: bool,
    pub encoder_fps: f32,
    pub dropped: u64,
    pub dests: Vec<DestStatus>,
    /// something changed by itself (camera dropped, window gone)
    pub note: Option<String>,
    /// the live stopped because of this
    pub error: Option<String>,
    /// card and NVENC load in % (NVIDIA only)
    pub gpu: Option<u32>,
    pub nvenc: Option<u32>,
    /// ซับสด, when a scene has a live-subtitle layer
    pub live_sub: Option<super::livesub::SubStatus>,
}

pub type Emit = Arc<dyn Fn(&str, serde_json::Value) + Send + Sync>;

/// The encoder's stdin as it is now: the sound goes there, and is dropped while the encoder restarts.
#[derive(Clone, Default)]
struct Slot(Arc<Mutex<Option<ChildStdin>>>);

impl Write for Slot {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let mut s = self.0.lock().unwrap();
        if let Some(w) = s.as_mut() {
            if w.write_all(b).is_err() {
                *s = None;
            }
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Run {
    stop: Arc<AtomicBool>,
    audio: Option<Audio>,
    kids: Arc<Kids>,
    threads: Vec<std::thread::JoinHandle<()>>,
    onair: Onair,
    preview_only: bool,
    /// the microphone for ซับสด, and the subtitle picture's port (both can appear mid-live)
    tap: super::audio::Tap,
    sub_port: Arc<Mutex<Option<u16>>>,
}

/// The live-subtitle engine kept across preview restarts and from preview to live, so editing
/// layers does not reload the model; shut down when the user stops or no scene has its layer.
struct SubKeep {
    engine: super::livesub::Engine,
    tap: std::sync::mpsc::Sender<Vec<f32>>,
    words: String,
    kids: Arc<Kids>,
}

#[derive(Clone)]
struct Ctx {
    emit: Emit,
    ffmpeg: std::path::PathBuf,
    stop: Arc<AtomicBool>,
    kids: Arc<Kids>,
    status: Arc<Mutex<Status>>,
}

impl Ctx {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
    fn set_dest(&self, id: &str, state: DestState) {
        let mut s = self.status.lock().unwrap();
        if let Some(d) = s.dests.iter_mut().find(|d| d.id == id) {
            d.state = state;
        }
    }
    /// sleeps up to `secs`, waking early when the session stops or `cancel` says so
    fn nap(&self, secs: u32, cancel: &dyn Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(secs as u64);
        while Instant::now() < end && !self.stopped() && !cancel() {
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

/// Reads a child's stderr, keeping the last lines and handing each line (split on \r or \n) to `each`.
fn read_lines(mut r: impl Read + Send + 'static, tail: Arc<Mutex<VecDeque<String>>>, each: impl Fn(&str) + Send + 'static) {
    std::thread::spawn(move || {
        let (mut buf, mut line) = ([0u8; 4096], Vec::new());
        while let Ok(n) = r.read(&mut buf) {
            if n == 0 {
                break;
            }
            for &c in &buf[..n] {
                if c == b'\r' || c == b'\n' {
                    if !line.is_empty() {
                        let l = String::from_utf8_lossy(&line).into_owned();
                        each(&l);
                        let mut t = tail.lock().unwrap();
                        t.push_back(l);
                        if t.len() > 30 {
                            t.pop_front();
                        }
                        line.clear();
                    }
                } else {
                    line.push(c);
                }
            }
        }
    });
}

/// The window to capture on this (re)start: the one found before while it still exists (its title
/// may have changed, e.g. a browser tab), otherwise whatever has the saved title now.
pub fn pick_window(before: Option<u64>, before_alive: bool, by_title: Option<u64>) -> Option<u64> {
    match before {
        Some(h) if before_alive => Some(h),
        _ => by_title,
    }
}

/// What resolving layers needs from the outside world (so it can be tested without Windows or ffmpeg).
pub struct Env<'a> {
    /// (title, handle found before) -> (handle now, its area on screen)
    pub window: &'a dyn Fn(&str, Option<u64>) -> (Option<u64>, Option<graph::Area>),
    pub file_exists: &'a dyn Fn(&str) -> bool,
    /// draws a text layer into a PNG of w x h pixels and returns its path
    pub text_png: &'a dyn Fn(&super::config::Layer, u32, u32) -> Result<String, String>,
    /// how many screens there are now
    pub monitors: usize,
    /// the live-subtitle picture's local port, when the transcriber is running
    pub sub_port: Option<u16>,
}

/// The file in an "Error opening input file …" line: a picture or video ffmpeg could not open.
pub fn failed_input(line: &str) -> Option<String> {
    let i = line.find("Error opening input file ")? + "Error opening input file ".len();
    let p = line[i..].trim().trim_end_matches('.').trim();
    (!p.is_empty()).then(|| p.to_string())
}

/// The scene's visible layers as sources ffmpeg can open; a layer that cannot be shown (file gone,
/// window closed or minimised, camera lost) is left out with a Thai note. `windows` keeps each window
/// layer's handle across restarts (its title may change).
pub fn resolve(
    scene: &super::config::Scene,
    canvas: &super::config::Canvas,
    windows: &mut HashMap<String, (String, u64)>,
    broken: &std::collections::HashSet<String>,
    env: &Env,
) -> (Vec<graph::Resolved>, Vec<String>) {
    use super::config::LayerKind;
    use graph::Input;
    let (ch, cw) = (canvas.height, graph::even(canvas.height as f32 * 16.0 / 9.0));
    let (mut out, mut notes) = (Vec::new(), Vec::new());
    let mut cameras_used: Vec<&str> = Vec::new();
    for l in scene.layers.iter().filter(|l| l.visible) {
        let input = match &l.kind {
            LayerKind::Screen { monitor } => {
                if (*monitor as usize) < env.monitors {
                    Some(Input::Monitor { idx: *monitor, region: None })
                } else {
                    notes.push(format!("เลเยอร์ {}: ไม่พบจอที่ {}", l.name, monitor + 1));
                    None
                }
            }
            LayerKind::Window { title } => {
                // the handle found before for this scene's layer, unless the layer now names another window
                let key = format!("{}/{}", scene.id, l.id);
                let before = windows.get(&key).filter(|(t, _)| t == title).map(|(_, h)| *h);
                let (h, area) = (env.window)(title, before);
                match h {
                    Some(h) => {
                        windows.insert(key, (title.clone(), h));
                    }
                    None => {
                        windows.remove(&key);
                    }
                }
                match area {
                    Some(a) => Some(Input::Monitor { idx: a.monitor, region: Some((a.x.max(0) as u32, a.y.max(0) as u32, a.w, a.h)) }),
                    None => {
                        notes.push(if h.is_some() {
                            format!("เลเยอร์ {}: หน้าต่างถูกย่ออยู่ — ซ่อนไว้จนกว่าจะเปิดหน้าต่าง", l.name)
                        } else {
                            format!("เลเยอร์ {}: ไม่พบหน้าต่าง \"{title}\"", l.name)
                        });
                        None
                    }
                }
            }
            LayerKind::Camera { device } => {
                if device.is_empty() {
                    notes.push(format!("เลเยอร์ {}: ยังไม่ได้เลือกกล้อง", l.name));
                    None
                } else if cameras_used.contains(&device.as_str()) {
                    // one camera can be opened once: a second layer on it would make ffmpeg fail
                    notes.push(format!("เลเยอร์ {}: กล้องนี้ใช้ในเลเยอร์อื่นแล้ว", l.name));
                    None
                } else if broken.contains(device) {
                    notes.push(format!("เลเยอร์ {}: กล้องใช้งานไม่ได้ (ถูกถอดหรือมีโปรแกรมอื่นใช้อยู่)", l.name));
                    None
                } else {
                    cameras_used.push(device);
                    Some(Input::Camera(device.clone()))
                }
            }
            LayerKind::Image { path } | LayerKind::Video { path } => {
                if broken.contains(path) {
                    notes.push(format!("เลเยอร์ {}: เปิดไฟล์ {path} ไม่ได้", l.name));
                    None
                } else if (env.file_exists)(path) {
                    Some(if matches!(l.kind, LayerKind::Video { .. }) { Input::Video(path.clone()) } else { Input::File(path.clone()) })
                } else {
                    notes.push(format!("เลเยอร์ {}: ไม่พบไฟล์ {path}", l.name));
                    None
                }
            }
            LayerKind::Text { .. } => match (env.text_png)(l, graph::even(l.w * cw as f32), graph::even(l.h * ch as f32)) {
                Ok(png) => Some(Input::File(png)),
                Err(e) => {
                    notes.push(format!("เลเยอร์ {}: {e}", l.name));
                    None
                }
            },
            LayerKind::Color { color } => Some(Input::Color(color.clone())),
            LayerKind::LiveSub { .. } if out.iter().any(|r: &graph::Resolved| matches!(r.input, Input::SubFeed(_))) => {
                notes.push(format!("เลเยอร์ {}: มีซับสดในฉากนี้แล้ว ใช้ได้ฉากละหนึ่ง", l.name));
                None
            }
            LayerKind::LiveSub { .. } => match env.sub_port {
                Some(p) => Some(Input::SubFeed(p)),
                None => {
                    notes.push(format!("เลเยอร์ {}: ซับสดยังไม่พร้อม — ดูข้อความซับสดในแถบด้านล่าง", l.name));
                    None
                }
            },
        };
        if let Some(input) = input {
            out.push(graph::Resolved { layer: l.clone(), input });
        }
    }
    (out, notes)
}

/// The encoder: runs, and is restarted by EncoderPolicy when it ends by itself.
/// Shared with `Live::apply`: the config the encoder uses on its next (re)start, a restart request
/// (not a failure), and the encoder's process id.
#[derive(Clone)]
struct Onair {
    cfg: Arc<Mutex<LiveConfig>>,
    restart: Arc<AtomicBool>,
    pid: Arc<Mutex<Option<u32>>>,
    /// bumped by each apply: pushers reconnect at once (their ffmpeg cannot follow an encoder restart,
    /// measured: the relay drops the next stream), not counted as a failure
    round: Arc<std::sync::atomic::AtomicU64>,
}

fn real_env_text(ffmpeg: std::path::PathBuf, fonts: Arc<Vec<(String, Vec<u8>)>>, canvas_h: u32) -> impl Fn(&super::config::Layer, u32, u32) -> Result<String, String> {
    move |l: &super::config::Layer, w: u32, h: u32| {
        use std::hash::{Hash, Hasher};
        let super::config::LayerKind::Text { text, font, size, color, outline, border } = &l.kind else { return Err("ไม่ใช่ข้อความ".into()) };
        let px = ((*size / 100.0) * canvas_h as f32).round().max(8.0) as u32;
        let mut hs = std::collections::hash_map::DefaultHasher::new();
        (text, font, px, color, outline, border.to_bits(), w, h).hash(&mut hs);
        let out = crate::subtitle::work_root().join("live-text").join(format!("text-{:016x}.png", hs.finish()));
        if !out.is_file() {
            let ass = super::text::text_ass(text, font, px, color, outline, *border, w, h);
            super::text::render(&ffmpeg, &fonts, &ass, w, h, &out)?;
        }
        Ok(out.to_string_lossy().into_owned())
    }
}

#[allow(clippy::too_many_arguments)]
fn encoder_loop(ctx: Ctx, onair: Onair, preview_only: bool, ports: Vec<(String, u16)>, slot: Slot, fonts: Arc<Vec<(String, Vec<u8>)>>, sub_port: Arc<Mutex<Option<u16>>>) {
    let mut policy = EncoderPolicy::default();
    // cameras that went away and files ffmpeg could not open: left out from then on
    let mut lost: std::collections::HashSet<String> = Default::default();
    let mut windows: HashMap<String, (String, u64)> = HashMap::new();
    let window_env = |title: &str, before: Option<u64>| {
        let alive = before.is_some_and(devices::window_alive);
        let h = pick_window(before, alive, if alive { None } else { devices::find_window(title) });
        (h, h.and_then(devices::window_area))
    };
    let file_env = |p: &str| std::path::Path::new(p).is_file();
    let session_start = Instant::now();
    while !ctx.stopped() {
        let my_round = onair.round.load(Ordering::Relaxed);
        let cfg = onair.cfg.lock().unwrap().clone();
        let text_env = real_env_text(ctx.ffmpeg.clone(), fonts.clone(), cfg.canvas.height);
        let env = Env { window: &window_env, file_exists: &file_env, text_png: &text_env, monitors: devices::monitor_count(), sub_port: *sub_port.lock().unwrap() };
        let (layers, notes) = resolve(super::config::active(&cfg), &cfg.canvas, &mut windows, &lost, &env);
        ctx.status.lock().unwrap().note = if notes.is_empty() { None } else { Some(notes.join(" · ")) };
        // a restart carries on the stream's clock from the start of the live
        let plan = graph::plan_from(&cfg, &layers, &ports, preview_only, session_start.elapsed().as_secs_f64());
        let mut c = Command::new(&ctx.ffmpeg);
        c.args(&plan.encoder).stdout(Stdio::piped()).stderr(Stdio::piped());
        c.stdin(if preview_only { Stdio::null() } else { Stdio::piped() });
        let mut child = match ctx.kids.start(&mut c) {
            Ok(ch) => ch,
            Err(e) => {
                ctx.status.lock().unwrap().error = Some(format!("เปิด FFmpeg ไม่ได้: {e}"));
                ctx.stop.store(true, Ordering::Relaxed);
                return;
            }
        };
        *slot.0.lock().unwrap() = child.stdin.take();
        let (out, err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let pid = child.id();
        ctx.kids.0.lock().unwrap().push(child);
        *onair.pid.lock().unwrap() = Some(pid);
        // an apply that came while this encoder was being prepared (it saw no pid): start again with it
        if onair.round.load(Ordering::Relaxed) != my_round {
            onair.restart.store(true, Ordering::Relaxed);
            ctx.kids.kill(pid);
        }
        let emit = ctx.emit.clone();
        std::thread::spawn(move || {
            let mut out = out;
            let (mut buf, mut chunk) = (Vec::new(), [0u8; 65536]);
            while let Ok(n) = out.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(last) = split_jpegs(&mut buf).pop() {
                    emit("live-preview", serde_json::Value::String(base64(&last)));
                }
            }
        });
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let status = ctx.status.clone();
        let began = Instant::now();
        let stall = Arc::new(Mutex::new(Stall::default()));
        let st2 = stall.clone();
        // the camera going away mid-run: restart without it (the overlay already let it go)
        let camera_gone = Arc::new(AtomicBool::new(false));
        let gone_flag = camera_gone.clone();
        let gone_input: Arc<Mutex<Option<usize>>> = Default::default();
        let gone_in = gone_input.clone();
        read_lines(err, tail.clone(), move |l| {
            if let Some((fps, drop)) = parse_stats(l) {
                let mut s = status.lock().unwrap();
                s.encoder_fps = fps;
                s.dropped = drop;
            }
            if let Some(f) = parse_frame(l) {
                st2.lock().unwrap().frame(f, began.elapsed().as_secs_f64());
            }
            if camera_lost(l) {
                *gone_in.lock().unwrap() = camera_input(l);
                gone_flag.store(true, Ordering::Relaxed);
            }
        });
        // watchdog: a frozen capture never makes ffmpeg exit by itself
        let done = Arc::new(AtomicBool::new(false));
        {
            let (done, kids, tail, stop, camera_gone) = (done.clone(), ctx.kids.clone(), tail.clone(), ctx.stop.clone(), camera_gone.clone());
            std::thread::spawn(move || {
                while !done.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_secs(1));
                    if camera_gone.load(Ordering::Relaxed) {
                        tail.lock().unwrap().push_back("[dshow] camera lost: could not run graph".into());
                        kids.kill(pid);
                        break;
                    }
                    if stall.lock().unwrap().stalled(began.elapsed().as_secs_f64()) {
                        tail.lock().unwrap().push_back("[watchdog] capture stalled".into());
                        kids.kill(pid);
                        break;
                    }
                }
            });
        }
        let stop = ctx.stop.clone();
        let ended = ctx.kids.wait(pid, &|| stop.load(Ordering::Relaxed));
        done.store(true, Ordering::Relaxed);
        *slot.0.lock().unwrap() = None;
        *onair.pid.lock().unwrap() = None;
        if ended.is_none() || ctx.stopped() {
            return;
        }
        // "ใช้กับไลฟ์" / a scene switch: start again with the new layers; not a failure
        if onair.restart.swap(false, Ordering::Relaxed) {
            continue;
        }
        std::thread::sleep(Duration::from_millis(300)); // let the last stderr lines arrive
        if began.elapsed() > Duration::from_secs(60) {
            policy = EncoderPolicy::default(); // a long good run earns a fresh restart
        }
        let text: Vec<String> = tail.lock().unwrap().iter().filter(|l| parse_stats(l).is_none()).cloned().collect();
        // a picture or video ffmpeg could not open: leave that layer out next time
        for f in text.iter().filter_map(|l| failed_input(l)) {
            lost.insert(f);
        }
        match policy.next(&text.join("\n")) {
            Decision::Restart { drop_camera, note, .. } => {
                if drop_camera {
                    // the camera named by its input, or every camera when ffmpeg did not say which
                    match gone_input.lock().unwrap().and_then(|i| plan.cameras.iter().find(|(n, _)| *n == i)) {
                        Some((_, dev)) => {
                            lost.insert(dev.clone());
                        }
                        None => lost.extend(plan.cameras.iter().map(|(_, d)| d.clone())),
                    }
                }
                ctx.status.lock().unwrap().note = Some(note);
            }
            Decision::Stop { reason } => {
                let mut s = ctx.status.lock().unwrap();
                s.error = Some(reason);
                s.running = false;
                s.preview = false;
                drop(s);
                ctx.stop.store(true, Ordering::Relaxed);
                ctx.kids.kill_all();
                return;
            }
        }
    }
}

/// One destination: pusher, its progress, reconnects; a refused key ends it.
fn pusher_loop(ctx: Ctx, id: String, args: Vec<String>, toggles: Arc<Mutex<HashMap<String, bool>>>, round: Arc<std::sync::atomic::AtomicU64>) {
    let on = || *toggles.lock().unwrap().get(&id).unwrap_or(&false);
    let mut retry = Retry::default();
    while !ctx.stopped() {
        let my_round = round.load(Ordering::Relaxed);
        if !on() {
            ctx.set_dest(&id, DestState::Off);
            std::thread::sleep(Duration::from_millis(300));
            continue;
        }
        ctx.set_dest(&id, DestState::Connecting);
        let mut c = Command::new(&ctx.ffmpeg);
        c.args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = match ctx.kids.start(&mut c) {
            Ok(ch) => ch,
            Err(_) => return,
        };
        let (out, err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let pid = child.id();
        ctx.kids.0.lock().unwrap().push(child);
        let connected = Arc::new(AtomicBool::new(false));
        {
            let (ctx2, id2, connected) = (ctx.clone(), id.clone(), connected.clone());
            std::thread::spawn(move || {
                let mut p = Progress::default();
                let clock = Instant::now();
                let mut text = String::new();
                let mut out = out;
                let mut buf = [0u8; 4096];
                while let Ok(n) = out.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    text.push_str(&String::from_utf8_lossy(&buf[..n]));
                    while let Some(i) = text.find('\n') {
                        let line: String = text.drain(..=i).collect();
                        if let Some(r) = p.line(&line, clock.elapsed().as_secs_f64()) {
                            // out_time only moves once the platform takes the stream
                            if r.secs > 0 || r.kbps > 0 {
                                connected.store(true, Ordering::Relaxed);
                                ctx2.set_dest(&id2, DestState::Live { kbps: r.kbps, secs: r.secs, slow: r.slow });
                            }
                        }
                    }
                }
            });
        }
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        read_lines(err, tail.clone(), |_| {});
        let began = Instant::now();
        let stop = ctx.stop.clone();
        let (kids, toggles2, id2) = (ctx.kids.clone(), toggles.clone(), id.clone());
        let round2 = round.clone();
        let ended = ctx.kids.wait(pid, &|| {
            if !*toggles2.lock().unwrap().get(&id2).unwrap_or(&false) || round2.load(Ordering::Relaxed) != my_round {
                kids.kill(pid); // switched off during the live, or the picture was applied anew
            }
            stop.load(Ordering::Relaxed)
        });
        if ended.is_none() || ctx.stopped() {
            return;
        }
        if !on() || round.load(Ordering::Relaxed) != my_round {
            continue; // reconnect at once with the new picture
        }
        let ran = began.elapsed().as_secs();
        std::thread::sleep(Duration::from_millis(200));
        let text = tail.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\n");
        let state = retry.after(classify_exit(&text), ran, connected.load(Ordering::Relaxed));
        ctx.set_dest(&id, state.clone());
        match state {
            DestState::Failed { .. } => return,
            DestState::Retrying { in_secs, .. } => ctx.nap(in_secs, &|| !on()),
            _ => {}
        }
    }
}

/// "ไลฟ์ 2026-12-16 14-05 (ซับ).srt" in the save folder; returns its path.
fn save_srt(cues: &[super::livesub::Cue]) -> Result<String, String> {
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    // SAFETY: fills a plain struct.
    let st = unsafe {
        let mut st = std::mem::zeroed();
        GetLocalTime(&mut st);
        st
    };
    let dir = std::path::PathBuf::from(crate::settings::load().save_dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let name = format!("ไลฟ์ {:04}-{:02}-{:02} {:02}-{:02} (ซับ)", st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute);
    let out = crate::stems::unique_file(&dir, &name, "srt");
    std::fs::write(&out, super::livesub::srt(cues)).map_err(|e| e.to_string())?;
    Ok(out.to_string_lossy().into_owned())
}

/// Free local UDP ports, one per destination id.
fn free_ports(ids: &[String]) -> Vec<(String, u16)> {
    let socks: Vec<_> = ids.iter().filter_map(|_| std::net::UdpSocket::bind("127.0.0.1:0").ok()).collect();
    ids.iter().zip(socks.iter()).filter_map(|(id, s)| Some((id.clone(), s.local_addr().ok()?.port()))).collect()
}

/// The tab's session.
pub struct Live {
    emit: Emit,
    /// the app's current tools (FFmpeg can be installed while the app runs)
    tools: Arc<std::sync::RwLock<Tools>>,
    gains: Arc<Mutex<Gains>>,
    run: Mutex<Option<Run>>,
    status: Arc<Mutex<Status>>,
    toggles: Arc<Mutex<HashMap<String, bool>>>,
    /// Kanit / Prompt for text layers
    fonts: Arc<Vec<(String, Vec<u8>)>>,
    sub: Arc<Mutex<Option<SubKeep>>>,
    /// the scenes the live-subtitle engine draws for (kept in step with what is on air)
    sub_cfg: Arc<Mutex<LiveConfig>>,
}

impl Live {
    pub fn new(app: tauri::AppHandle, tools: Arc<std::sync::RwLock<Tools>>, fonts: Arc<Vec<(String, Vec<u8>)>>) -> Self {
        use tauri::Emitter;
        let mut l = Self::with_emit(tools, Arc::new(move |name, value| {
            let _ = app.emit(name, value);
        }));
        l.fonts = fonts;
        l
    }

    pub fn with_emit(tools: Arc<std::sync::RwLock<Tools>>, emit: Emit) -> Self {
        Live { emit, tools, gains: Default::default(), run: Mutex::new(None), status: Default::default(), toggles: Default::default(), fonts: Default::default(), sub: Default::default(), sub_cfg: Default::default() }
    }

    /// "ใช้กับไลฟ์" / a scene switch: the running encoder starts again with these scenes; the
    /// destinations' connections are left alone.
    pub fn apply(&self, c: &LiveConfig) -> Result<(), String> {
        let run = self.run.lock().unwrap();
        let run = run.as_ref().ok_or("ยังไม่ได้เริ่มไลฟ์หรือพรีวิว")?;
        let now = {
            let mut cfg = run.onair.cfg.lock().unwrap();
            cfg.scenes = c.scenes.clone();
            cfg.active_scene = c.active_scene.clone();
            super::config::migrate(&mut cfg);
            cfg.clone()
        };
        // a live-subtitle layer added (or the model downloaded) during the live starts here
        let got = self.ensure_sub(&now);
        *run.tap.lock().unwrap() = got.as_ref().map(|(tx, _)| tx.clone());
        *run.sub_port.lock().unwrap() = got.map(|(_, p)| p);
        if let Some(pid) = *run.onair.pid.lock().unwrap() {
            run.onair.restart.store(true, Ordering::Relaxed);
            run.kids.kill(pid);
        }
        run.onair.round.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    pub fn set_gains(&self, g: Gains) {
        *self.gains.lock().unwrap() = g;
    }

    pub fn toggle(&self, id: &str, on: bool) {
        self.toggles.lock().unwrap().insert(id.to_string(), on);
    }

    /// Shows the picture (no sound to the encoder, meters only); nothing is sent anywhere.
    pub fn preview(&self, c: LiveConfig) -> Result<(), String> {
        self.begin(c, true)
    }

    pub fn start(&self, c: LiveConfig) -> Result<(), String> {
        self.begin(c, false)
    }

    fn begin(&self, mut c: LiveConfig, preview_only: bool) -> Result<(), String> {
        super::config::migrate(&mut c); // there is always a scene to put on air
        self.stop_run(false);
        let ffmpeg = self.tools.read().unwrap().ffmpeg_dir.as_ref().map(|d| d.join("ffmpeg.exe")).filter(|p| p.is_file())
            .ok_or("ไม่พบ FFmpeg — ไปที่ ☰ → ส่วนประกอบที่จำเป็น")?;
        let enabled: Vec<String> = c.destinations.iter().filter(|d| d.enabled).map(|d| d.id.clone()).collect();
        if !preview_only && enabled.is_empty() {
            return Err("ยังไม่ได้เปิดช่องไหนเลย".into());
        }
        let ports = if preview_only { Vec::new() } else { free_ports(&enabled) };
        {
            let mut t = self.toggles.lock().unwrap();
            t.clear();
            for id in &enabled {
                t.insert(id.clone(), true);
            }
            let mut s = self.status.lock().unwrap();
            *s = Status {
                running: !preview_only,
                preview: preview_only,
                dests: if preview_only { Vec::new() } else { enabled.iter().map(|id| DestStatus { id: id.clone(), state: DestState::Connecting }).collect() },
                ..Default::default()
            };
        }
        let now = *self.gains.lock().unwrap(); // (released before set_gains locks it again)
        self.set_gains(Gains { mic: c.mic_volume, desk: c.desktop_volume, ..now });
        let stop = Arc::new(AtomicBool::new(false));
        let kids = Arc::new(Kids::default());
        let ctx = Ctx { emit: self.emit.clone(), ffmpeg, stop: stop.clone(), kids: kids.clone(), status: self.status.clone() };
        let slot = Slot::default();
        let onair = Onair { cfg: Arc::new(Mutex::new(c.clone())), restart: Default::default(), pid: Default::default(), round: Default::default() };
        // ซับสด: running while any scene has its layer and the model is here (toggling needs no restart)
        let got = self.ensure_sub(&c);
        if !preview_only {
            if let Some(k) = self.sub.lock().unwrap().as_ref() {
                k.engine.take_cues(); // this live's .srt starts now
            }
        }
        let tap: super::audio::Tap = Arc::new(Mutex::new(got.as_ref().map(|(tx, _)| tx.clone())));
        let sub_port = Arc::new(Mutex::new(got.map(|(_, p)| p)));
        let emit = self.emit.clone();
        let audio = Audio::start(
            c.mic.clone(),
            if preview_only { None } else { Some(Box::new(slot.clone())) },
            self.gains.clone(),
            move |l: Levels| emit("live-levels", serde_json::to_value(l).unwrap()),
            tap.clone(),
        );
        let mut threads = Vec::new();
        let plan = graph::plan(&c, &[], &ports, preview_only);
        {
            let (ctx, onair, ports, fonts) = (ctx.clone(), onair.clone(), ports.clone(), self.fonts.clone());
            let sub_port = sub_port.clone();
            threads.push(std::thread::spawn(move || encoder_loop(ctx, onair, preview_only, ports, slot, fonts, sub_port)));
        }
        for (id, args) in plan.pushers {
            let (ctx, toggles) = (ctx.clone(), self.toggles.clone());
            let round = onair.round.clone();
            threads.push(std::thread::spawn(move || pusher_loop(ctx, id, args, toggles, round)));
        }
        {
            let (ctx, sub) = (ctx.clone(), self.sub.clone());
            threads.push(std::thread::spawn(move || {
                let mut tick = 0u32;
                while !ctx.stopped() {
                    if tick % 2 == 0 {
                        let load = gpu_load();
                        let mut s = ctx.status.lock().unwrap();
                        s.gpu = load.map(|l| l.0);
                        s.nvenc = load.map(|l| l.1);
                    }
                    let st = sub.lock().unwrap().as_ref().map(|k| k.engine.status());
                    if st.is_some() {
                        ctx.status.lock().unwrap().live_sub = st;
                    }
                    tick += 1;
                    let s = ctx.status.lock().unwrap().clone();
                    (ctx.emit)("live-state", serde_json::to_value(s).unwrap());
                    std::thread::sleep(Duration::from_secs(1));
                }
                let s = ctx.status.lock().unwrap().clone();
                (ctx.emit)("live-state", serde_json::to_value(s).unwrap());
            }));
        }
        *self.run.lock().unwrap() = Some(Run { stop, audio: Some(audio), kids, threads, onair, preview_only, tap, sub_port });
        Ok(())
    }

    /// Keeps the live-subtitle engine in step with `c`: started when a scene has its layer and the
    /// files are here, kept (same words) or replaced, shut down when no scene has the layer.
    /// Returns the microphone sender and the picture port.
    fn ensure_sub(&self, c: &LiveConfig) -> Option<(std::sync::mpsc::Sender<Vec<f32>>, u16)> {
        use super::config::LayerKind;
        use super::livesub::{Engine, Look, Setup, SubStatus};
        *self.sub_cfg.lock().unwrap() = c.clone();
        let mut keep = self.sub.lock().unwrap();
        if !super::config::has_live_sub(c) {
            if let Some(k) = keep.take() {
                k.engine.stop();
            }
            return None;
        }
        if crate::stems::missing_files(&crate::subtitle::live_files()) > 0 {
            self.status.lock().unwrap().live_sub = Some(SubStatus { note: Some("ยังไม่ได้โหลดโมเดลซับสด — โหลดในแผงของเลเยอร์ซับสด".into()), ..Default::default() });
            return None;
        }
        if keep.as_ref().is_some_and(|k| k.words != c.live_sub_words) {
            if let Some(k) = keep.take() {
                k.engine.stop();
            }
        }
        if let Some(k) = keep.as_ref() {
            k.engine.set_on(c.live_sub_on);
            return Some((k.tap.clone(), k.engine.port()));
        }
        let pack = crate::stems::pack_dir().ok()?;
        let ffmpeg = self.tools.read().unwrap().ffmpeg_dir.as_ref().map(|d| d.join("ffmpeg.exe"))?;
        let cfg = self.sub_cfg.clone();
        let look = Arc::new(move || {
            let c = cfg.lock().unwrap();
            let ch = c.canvas.height;
            let cw = graph::even(ch as f32 * 16.0 / 9.0);
            super::config::active(&c).layers.iter().filter(|l| l.visible).find_map(|l| match &l.kind {
                LayerKind::LiveSub { font, size, color, outline, border, box_color, box_opacity, lines } => Some((
                    Look {
                        font: font.clone(),
                        px: ((size / 100.0) * ch as f32).round().max(8.0) as u32,
                        color: color.clone(),
                        outline: outline.clone(),
                        border: *border,
                        box_color: box_color.clone(),
                        box_opacity: *box_opacity,
                    },
                    graph::even(l.w * cw as f32),
                    graph::even(l.h * ch as f32),
                    *lines as usize,
                )),
                _ => None,
            })
        });
        let work = crate::subtitle::work_root().join("live-sub");
        let _ = std::fs::create_dir_all(&work);
        let setup = Setup {
            server: pack.join(crate::subtitle::SERVER.0),
            model: pack.join(crate::subtitle::MODEL.0),
            words: c.live_sub_words.clone(),
            ffmpeg,
            fonts: self.fonts.clone(),
            look,
            work,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let kids = Arc::new(Kids::default());
        match Engine::start(setup, rx, kids.clone(), c.live_sub_on) {
            Ok(engine) => {
                let port = engine.port();
                *keep = Some(SubKeep { engine, tap: tx.clone(), words: c.live_sub_words.clone(), kids });
                Some((tx, port))
            }
            Err(e) => {
                self.status.lock().unwrap().live_sub = Some(SubStatus { note: Some(e), ..Default::default() });
                None
            }
        }
    }

    /// ซับสด on / off during a preview or a live; no restart, the destinations are left alone.
    pub fn set_live_sub(&self, on: bool) {
        self.sub_cfg.lock().unwrap().live_sub_on = on;
        if let Some(k) = self.sub.lock().unwrap().as_ref() {
            k.engine.set_on(on);
        }
    }

    /// Ends the preview or the live: every ffmpeg is killed, and the live-subtitle engine too.
    pub fn stop(&self) {
        self.stop_run(true);
    }

    /// `stop_sub` false: a preview restart or preview -> live keeps the transcriber loaded.
    fn stop_run(&self, stop_sub: bool) {
        let run = self.run.lock().unwrap().take();
        if let Some(run) = run {
            self.end_run(run);
        }
        if stop_sub {
            if let Some(k) = self.sub.lock().unwrap().take() {
                k.engine.stop();
                k.kids.kill_all();
            }
        }
    }

    fn end_run(&self, mut run: Run) {
        run.stop.store(true, Ordering::Relaxed);
        // the encoder and senders first: nothing below may wait on them
        run.kids.kill_all();
        *run.tap.lock().unwrap() = None;
        if let Some(a) = run.audio.take() {
            a.stop();
        }
        for t in run.threads.drain(..) {
            let _ = t.join();
        }
        // the whole live's subtitles, next to the downloads (also when the live ended on an error)
        let cues = if run.preview_only { Vec::new() } else { self.sub.lock().unwrap().as_ref().map(|k| k.engine.take_cues()).unwrap_or_default() };
        let saved = if cues.is_empty() { None } else { save_srt(&cues).ok() };
        let mut s = self.status.lock().unwrap();
        s.running = false;
        s.preview = false;
        s.dests.clear();
        s.live_sub = None;
        if let Some(p) = saved {
            s.note = Some(format!("บันทึกซับของไลฟ์นี้แล้ว: {p}"));
        }
        let s = s.clone();
        (self.emit)("live-state", serde_json::to_value(s).unwrap());
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_caps_at_30() {
        let v: Vec<u32> = (1..=7).map(backoff).collect();
        assert_eq!(v, vec![2, 4, 8, 16, 30, 30, 30]);
    }

    #[test]
    fn exits_are_told_apart() {
        assert_eq!(classify_exit("[rtmp @ 0] Server error: Bad stream key"), Exit::Auth);
        assert_eq!(classify_exit("Server returned 401 Unauthorized"), Exit::Auth);
        assert_eq!(classify_exit("[tls @ 0] 403 Forbidden"), Exit::Auth);
        assert_eq!(classify_exit("Connection refused"), Exit::Network);
        assert_eq!(classify_exit("Error number -10054 occurred"), Exit::Network);
        assert_eq!(classify_exit("udp://127.0.0.1:41000: Connection timed out"), Exit::Network);
        assert_eq!(classify_exit("something odd"), Exit::Other);
        // a port number that happens to contain 401 / 403 is not a refused key
        assert_eq!(classify_exit("udp://127.0.0.1:40130?timeout=5000000: Connection timed out"), Exit::Network);
        assert_eq!(classify_exit("rtmp://x:14031/app: Connection refused"), Exit::Network);
    }

    #[test]
    fn auth_failure_stops_retrying() {
        match after_pusher_exit(Exit::Auth, 1) {
            DestState::Failed { reason } => assert!(reason.contains("key"), "{reason}"),
            s => panic!("{s:?}"),
        }
    }

    #[test]
    fn network_failure_retries() {
        assert_eq!(after_pusher_exit(Exit::Network, 3), DestState::Retrying { in_secs: 8, reason: "เน็ตหลุด".into() });
        assert!(matches!(after_pusher_exit(Exit::Other, 1), DestState::Retrying { in_secs: 2, .. }));
    }

    #[test]
    fn dropped_right_after_connecting_three_times_means_the_server_refuses() {
        let mut r = Retry::default();
        assert!(matches!(r.after(Exit::Network, 3, true), DestState::Retrying { in_secs: 2, .. }));
        assert!(matches!(r.after(Exit::Network, 4, true), DestState::Retrying { in_secs: 4, .. }));
        match r.after(Exit::Other, 2, true) {
            DestState::Failed { reason } => assert!(reason.contains("key"), "{reason}"),
            s => panic!("{s:?}"),
        }
    }

    #[test]
    fn no_connection_at_all_keeps_retrying_and_a_good_run_starts_over() {
        let mut r = Retry::default();
        for _ in 0..6 {
            assert!(matches!(r.after(Exit::Network, 0, false), DestState::Retrying { .. }), "internet down: keep trying");
        }
        assert!(matches!(r.after(Exit::Network, 0, false), DestState::Retrying { in_secs: 30, .. }));
        let mut r = Retry::default();
        r.after(Exit::Network, 3, true);
        r.after(Exit::Network, 3, true);
        assert!(matches!(r.after(Exit::Network, 600, true), DestState::Retrying { in_secs: 2, .. }), "a long run resets");
        assert!(matches!(r.after(Exit::Network, 3, true), DestState::Retrying { .. }));
        assert!(matches!(r.after(Exit::Auth, 0, false), DestState::Failed { .. }));
    }

    #[test]
    fn the_same_window_is_kept_while_it_exists() {
        assert_eq!(pick_window(Some(7), true, None), Some(7), "title changed, same window");
        assert_eq!(pick_window(Some(7), false, Some(9)), Some(9), "window gone, another has the title");
        assert_eq!(pick_window(None, false, Some(9)), Some(9), "first start");
        assert_eq!(pick_window(Some(7), false, None), None);
    }

    #[test]
    fn a_frozen_capture_is_noticed() {
        let mut s = Stall::default();
        assert!(!s.stalled(14.0), "time to open the devices");
        assert!(s.stalled(15.5), "no first frame after 15 s");
        let mut s = Stall::default();
        s.frame(30, 1.0);
        s.frame(90, 2.0);
        assert!(!s.stalled(9.0));
        s.frame(90, 9.0); // the same count keeps coming: nothing new
        assert!(s.stalled(10.5));
        s.frame(95, 10.6);
        assert!(!s.stalled(11.0));
        assert_eq!(parse_frame("frame=  264 fps= 52 q=20.0 size=N/A"), Some(264));
        assert_eq!(parse_frame("[mjpeg] x"), None);
    }

    #[test]
    fn a_lost_camera_is_noticed_from_its_errors() {
        assert!(!camera_lost("[dshow @ 0000020f] real-time buffer [Logitech C920] [video input] too full or near too full (101% of size: 3041280 [rtbufsize parameter])! frame dropped!"), "a full buffer is not a loss");
        assert!(camera_lost("[in#1/dshow @ 000001] Error during demuxing: I/O error"));
        assert!(camera_lost("[dshow @ 0] Device lost"));
        assert!(!camera_lost("[dshow @ 0] real-time buffer 85% full"), "a warning is not a loss");
        assert!(!camera_lost("[mpegts @ 0] error writing packet"));
    }

    #[test]
    fn gpu_load_is_read() {
        assert_eq!(parse_gpu("28, 99\r\n"), Some((28, 99)));
        assert_eq!(parse_gpu("28 %, 57 %"), Some((28, 57)));
        assert_eq!(parse_gpu("NVIDIA-SMI has failed"), None);
    }

    fn scene(layers: Vec<super::super::config::Layer>) -> super::super::config::Scene {
        super::super::config::Scene { id: "s".into(), name: "s".into(), layers }
    }

    fn env_all_ok() -> (
        impl Fn(&str, Option<u64>) -> (Option<u64>, Option<graph::Area>),
        impl Fn(&str) -> bool,
        impl Fn(&super::super::config::Layer, u32, u32) -> Result<String, String>,
    ) {
        (
            |title: &str, _| if title == "Game" { (Some(7), Some(graph::Area { monitor: 1, x: 10, y: 20, w: 800, h: 600 })) } else { (None, None) },
            |p: &str| !p.contains("missing"),
            |l: &super::super::config::Layer, w, h| Ok(format!("C:/t/{}-{w}x{h}.png", l.id)),
        )
    }

    #[test]
    fn missing_files_are_left_out() {
        use super::super::config::{Canvas, Encoder, Layer, LayerKind};
        let (w, f, tx) = env_all_ok();
        let env = Env { window: &w, file_exists: &f, text_png: &tx, monitors: 2, sub_port: None };
        let s = scene(vec![
            Layer::new("a", "จอ", LayerKind::Screen { monitor: 0 }, 0.0, 0.0, 1.0, 1.0),
            Layer::new("b", "โลโก้", LayerKind::Image { path: "C:/missing.png".into() }, 0.0, 0.0, 0.1, 0.1),
            Layer::new("c", "เกม", LayerKind::Window { title: "Game".into() }, 0.5, 0.0, 0.5, 0.5),
            Layer::new("d", "ชื่อ", LayerKind::Text { text: "สวัสดี".into(), font: "Kanit".into(), size: 6.0, color: "#ffffff".into(), outline: "#000000".into(), border: 8.0 }, 0.0, 0.8, 0.5, 0.1),
            Layer::new("e", "ปิดอยู่", LayerKind::Window { title: "Closed".into() }, 0.0, 0.0, 0.2, 0.2),
        ]);
        let canvas = Canvas { height: 1080, fps: 60, encoder: Encoder::Nvenc };
        let mut windows = HashMap::new();
        let (r, notes) = resolve(&s, &canvas, &mut windows, &Default::default(), &env);
        let ids: Vec<&str> = r.iter().map(|x| x.layer.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "c", "d"], "missing file and closed window left out, order kept");
        assert_eq!(r[1].input, graph::Input::Monitor { idx: 1, region: Some((10, 20, 800, 600)) });
        assert_eq!(r[2].input, graph::Input::File("C:/t/d-960x108.png".into()), "text drawn at its box size");
        assert_eq!(windows.get("s/c"), Some(&("Game".to_string(), 7)), "the window handle is kept for this scene's layer");
        assert!(notes.iter().any(|n| n.contains("โลโก้")) && notes.iter().any(|n| n.contains("ปิดอยู่")), "{notes:?}");
    }

    #[test]
    fn copied_and_changed_window_layers_find_their_own_window() {
        use super::super::config::{Canvas, Encoder, Layer, LayerKind};
        let (w, f, tx) = env_all_ok();
        let looked: std::cell::RefCell<Vec<(String, Option<u64>)>> = Default::default();
        let win = |title: &str, before: Option<u64>| {
            looked.borrow_mut().push((title.to_string(), before));
            w(title, before)
        };
        let env = Env { window: &win, file_exists: &f, text_png: &tx, monitors: 2, sub_port: None };
        let canvas = Canvas { height: 1080, fps: 60, encoder: Encoder::Nvenc };
        let mut windows = HashMap::new();
        let a = scene(vec![Layer::new("layer-2", "เกม", LayerKind::Window { title: "Game".into() }, 0.0, 0.0, 1.0, 1.0)]);
        resolve(&a, &canvas, &mut windows, &Default::default(), &env);
        // scene B copied the layer (same id) and points it at another window
        let mut b = scene(vec![Layer::new("layer-2", "เบราว์เซอร์", LayerKind::Window { title: "Browser".into() }, 0.0, 0.0, 1.0, 1.0)]);
        b.id = "s2".into();
        resolve(&b, &canvas, &mut windows, &Default::default(), &env);
        assert_eq!(looked.borrow()[1], ("Browser".to_string(), None), "not scene A's window");
        // scene A's layer changed to another title: its old window is not reused
        let mut a2 = a.clone();
        a2.layers[0].kind = LayerKind::Window { title: "Other".into() };
        resolve(&a2, &canvas, &mut windows, &Default::default(), &env);
        assert_eq!(looked.borrow()[2], ("Other".to_string(), None));
    }

    #[test]
    fn layers_that_would_stop_the_live_are_skipped() {
        use super::super::config::{Canvas, Encoder, Layer, LayerKind};
        let (w, f, tx) = env_all_ok();
        let env = Env { window: &w, file_exists: &f, text_png: &tx, monitors: 1, sub_port: None };
        let s = scene(vec![
            Layer::new("a", "จอ 2", LayerKind::Screen { monitor: 1 }, 0.0, 0.0, 1.0, 1.0),
            Layer::new("b", "กล้องว่าง", LayerKind::Camera { device: "".into() }, 0.0, 0.0, 0.2, 0.2),
            Layer::new("c", "กล้อง 1", LayerKind::Camera { device: "Cam".into() }, 0.0, 0.0, 0.2, 0.2),
            Layer::new("d", "กล้องซ้ำ", LayerKind::Camera { device: "Cam".into() }, 0.5, 0.0, 0.2, 0.2),
            Layer::new("e", "โลโก้เสีย", LayerKind::Image { path: "C:/bad.png".into() }, 0.0, 0.0, 0.2, 0.2),
        ]);
        let broken: std::collections::HashSet<String> = ["C:/bad.png".to_string()].into();
        let (r, notes) = resolve(&s, &Canvas { height: 1080, fps: 60, encoder: Encoder::Nvenc }, &mut HashMap::new(), &broken, &env);
        assert_eq!(r.iter().map(|x| x.layer.id.as_str()).collect::<Vec<_>>(), vec!["c"], "{notes:?}");
        for name in ["จอ 2", "กล้องว่าง", "กล้องซ้ำ", "โลโก้เสีย"] {
            assert!(notes.iter().any(|n| n.contains(name)), "{name}: {notes:?}");
        }
        assert_eq!(failed_input("Error opening input file C:\\pics\\bad.png."), Some("C:\\pics\\bad.png".into()));
        assert_eq!(failed_input("[in#2 @ 0] Error opening input: Invalid data found when processing input"), None);
    }

    #[test]
    fn only_one_live_subtitle_layer_is_shown() {
        // the feed serves one picture: a second layer would make ffmpeg wait for it forever
        use super::super::config::{Canvas, Encoder, Layer, LayerKind};
        let (w, f, tx) = env_all_ok();
        let env = Env { window: &w, file_exists: &f, text_png: &tx, monitors: 1, sub_port: Some(45000) };
        let sub = |id: &str| Layer::new(id, id, LayerKind::LiveSub { font: "Kanit".into(), size: 6.0, color: "#fff".into(), outline: "#000".into(), border: 9.0, box_color: "#000".into(), box_opacity: 0.5, lines: 2 }, 0.0, 0.8, 1.0, 0.2);
        let (r, notes) = resolve(&scene(vec![sub("a"), sub("b")]), &Canvas { height: 1080, fps: 60, encoder: Encoder::Nvenc }, &mut HashMap::new(), &Default::default(), &env);
        assert_eq!(r.len(), 1, "{notes:?}");
        assert!(notes.iter().any(|n| n.contains("b")), "{notes:?}");
    }

    #[test]
    fn lost_camera_drops_only_that_layer() {
        use super::super::config::{Canvas, Encoder, Layer, LayerKind};
        let (w, f, tx) = env_all_ok();
        let env = Env { window: &w, file_exists: &f, text_png: &tx, monitors: 2, sub_port: None };
        let s = scene(vec![
            Layer::new("a", "กล้อง A", LayerKind::Camera { device: "Cam A".into() }, 0.0, 0.0, 0.3, 0.3),
            Layer::new("b", "กล้อง B", LayerKind::Camera { device: "Cam B".into() }, 0.5, 0.0, 0.3, 0.3),
        ]);
        let lost: std::collections::HashSet<String> = ["Cam A".to_string()].into();
        let (r, notes) = resolve(&s, &Canvas { height: 1080, fps: 60, encoder: Encoder::Nvenc }, &mut HashMap::new(), &lost, &env);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].input, graph::Input::Camera("Cam B".into()));
        assert!(notes.iter().any(|n| n.contains("กล้อง A")), "{notes:?}");
    }

    #[test]
    fn the_lost_camera_is_told_by_its_input() {
        assert_eq!(camera_input("[in#2/dshow @ 000001] Error during demuxing: I/O error"), Some(2));
        assert_eq!(camera_input("[dshow @ 0] Device lost"), None);
    }

    #[test]
    fn encoder_exit_restarts_once() {
        let mut p = EncoderPolicy::default();
        assert!(matches!(p.next("some error"), Decision::Restart { drop_camera: false, whole_screen: false, .. }));
        assert!(matches!(p.next("some error"), Decision::Stop { .. }));
    }

    #[test]
    fn encoder_restart_without_camera() {
        let mut p = EncoderPolicy::default();
        match p.next("[dshow @ 0] Could not run graph (sometimes caused by a device already in use by other application)") {
            Decision::Restart { drop_camera: true, note, .. } => assert!(note.contains("กล้อง"), "{note}"),
            d => panic!("{d:?}"),
        }
        let mut p = EncoderPolicy::default();
        assert!(matches!(p.next("[Parsed_gfxcapture_0 @ 0] Failed to find capture source"), Decision::Restart { whole_screen: true, .. }));
    }

    #[test]
    fn progress_reports_at_each_block() {
        let mut p = Progress::default();
        assert_eq!(p.line("total_size=0", 0.0), None);
        assert_eq!(p.line("out_time_us=0", 0.0), None);
        assert_eq!(p.line("progress=continue", 0.0), Some(Report { kbps: 0, secs: 0, slow: false }));
        // 1.25 MB more after 1 s of wall clock = 10000 kbps
        p.line("total_size=1250000", 1.0);
        p.line("out_time_us=1000000", 1.0);
        p.line("speed=1.01x", 1.0);
        assert_eq!(p.line("progress=continue", 1.0), Some(Report { kbps: 10000, secs: 1, slow: false }));
    }

    #[test]
    fn a_slow_upload_shows() {
        let mut p = Progress::default();
        p.line("total_size=0", 0.0);
        p.line("progress=continue", 0.0);
        p.line("total_size=500000", 2.0);
        p.line("out_time_us=9000000", 10.0);
        p.line("speed=0.71x", 10.0);
        let r = p.line("progress=continue", 10.0).unwrap();
        assert!(r.slow, "speed under 0.95x after a few seconds = cannot keep up");
        assert_eq!(r.kbps, 400, "sent per wall-clock second, not the stream average");
    }

    #[test]
    fn stats_give_fps_and_drops() {
        assert_eq!(parse_stats("frame=  264 fps= 52 q=20.0 size=N/A time=00:00:04.56 bitrate=N/A dup=0 drop=7 speed= 0.9x"), Some((52.0, 7)));
        assert_eq!(parse_stats("frame=  100 fps=59.9 q=8.0 size=N/A time=00:00:01.60 speed=1x"), Some((59.9, 0)));
        assert_eq!(parse_stats("[mjpeg] warning"), None);
    }

    #[test]
    fn jpegs_are_cut_whole() {
        let mut buf = vec![0xFF, 0xD8, 1, 2, 0xFF, 0xD9, 0xFF, 0xD8, 3];
        let got = split_jpegs(&mut buf);
        assert_eq!(got, vec![vec![0xFF, 0xD8, 1, 2, 0xFF, 0xD9]]);
        assert_eq!(buf, vec![0xFF, 0xD8, 3], "the unfinished picture waits for more bytes");
    }

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn children_die_with_the_app() {
        // in a kill-on-close job: Windows ends them even if the app crashes or is killed
        let kids = Kids::default();
        let child = kids.start(Command::new("ping").args(["-n", "30", "127.0.0.1"])).unwrap();
        let inside = in_app_job(&child);
        let mut child = child;
        let _ = child.kill();
        assert!(inside);
    }

    /// Tests that start a real preview (screen capture + sound) run one at a time: two at once capture
    /// the same screen and can be slow enough to miss their waits.
    static REAL_FFMPEG: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn ffmpeg_installed_after_start_is_used() {
        let _one = REAL_FFMPEG.lock().unwrap_or_else(|e| e.into_inner());
        let bin = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin");
        let tools = Arc::new(std::sync::RwLock::new(Tools { ytdlp: bin.join("yt-dlp.exe"), ffmpeg_dir: None, deno: None, fpcalc: None }));
        let live = Live::with_emit(tools.clone(), Arc::new(|_: &str, _: serde_json::Value| {}));
        assert!(live.preview(LiveConfig::default()).unwrap_err().contains("FFmpeg"));
        tools.write().unwrap().ffmpeg_dir = Some(bin); // ☰ → ส่วนประกอบที่จำเป็น installed it
        assert!(live.preview(LiveConfig::default()).is_ok());
        live.stop();
    }

    #[test]
    fn apply_restarts_only_the_encoder() {
        let _one = REAL_FFMPEG.lock().unwrap_or_else(|e| e.into_inner());
        let bin = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin");
        let tools = Arc::new(std::sync::RwLock::new(Tools { ytdlp: bin.join("yt-dlp.exe"), ffmpeg_dir: Some(bin), deno: None, fpcalc: None }));
        let live = Live::with_emit(tools, Arc::new(|_: &str, _: serde_json::Value| {}));
        let mut c = LiveConfig::default();
        super::super::config::migrate(&mut c);
        assert!(live.apply(&c).is_err(), "nothing running yet");
        live.preview(c.clone()).unwrap();
        let pid = || live.run.lock().unwrap().as_ref().and_then(|r| *r.onair.pid.lock().unwrap());
        let wait = |f: &dyn Fn() -> bool| { for _ in 0..150 { if f() { return true } std::thread::sleep(Duration::from_millis(100)); } false };
        assert!(wait(&|| pid().is_some()), "encoder started");
        let first = pid().unwrap();
        c.scenes[0].layers.push(super::super::config::Layer::new("x", "กล่อง", super::super::config::LayerKind::Color { color: "#ff0000".into() }, 0.0, 0.0, 0.2, 0.2));
        live.apply(&c).unwrap();
        assert!(wait(&|| pid().is_some_and(|p| p != first)), "a new encoder with the new layers");
        let on_air = live.run.lock().unwrap().as_ref().unwrap().onair.cfg.lock().unwrap().clone();
        assert_eq!(on_air.scenes[0].layers.len(), 2);
        assert!(live.status().preview && live.status().error.is_none(), "a restart asked for is not a failure");
        live.stop();
    }

    #[test]
    fn stop_kills_all_children() {
        let kids = Kids::default();
        let a = kids.spawn(Command::new("ping").args(["-n", "30", "127.0.0.1"])).unwrap();
        let b = kids.spawn(Command::new("ping").args(["-n", "30", "127.0.0.1"])).unwrap();
        kids.kill_all();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let alive = |pid: u32| {
            let out = Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH"]).output().unwrap();
            String::from_utf8_lossy(&out.stdout).contains(&pid.to_string())
        };
        assert!(!alive(a) && !alive(b));
    }
}

#[cfg(test)]
mod live_check {
    use super::*;
    use crate::live::config::{default_kbps, Destination, Platform};

    /// Preview 4 s, then "live" 10 s to a local FLV file (the pusher's URL is a folder, the key a file
    /// name), stop, and check the file. Nothing leaves the PC.
    #[test]
    #[ignore]
    fn live_local_run() {
        let bin = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin");
        let tools = Tools { ytdlp: bin.join("yt-dlp.exe"), ffmpeg_dir: Some(bin.clone()), deno: None, fpcalc: None };
        let seen: Arc<Mutex<HashMap<String, usize>>> = Default::default();
        let last_state: Arc<Mutex<String>> = Default::default();
        let (s2, l2) = (seen.clone(), last_state.clone());
        let live = Live::with_emit(Arc::new(std::sync::RwLock::new(tools)), Arc::new(move |name: &str, v: serde_json::Value| {
            *s2.lock().unwrap().entry(name.to_string()).or_default() += 1;
            if name == "live-state" {
                *l2.lock().unwrap() = v.to_string();
            }
        }));
        let dir = std::env::temp_dir().join(format!("bk-live-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut c = LiveConfig::default();
        c.canvas.height = 1080;
        c.destinations.push(Destination {
            id: "file".into(), platform: Platform::Custom, name: "file".into(), url: dir.to_string_lossy().into_owned(), key: "out.flv".into(),
            enabled: true, vertical: false, height: 1080, fps: 60, kbps: default_kbps(1080, 60, false),
        });
        live.preview(c.clone()).unwrap();
        std::thread::sleep(Duration::from_secs(4));
        let previews = *seen.lock().unwrap().get("live-preview").unwrap_or(&0);
        live.start(c.clone()).unwrap();
        std::thread::sleep(Duration::from_secs(6));
        // "ใช้กับไลฟ์" halfway: a second scene with a colour box goes on air; the destination must keep
        // its connection (its clock keeps counting instead of starting again)
        let mut c2 = c.clone();
        super::super::config::migrate(&mut c2);
        let mut s2 = c2.scenes[0].clone();
        s2.id = "scene-2".into();
        s2.layers.push(super::super::config::Layer::new("box", "กล่อง", super::super::config::LayerKind::Color { color: "#ff8800".into() }, 0.0, 0.8, 1.0, 0.2));
        c2.scenes.push(s2);
        c2.active_scene = "scene-2".into();
        live.apply(&c2).unwrap();
        let applied = Instant::now();
        let mut back = None;
        while applied.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(250));
            if last_state.lock().unwrap().contains("\"kind\":\"live\"") && applied.elapsed() > Duration::from_millis(600) {
                back = Some(applied.elapsed());
                break;
            }
        }
        println!("live again {back:?} after the apply");
        let state = last_state.lock().unwrap().clone();
        println!("state while live: {state}");
        let v: serde_json::Value = serde_json::from_str(&state).unwrap();
        // the destination reconnected by itself after the apply and is live with the new picture
        assert_eq!(v["dests"][0]["state"]["kind"], "live", "{state}");
        live.stop();
        let out = dir.join("out.flv");
        let probe = Command::new(bin.join("ffprobe.exe")).args(["-v", "error", "-show_entries", "format=duration:stream=codec_name,width,height", "-of", "csv=p=0"]).arg(&out).output().unwrap();
        println!("previews in 4 s: {previews}; events: {:?}\nfile: {}", seen.lock().unwrap(), String::from_utf8_lossy(&probe.stdout));
        assert!(previews >= 20, "preview about 10 per second");
        assert!(out.is_file());
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod live_check_window {
    use super::*;

    /// Previews a window that does not change (an Explorer or Notepad window): it is captured as its
    /// area of the screen, so frames keep coming and nothing switches to the whole screen.
    #[test]
    #[ignore]
    fn live_window_stall() {
        let bin = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin");
        let tools = Tools { ytdlp: bin.join("yt-dlp.exe"), ffmpeg_dir: Some(bin), deno: None, fpcalc: None };
        // a window that is on screen (not minimised); a browser or this app may still repaint, so prefer others
        let visible: Vec<String> = devices::list(&tools).windows.into_iter()
            .filter(|w| devices::find_window(w).and_then(devices::window_area).is_some()).collect();
        let title = visible.iter().find(|w| !w.contains("Chrome") && !w.contains("Claude")).or(visible.first()).cloned().expect("a visible window");
        let notes: Arc<Mutex<Vec<String>>> = Default::default();
        let n2 = notes.clone();
        let live = Live::with_emit(Arc::new(std::sync::RwLock::new(tools)), Arc::new(move |name: &str, v: serde_json::Value| {
            if name == "live-state" {
                if let Some(n) = v.get("note").and_then(|x| x.as_str()) {
                    n2.lock().unwrap().push(n.to_string());
                }
            }
        }));
        let mut c = LiveConfig::default();
        c.scenes = vec![super::super::config::Scene {
            id: "s".into(),
            name: "s".into(),
            layers: vec![super::super::config::Layer::new("w", "หน้าต่าง", super::super::config::LayerKind::Window { title: title.clone() }, 0.0, 0.0, 1.0, 1.0)],
        }];
        live.preview(c).unwrap();
        std::thread::sleep(Duration::from_secs(20));
        let st = live.status();
        live.stop();
        let n = notes.lock().unwrap();
        println!("window {title:?}\nnotes {:?}\nfps now {}", n.last(), st.encoder_fps);
        assert!(n.is_empty(), "no fallback for a still window: {n:?}");
        assert!(st.encoder_fps >= 9.0, "frames keep coming (the preview alone runs at 10 fps)");
    }
}

#[cfg(test)]
mod live_check_sub {
    use super::*;
    use crate::live::config::{default_kbps, Destination, Layer, LayerKind, Platform};

    /// A live to a local file with a live-subtitle layer: the transcriber gets ready, the encoder
    /// keeps its rate with the subtitle picture, and turning ซับสด off and on does not restart it.
    /// Needs BK_PACK with the Thai model and whisper-server-vk.exe. Nothing leaves the PC.
    #[test]
    #[ignore]
    fn live_sub_in_a_live() {
        let bin = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin");
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let fonts: Vec<(String, Vec<u8>)> = crate::burn::FONTS.iter().map(|f| (f.to_string(), std::fs::read(root.join("../ui").join(f)).unwrap())).collect();
        let tools = Arc::new(std::sync::RwLock::new(Tools { ytdlp: bin.join("yt-dlp.exe"), ffmpeg_dir: Some(bin.clone()), deno: None, fpcalc: None }));
        let mut live = Live::with_emit(tools, Arc::new(|_: &str, _: serde_json::Value| {}));
        live.fonts = Arc::new(fonts);
        let dir = std::env::temp_dir().join(format!("bk-livesub-run-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut c = LiveConfig::default();
        c.canvas.height = 2160;
        super::super::config::migrate(&mut c);
        c.scenes[0].layers.push(Layer::new("sub", "ซับสด", LayerKind::LiveSub {
            font: "Kanit".into(), size: 6.0, color: "#ffffff".into(), outline: "#000000".into(), border: 9.0,
            box_color: "#000000".into(), box_opacity: 0.5, lines: 2,
        }, 0.08, 0.78, 0.84, 0.16));
        c.destinations.push(Destination {
            id: "file".into(), platform: Platform::Custom, name: "file".into(), url: dir.to_string_lossy().into_owned(), key: "out.flv".into(),
            enabled: true, vertical: false, height: 1080, fps: 60, kbps: default_kbps(1080, 60, false),
        });
        // preview, preview again (a layer edit), then the live: the transcriber stays loaded
        let server = || live.sub.lock().unwrap().as_ref().map(|k| k.engine.server_pid());
        live.preview(c.clone()).unwrap();
        let t = Instant::now();
        while !live.status().live_sub.as_ref().is_some_and(|s| s.ready) && t.elapsed() < Duration::from_secs(90) {
            std::thread::sleep(Duration::from_millis(300));
        }
        let first = server();
        live.preview(c.clone()).unwrap();
        std::thread::sleep(Duration::from_secs(2));
        assert_eq!(server(), first, "a preview restart keeps the model loaded");
        live.start(c).unwrap();
        assert_eq!(server(), first, "preview -> live keeps it too");
        let pid = || live.run.lock().unwrap().as_ref().and_then(|r| *r.onair.pid.lock().unwrap());
        std::thread::sleep(Duration::from_secs(1));
        for i in 0..8 {
            let s = live.status();
            println!("t+{i}s pid {:?} fps {} drop {} dest {:?} sub {:?}", pid(), s.encoder_fps, s.dropped, s.dests.first().map(|d| &d.state), s.live_sub.as_ref().map(|x| x.ready));
            std::thread::sleep(Duration::from_secs(1));
        }
        let before = pid();
        live.set_live_sub(false);
        std::thread::sleep(Duration::from_secs(2));
        live.set_live_sub(true);
        std::thread::sleep(Duration::from_secs(4));
        let st = live.status();
        println!("sub {:?}\nfps {} note {:?} dest {:?}", st.live_sub, st.encoder_fps, st.note, st.dests);
        assert_eq!(pid(), before, "toggling does not restart the encoder");
        assert!(st.live_sub.as_ref().is_some_and(|s| s.ready));
        assert!(st.encoder_fps >= 50.0, "the subtitle picture does not slow the live");
        assert!(matches!(st.dests[0].state, DestState::Live { .. }));
        live.stop();
        let _ = std::fs::remove_dir_all(dir);
    }
}
