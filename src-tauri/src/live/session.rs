// A ไลฟ์ session: the preview (encoder with only the MJPEG preview, sound meters) and the live run
// (encoder + one pusher per destination, sound into the encoder). Each pusher reconnects on its own;
// a refused stream key stops that destination instead of retrying forever. Every child process is
// killed on stop and when the app exits.
use super::audio::{Audio, Gains, Levels};
use super::config::{LiveConfig, Source};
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
    Live { kbps: u32, secs: u64 },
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

/// Pusher `-progress` lines: Some((kbps, secs)) at each "progress=" line.
#[derive(Default)]
pub struct Progress {
    kbps: u32,
    secs: u64,
}

impl Progress {
    pub fn line(&mut self, l: &str) -> Option<(u32, u64)> {
        let (k, v) = l.trim().split_once('=')?;
        match k {
            "bitrate" => {
                if let Ok(x) = v.trim_end_matches("kbits/s").trim().parse::<f32>() {
                    self.kbps = x as u32;
                }
            }
            "out_time_us" => {
                if let Ok(x) = v.parse::<u64>() {
                    self.secs = x / 1_000_000;
                }
            }
            "progress" => return Some((self.kbps, self.secs)),
            _ => {}
        }
        None
    }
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
    #[cfg(test)]
    pub fn spawn(&self, c: &mut Command) -> std::io::Result<u32> {
        let child = self.start(c)?;
        let id = child.id();
        self.0.lock().unwrap().push(child);
        Ok(id)
    }

    /// Starts `c` and hands it back, still killed by `kill_all` through its id.
    pub fn start(&self, c: &mut Command) -> std::io::Result<Child> {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
        c.spawn()
    }

    pub fn kill_all(&self) {
        for mut k in self.0.lock().unwrap().drain(..) {
            let _ = k.kill();
            let _ = k.wait();
        }
    }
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

/// The encoder: runs, and is restarted by EncoderPolicy when it ends by itself.
fn encoder_loop(ctx: Ctx, mut cfg: LiveConfig, preview_only: bool, ports: Vec<(String, u16)>, slot: Slot) {
    let mut policy = EncoderPolicy::default();
    let mut camera_ok = true;
    while !ctx.stopped() {
        let hwnd = match &cfg.source {
            Source::Window { title } => {
                let h = devices::find_window(title);
                if h.is_none() {
                    ctx.status.lock().unwrap().note = Some("ไม่พบหน้าต่างที่เลือก — จับทั้งจอแทน".into());
                    cfg.source = Source::Screen { monitor: 0 };
                }
                h
            }
            _ => None,
        };
        let plan = graph::plan(&cfg, camera_ok, hwnd, &ports, preview_only);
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
        read_lines(err, tail.clone(), move |l| {
            if let Some((fps, drop)) = parse_stats(l) {
                let mut s = status.lock().unwrap();
                s.encoder_fps = fps;
                s.dropped = drop;
            }
        });
        let began = Instant::now();
        let stop = ctx.stop.clone();
        let ended = ctx.kids.wait(pid, &|| stop.load(Ordering::Relaxed));
        *slot.0.lock().unwrap() = None;
        if ended.is_none() || ctx.stopped() {
            return;
        }
        std::thread::sleep(Duration::from_millis(300)); // let the last stderr lines arrive
        if began.elapsed() > Duration::from_secs(60) {
            policy = EncoderPolicy::default(); // a long good run earns a fresh restart
        }
        let text: Vec<String> = tail.lock().unwrap().iter().filter(|l| parse_stats(l).is_none()).cloned().collect();
        match policy.next(&text.join("\n")) {
            Decision::Restart { drop_camera, whole_screen, note } => {
                camera_ok &= !drop_camera;
                if whole_screen {
                    cfg.source = Source::Screen { monitor: 0 };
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
fn pusher_loop(ctx: Ctx, id: String, args: Vec<String>, toggles: Arc<Mutex<HashMap<String, bool>>>) {
    let on = || *toggles.lock().unwrap().get(&id).unwrap_or(&false);
    let mut attempt = 0u32;
    while !ctx.stopped() {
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
                        if let Some((kbps, secs)) = p.line(&line) {
                            // out_time only moves once the platform takes the stream
                            if secs > 0 || kbps > 0 {
                                connected.store(true, Ordering::Relaxed);
                                ctx2.set_dest(&id2, DestState::Live { kbps, secs });
                            }
                        }
                    }
                }
            });
        }
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        read_lines(err, tail.clone(), |_| {});
        let stop = ctx.stop.clone();
        let (kids, toggles2, id2) = (ctx.kids.clone(), toggles.clone(), id.clone());
        let ended = ctx.kids.wait(pid, &|| {
            if !*toggles2.lock().unwrap().get(&id2).unwrap_or(&false) {
                kids.kill(pid); // switched off during the live
            }
            stop.load(Ordering::Relaxed)
        });
        if ended.is_none() || ctx.stopped() {
            return;
        }
        if !on() {
            continue;
        }
        if connected.load(Ordering::Relaxed) {
            attempt = 0;
        }
        attempt += 1;
        std::thread::sleep(Duration::from_millis(200));
        let text = tail.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\n");
        let state = after_pusher_exit(classify_exit(&text), attempt);
        ctx.set_dest(&id, state.clone());
        match state {
            DestState::Failed { .. } => return,
            DestState::Retrying { in_secs, .. } => ctx.nap(in_secs, &|| !on()),
            _ => {}
        }
    }
}

/// Free local UDP ports, one per destination id.
fn free_ports(ids: &[String]) -> Vec<(String, u16)> {
    let socks: Vec<_> = ids.iter().filter_map(|_| std::net::UdpSocket::bind("127.0.0.1:0").ok()).collect();
    ids.iter().zip(socks.iter()).filter_map(|(id, s)| Some((id.clone(), s.local_addr().ok()?.port()))).collect()
}

/// The tab's session.
pub struct Live {
    emit: Emit,
    tools: Tools,
    gains: Arc<Mutex<Gains>>,
    run: Mutex<Option<Run>>,
    status: Arc<Mutex<Status>>,
    toggles: Arc<Mutex<HashMap<String, bool>>>,
}

impl Live {
    pub fn new(app: tauri::AppHandle, tools: Tools) -> Self {
        use tauri::Emitter;
        Self::with_emit(tools, Arc::new(move |name, value| {
            let _ = app.emit(name, value);
        }))
    }

    pub fn with_emit(tools: Tools, emit: Emit) -> Self {
        Live { emit, tools, gains: Default::default(), run: Mutex::new(None), status: Default::default(), toggles: Default::default() }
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

    fn begin(&self, c: LiveConfig, preview_only: bool) -> Result<(), String> {
        self.stop();
        let ffmpeg = self.tools.ffmpeg_dir.as_ref().map(|d| d.join("ffmpeg.exe")).filter(|p| p.is_file())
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
        let emit = self.emit.clone();
        let audio = Audio::start(
            c.mic.clone(),
            if preview_only { None } else { Some(Box::new(slot.clone())) },
            self.gains.clone(),
            move |l: Levels| emit("live-levels", serde_json::to_value(l).unwrap()),
        );
        let mut threads = Vec::new();
        let plan = graph::plan(&c, true, None, &ports, preview_only);
        {
            let (ctx, c, ports) = (ctx.clone(), c.clone(), ports.clone());
            threads.push(std::thread::spawn(move || encoder_loop(ctx, c, preview_only, ports, slot)));
        }
        for (id, args) in plan.pushers {
            let (ctx, toggles) = (ctx.clone(), self.toggles.clone());
            threads.push(std::thread::spawn(move || pusher_loop(ctx, id, args, toggles)));
        }
        {
            let ctx = ctx.clone();
            threads.push(std::thread::spawn(move || {
                while !ctx.stopped() {
                    let s = ctx.status.lock().unwrap().clone();
                    (ctx.emit)("live-state", serde_json::to_value(s).unwrap());
                    std::thread::sleep(Duration::from_secs(1));
                }
                let s = ctx.status.lock().unwrap().clone();
                (ctx.emit)("live-state", serde_json::to_value(s).unwrap());
            }));
        }
        *self.run.lock().unwrap() = Some(Run { stop, audio: Some(audio), kids, threads });
        Ok(())
    }

    /// Ends the preview or the live: every ffmpeg is killed.
    pub fn stop(&self) {
        let Some(mut run) = self.run.lock().unwrap().take() else { return };
        run.stop.store(true, Ordering::Relaxed);
        run.kids.kill_all();
        if let Some(a) = run.audio.take() {
            a.stop();
        }
        for t in run.threads.drain(..) {
            let _ = t.join();
        }
        let mut s = self.status.lock().unwrap();
        s.running = false;
        s.preview = false;
        s.dests.clear();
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
        assert_eq!(p.line("bitrate=8950.3kbits/s"), None);
        assert_eq!(p.line("out_time_us=12500000"), None);
        assert_eq!(p.line("progress=continue"), Some((8950, 12)));
        assert_eq!(p.line("bitrate=N/A"), None);
        assert_eq!(p.line("progress=continue"), Some((8950, 12)), "N/A keeps the last value");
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
        let live = Live::with_emit(tools, Arc::new(move |name: &str, v: serde_json::Value| {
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
        live.start(c).unwrap();
        std::thread::sleep(Duration::from_secs(10));
        println!("state while live: {}", last_state.lock().unwrap());
        live.stop();
        let out = dir.join("out.flv");
        let probe = Command::new(bin.join("ffprobe.exe")).args(["-v", "error", "-show_entries", "format=duration:stream=codec_name,width,height", "-of", "csv=p=0"]).arg(&out).output().unwrap();
        println!("previews in 4 s: {previews}; events: {:?}\nfile: {}", seen.lock().unwrap(), String::from_utf8_lossy(&probe.stdout));
        assert!(previews >= 20, "preview about 10 per second");
        assert!(out.is_file());
        let _ = std::fs::remove_dir_all(dir);
    }
}
