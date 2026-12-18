// ซับสด: the microphone is cut into short pieces at pauses, each piece is transcribed by a
// whisper-server that keeps the Thai model loaded, and the newest words are shown as one or two
// lines on the live picture (drawn by libass, sent to the encoder as video frames over localhost).
// The whole live is also kept as an .srt.

/// whisper wants 16 kHz mono
pub const RATE: usize = 16_000;
/// a piece is sent at the latest after this long, even mid-sentence
pub const MAX_PIECE: f64 = 4.0;
/// a pause this long ends a piece early (when it already has this much speech)
pub const PAUSE: f64 = 0.35;
pub const MIN_PIECE: f64 = 1.2;
/// the lines are cleared after this long without new words
pub const CLEAR_AFTER: f64 = 3.0;

/// 48 kHz interleaved stereo f32 -> 16 kHz mono i16 (average of each 3-frame group: a simple
/// low-pass, enough for speech).
pub fn downmix(stereo48: &[f32]) -> Vec<i16> {
    stereo48
        .chunks_exact(6)
        .map(|g| {
            let v = (g[0] + g[1] + g[2] + g[3] + g[4] + g[5]) / 6.0;
            (v.clamp(-1.0, 1.0) * 32767.0).round() as i16
        })
        .collect()
}

/// A piece of sound ready to transcribe; `at` = seconds since the live started.
#[derive(Debug, Clone, PartialEq)]
pub struct Piece {
    pub at: f64,
    pub samples: Vec<i16>,
}

/// Collects 16 kHz sound and cuts it into pieces at pauses (or at MAX_PIECE).
#[derive(Default)]
pub struct Chunker {
    buf: Vec<i16>,
    start: usize,
    /// samples since the last loud moment
    quiet: usize,
    heard: bool,
}

impl Chunker {
    pub fn push(&mut self, s: &[i16]) -> Vec<Piece> {
        const FRAME: usize = RATE / 50; // 20 ms
        const LOUD: i16 = 600; // about -35 dBFS
        let mut out = Vec::new();
        for f in s.chunks(FRAME) {
            let loud = f.iter().any(|v| v.unsigned_abs() > LOUD as u16);
            if !self.heard {
                // waiting for speech: keep only the last 200 ms before it
                self.start += f.len();
                if loud {
                    self.heard = true;
                    self.quiet = 0;
                    self.start -= f.len();
                    self.buf.extend_from_slice(f);
                }
                continue;
            }
            self.buf.extend_from_slice(f);
            self.quiet = if loud { 0 } else { self.quiet + f.len() };
            let len = self.buf.len() as f64 / RATE as f64;
            let paused = self.quiet as f64 / RATE as f64 >= PAUSE && len >= MIN_PIECE;
            let full = len >= MAX_PIECE;
            if paused || full {
                let take = if full { (MAX_PIECE * RATE as f64) as usize } else { self.buf.len() };
                let rest = self.buf.split_off(take);
                out.push(Piece { at: self.start as f64 / RATE as f64, samples: std::mem::replace(&mut self.buf, rest) });
                self.start += take;
                if paused {
                    self.heard = false;
                    self.start += self.buf.len();
                    self.buf.clear();
                }
            }
        }
        out
    }
}

/// Text Whisper is known to make up from silence or noise.
pub fn made_up(text: &str) -> bool {
    let t = text.trim();
    if !t.chars().any(char::is_alphanumeric) {
        return true;
    }
    if t.starts_with('[') || t.starts_with('(') {
        return true; // [เพลง], (เสียงหัวเราะ)
    }
    const KNOWN: [&str; 6] = ["ขอบคุณที่รับชม", "ฝากกดไลค์", "กดติดตาม", "ซับไตเติ้ลโดย", "subtitles by", "thank you for watching"];
    let low = t.to_lowercase();
    KNOWN.iter().any(|k| low.contains(k))
}

fn is_mark(c: char) -> bool {
    matches!(c, '\u{0E31}' | '\u{0E34}'..='\u{0E3A}' | '\u{0E47}'..='\u{0E4E}')
}

/// Whisper sometimes loops ("เกิดขึ้นในชีวิตที่เกิดขึ้นในชีวิตที่…"): keep the first time only.
pub fn unloop(text: &str) -> String {
    let c: Vec<char> = text.trim().chars().collect();
    let n = c.len();
    // the earliest place where a piece of 4+ letters comes three times in a row
    for i in 0..n {
        for l in 4..=(n - i) / 3 {
            if c[i..i + l] == c[i + l..i + 2 * l] && c[i..i + l] == c[i + 2 * l..i + 3 * l] {
                return c[..i + l].iter().collect::<String>().trim().to_string();
            }
        }
    }
    c.iter().collect()
}

/// 16 kHz mono 16-bit WAV file bytes for the server.
pub fn wav_bytes(s: &[i16]) -> Vec<u8> {
    let data = (s.len() * 2) as u32;
    let mut w = Vec::with_capacity(44 + s.len() * 2);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes()); // PCM
    w.extend_from_slice(&1u16.to_le_bytes()); // mono
    w.extend_from_slice(&(RATE as u32).to_le_bytes());
    w.extend_from_slice(&(RATE as u32 * 2).to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data.to_le_bytes());
    w.extend(s.iter().flat_map(|v| v.to_le_bytes()));
    w
}

/// Width of Thai text as it looks: marks above / below a letter take no room.
pub fn visual_len(s: &str) -> usize {
    s.chars().filter(|c| !is_mark(*c)).count()
}

/// The lines on screen.
pub struct Captions {
    pub width: usize,
    pub max_lines: usize,
    lines: Vec<String>,
    last: f64,
}

impl Captions {
    pub fn new(width: usize, max_lines: usize) -> Self {
        Captions { width, max_lines, lines: Vec::new(), last: 0.0 }
    }
    /// New words heard at `now`.
    pub fn add(&mut self, text: &str, now: f64) {
        self.last = self.last.max(now);
        for word in text.split_whitespace() {
            for part in self.fit(word) {
                let joined = match self.lines.last() {
                    Some(l) if !l.is_empty() && visual_len(l) + 1 + visual_len(&part) <= self.width => Some(format!("{l} {part}")),
                    _ => None,
                };
                match joined {
                    Some(j) => *self.lines.last_mut().unwrap() = j,
                    None => self.lines.push(part),
                }
            }
        }
        let extra = self.lines.len().saturating_sub(self.max_lines);
        self.lines.drain(..extra);
    }

    /// A word cut into pieces no wider than the box, never starting a piece with a mark.
    fn fit(&self, word: &str) -> Vec<String> {
        let mut out = vec![String::new()];
        for c in word.chars() {
            let cur = out.last_mut().unwrap();
            if !is_mark(c) && visual_len(cur) >= self.width.max(1) {
                out.push(String::new());
            }
            out.last_mut().unwrap().push(c);
        }
        out
    }

    /// Clears the lines after CLEAR_AFTER without words; true when the text changed.
    pub fn tick(&mut self, now: f64) -> bool {
        if !self.lines.is_empty() && now - self.last >= CLEAR_AFTER {
            self.lines.clear();
            return true;
        }
        false
    }
    pub fn text(&self) -> String {
        self.lines.join("\n")
    }
    /// The speaker's voice was heard at `now`: the lines stay while they keep talking.
    pub fn heard(&mut self, now: f64) {
        self.last = self.last.max(now);
    }
    pub fn clear(&mut self) {
        self.lines.clear();
    }
}

/// How the subtitle looks (from the layer).
#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    pub font: String,
    /// letter size in pixels
    pub px: u32,
    pub color: String,
    pub outline: String,
    /// outline as % of the letter size
    pub border: f32,
    pub box_color: String,
    /// 0 = no box
    pub box_opacity: f32,
}

/// The lines as ASS on a w x h transparent picture: centred at the bottom, an optional box behind.
pub fn caption_ass(text: &str, look: &Look, w: u32, h: u32) -> String {
    use super::text::ass_color;
    let ol = (look.px as f32 * look.border / 100.0).round() as u32;
    let (fill, edge) = (ass_color(&look.color), ass_color(&look.outline));
    // BorderStyle 4 (libass): the outline stays and a box is drawn behind in BackColour
    let (style, back) = if look.box_opacity > 0.0 {
        let a = ((1.0 - look.box_opacity.clamp(0.0, 1.0)) * 255.0).round() as u8;
        (4, format!("&H{a:02X}{}", &ass_color(&look.box_color)[4..]))
    } else {
        (1, "&H80000000".to_string())
    };
    let body = text.replace('\\', "＼").replace('{', "(").replace('}', ")").replace('\n', "\\N");
    let mut lines = vec![
        "[Script Info]".to_string(),
        "ScriptType: v4.00+".into(),
        format!("PlayResX: {w}"),
        format!("PlayResY: {h}"),
        "WrapStyle: 2".into(),
        "ScaledBorderAndShadow: yes".into(),
        String::new(),
        "[V4+ Styles]".into(),
        "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding".into(),
        format!("Style: S,{},{},{fill},{fill},{edge},{back},-1,0,0,0,100,100,0,0,{style},{ol},0,2,0,0,{},1", look.font, look.px, (h / 20).max(2)),
        String::new(),
        "[Events]".into(),
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text".into(),
    ];
    if !text.trim().is_empty() {
        lines.push(format!("Dialogue: 0,0:00:00.00,9:00:00.00,S,,0,0,0,,{body}"));
    }
    lines.join("\r\n") + "\r\n"
}

/// One subtitle of the whole live.
#[derive(Debug, Clone, PartialEq)]
pub struct Cue {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

fn stamp(s: f64) -> String {
    let ms = (s.max(0.0) * 1000.0).round() as u64;
    format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

pub fn srt(cues: &[Cue]) -> String {
    cues.iter()
        .enumerate()
        .map(|(i, c)| format!("{}\n{} --> {}\n{}\n", i + 1, stamp(c.start), stamp(c.end), c.text))
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------- the running engine ----------
use super::session::Kids;
use serde::Serialize;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What the tab shows about the live subtitles.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SubStatus {
    pub on: bool,
    /// the transcriber is loaded and answering
    pub ready: bool,
    /// seconds from the words being spoken to them showing
    pub lag: f32,
    pub gpu: bool,
    pub note: Option<String>,
}

/// The layer's look and box now: (look, width px, height px, lines). None = no live-subtitle
/// layer on air (frames are then see-through).
pub type LookNow = Arc<dyn Fn() -> Option<(Look, u32, u32, usize)> + Send + Sync>;

pub struct Setup {
    pub server: PathBuf,
    pub model: PathBuf,
    /// names and words to spell right
    pub words: String,
    pub ffmpeg: PathBuf,
    pub fonts: Arc<Vec<(String, Vec<u8>)>>,
    pub look: LookNow,
    /// where text pictures are drawn
    pub work: PathBuf,
}

struct Shared {
    on: AtomicBool,
    stop: AtomicBool,
    /// the server process ended
    dead: AtomicBool,
    captions: Mutex<Captions>,
    status: Mutex<SubStatus>,
    cues: Mutex<Vec<Cue>>,
    /// when the first sound arrived: piece times count from here
    first: Mutex<Option<Instant>>,
}

pub struct Engine {
    shared: Arc<Shared>,
    port: u16,
    threads: Vec<std::thread::JoinHandle<()>>,
    /// the server, closed first on stop (its log thread ends only with it)
    kids: Arc<Kids>,
    server_pid: u32,
}

/// The multipart form whisper-server takes: the sound plus its settings.
fn form(wav: &[u8], prompt: &str) -> (String, Vec<u8>) {
    let b = "----bkLiveSub7d93";
    let mut body = Vec::new();
    let field = |body: &mut Vec<u8>, name: &str, value: &str| {
        body.extend_from_slice(format!("--{b}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes());
    };
    body.extend_from_slice(format!("--{b}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"p.wav\"\r\nContent-Type: audio/wav\r\n\r\n").as_bytes());
    body.extend_from_slice(wav);
    body.extend_from_slice(b"\r\n");
    field(&mut body, "response_format", "json");
    // no retries at higher temperature: they are slow and mostly loop on noise
    field(&mut body, "temperature", "0");
    field(&mut body, "temperature_inc", "0");
    if !prompt.trim().is_empty() {
        field(&mut body, "prompt", prompt.trim());
    }
    body.extend_from_slice(format!("--{b}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={b}"), body)
}

fn transcribe(port: u16, s: &[i16], prompt: &str) -> Result<String, String> {
    let (ctype, body) = form(&wav_bytes(s), prompt);
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(30)).build();
    let r = agent.post(&format!("http://127.0.0.1:{port}/inference")).set("Content-Type", &ctype).send_bytes(&body).map_err(|e| e.to_string())?;
    let v: serde_json::Value = r.into_json().map_err(|e| e.to_string())?;
    Ok(v["text"].as_str().unwrap_or("").to_string())
}

/// Letters that fit across the box at this letter size (Kanit / Prompt are about 0.6 em wide).
pub fn letters_across(w: u32, px: u32) -> usize {
    ((w as f32 / (px.max(1) as f32 * 0.6)).floor() as usize).max(4)
}

impl Engine {
    /// Starts the transcriber and the picture feed. `tap` = the microphone ticks (48 kHz stereo).
    pub fn start(setup: Setup, tap: Receiver<Vec<f32>>, kids: Arc<Kids>, on: bool) -> Result<Engine, String> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let server_port = std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map_err(|e| e.to_string())?.port();
        let shared = Arc::new(Shared {
            on: AtomicBool::new(on),
            stop: AtomicBool::new(false),
            dead: AtomicBool::new(false),
            captions: Mutex::new(Captions::new(40, 2)),
            status: Mutex::new(SubStatus { on, ..Default::default() }),
            cues: Mutex::new(Vec::new()),
            first: Mutex::new(None),
        });
        let mut c = std::process::Command::new(&setup.server);
        c.arg("-m").arg(&setup.model).args(["-l", "th", "-bs", "1", "-nt", "--host", "127.0.0.1", "--port", &server_port.to_string()]);
        c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
        let mut child = kids.start(&mut c).map_err(|e| format!("เปิดตัวถอดเสียงไม่ได้: {e}"))?;
        let err = child.stderr.take();
        let server_pid = child.id();
        kids.adopt(child);
        let mut threads = Vec::new();
        // the server's log: is it on the graphics card?
        if let Some(err) = err {
            let sh = shared.clone();
            threads.push(std::thread::spawn(move || {
                use std::io::BufRead;
                let mut last = String::new();
                for line in std::io::BufReader::new(err).lines().map_while(Result::ok) {
                    if line.contains("using Vulkan") {
                        sh.status.lock().unwrap().gpu = true;
                    }
                    if !line.trim().is_empty() {
                        last = line.trim().to_string();
                    }
                }
                // the log ends when the server does
                sh.dead.store(true, Ordering::Relaxed);
                if !sh.stop.load(Ordering::Relaxed) {
                    let mut st = sh.status.lock().unwrap();
                    st.ready = false;
                    st.note = Some(format!("ตัวถอดเสียงหยุดทำงาน — ซับสดใช้ไม่ได้รอบนี้ ({last})"));
                }
            }));
        }
        let t0 = Instant::now();
        let (ptx, prx) = std::sync::mpsc::channel::<Piece>();
        // sound -> pieces
        {
            let sh = shared.clone();
            threads.push(std::thread::spawn(move || {
                let mut ch = Chunker::default();
                // samples (16 kHz) since the engine started, and where the current chunker began
                let (mut heard, mut origin) = (0usize, 0usize);
                while !sh.stop.load(Ordering::Relaxed) {
                    let Ok(block) = tap.recv_timeout(Duration::from_millis(200)) else { continue };
                    sh.first.lock().unwrap().get_or_insert_with(Instant::now);
                    let m = downmix(&block);
                    heard += m.len();
                    if !sh.on.load(Ordering::Relaxed) {
                        ch = Chunker::default();
                        origin = heard;
                        continue;
                    }
                    if m.iter().any(|v| v.unsigned_abs() > 600) {
                        let now = sh.first.lock().unwrap().map(|f| f.elapsed().as_secs_f64()).unwrap_or(0.0);
                        sh.captions.lock().unwrap().heard(now);
                    }
                    for mut p in ch.push(&m) {
                        p.at += origin as f64 / RATE as f64; // seconds since the engine started
                        let _ = ptx.send(p);
                    }
                }
            }));
        }
        // pieces -> text -> lines
        {
            let (sh, words) = (shared.clone(), setup.words.clone());
            threads.push(std::thread::spawn(move || {
                // wait for the server to load the model (up to 2 minutes), then warm it up
                let up = Instant::now();
                while std::net::TcpStream::connect(("127.0.0.1", server_port)).is_err() {
                    if sh.stop.load(Ordering::Relaxed) || sh.dead.load(Ordering::Relaxed) {
                        return;
                    }
                    if up.elapsed() > Duration::from_secs(120) {
                        sh.status.lock().unwrap().note = Some("ตัวถอดเสียงไม่ตอบ — ซับสดใช้ไม่ได้รอบนี้".into());
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(300));
                }
                let _ = transcribe(server_port, &vec![0i16; RATE], "");
                // on the processor the big model is far too slow for live words: say so instead
                if !sh.status.lock().unwrap().gpu {
                    sh.status.lock().unwrap().note = Some("ไม่พบการ์ดจอที่รองรับ Vulkan — ซับสดบน CPU ช้าเกินไปจึงไม่ทำงาน (อัปเดตไดรเวอร์การ์ดจอแล้วลองใหม่)".into());
                    return;
                }
                sh.status.lock().unwrap().ready = true;
                let (mut last, mut failed) = (String::new(), 0u32);
                while !sh.stop.load(Ordering::Relaxed) {
                    let Ok(mut p) = prx.recv_timeout(Duration::from_millis(200)) else { continue };
                    // fallen behind: keep only the newest piece, the words would be stale anyway
                    let mut skipped = false;
                    while let Ok(newer) = prx.try_recv() {
                        p = newer;
                        skipped = true;
                    }
                    let prompt = format!("{words} {last}");
                    let text = match transcribe(server_port, &p.samples, &prompt) {
                        Ok(t) => {
                            failed = 0;
                            t
                        }
                        Err(_) => {
                            failed += 1;
                            if failed >= 3 {
                                sh.status.lock().unwrap().note = Some("ตัวถอดเสียงไม่ตอบ — ซับสดหยุดชั่วคราว".into());
                            }
                            continue;
                        }
                    };
                    let text = unloop(&text);
                    let len = p.samples.len() as f64 / RATE as f64;
                    let now = sh.first.lock().unwrap().map(|f| f.elapsed().as_secs_f64()).unwrap_or(0.0);
                    {
                        let mut st = sh.status.lock().unwrap();
                        st.lag = (now - (p.at + len / 2.0)).max(0.0) as f32;
                        st.note = skipped.then(|| "ถอดเสียงไม่ทัน ข้ามบางช่วง".to_string());
                    }
                    if made_up(&text) || !sh.on.load(Ordering::Relaxed) {
                        continue;
                    }
                    sh.captions.lock().unwrap().add(&text, now);
                    sh.cues.lock().unwrap().push(Cue { start: p.at, end: p.at + len, text: text.clone() });
                    last = text.chars().rev().take(60).collect::<Vec<_>>().into_iter().rev().collect();
                }
            }));
        }
        // lines -> pictures -> the encoder (10 a second over localhost)
        {
            let sh = shared.clone();
            listener.set_nonblocking(true).map_err(|e| e.to_string())?;
            let setup = Arc::new(setup);
            threads.push(std::thread::spawn(move || feed(listener, sh, setup, t0)));
        }
        Ok(Engine { shared, port, threads, kids, server_pid })
    }

    /// The local port the encoder reads the subtitle picture from.
    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn set_on(&self, on: bool) {
        self.shared.on.store(on, Ordering::Relaxed);
        self.shared.status.lock().unwrap().on = on;
        if !on {
            self.shared.captions.lock().unwrap().clear();
        }
    }

    pub fn status(&self) -> SubStatus {
        self.shared.status.lock().unwrap().clone()
    }

    /// The subtitles heard so far, cleared (a new live starts its own .srt).
    pub fn take_cues(&self) -> Vec<Cue> {
        std::mem::take(&mut *self.shared.cues.lock().unwrap())
    }

    #[cfg(test)]
    pub fn server_pid(&self) -> u32 {
        self.server_pid
    }

    /// Stops; returns the whole live's subtitles.
    pub fn stop(self) -> Vec<Cue> {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.kids.kill(self.server_pid);
        for t in self.threads {
            let _ = t.join();
        }
        std::mem::take(&mut *self.shared.cues.lock().unwrap())
    }
}

/// Runs the transcriber once after its files are downloaded: the graphics card prepares its
/// programs on first use (about 15 s, measured), which must not happen during a live.
pub fn warm_up(pack: &std::path::Path) -> Result<(), String> {
    let kids = Kids::default();
    let port = std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map_err(|e| e.to_string())?.port();
    let mut c = std::process::Command::new(pack.join(crate::subtitle::SERVER.0));
    c.arg("-m").arg(pack.join(crate::subtitle::MODEL.0)).args(["-l", "th", "-bs", "1", "-nt", "--host", "127.0.0.1", "--port", &port.to_string()]);
    c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    kids.spawn(&mut c).map_err(|e| format!("เปิดตัวถอดเสียงไม่ได้: {e}"))?;
    let up = Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        if up.elapsed() > Duration::from_secs(180) {
            return Err("ตัวถอดเสียงไม่ตอบ".into());
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    for _ in 0..2 {
        transcribe(port, &vec![0i16; RATE], "")?;
    }
    Ok(()) // `kids` dropped: the server is closed
}

/// What the picture should show, and what it shows: (text, look, w, h) and the drawn frame.
type Key = (String, Look, u32, u32);

/// Serves the subtitle picture to whichever encoder connects (a restarted encoder connects again).
/// Drawing happens on its own thread, so the pictures keep coming 10 a second while libass works,
/// and a write that cannot go through for a second gives up, so stopping never waits on the encoder.
fn feed(listener: std::net::TcpListener, sh: Arc<Shared>, setup: Arc<Setup>, t0: Instant) {
    let want: Arc<Mutex<Option<Key>>> = Default::default();
    let drawn: Arc<Mutex<Option<(Key, Arc<Vec<u8>>)>>> = Default::default();
    let painter = {
        let (sh, setup, want, drawn) = (sh.clone(), setup.clone(), want.clone(), drawn.clone());
        std::thread::spawn(move || {
            while !sh.stop.load(Ordering::Relaxed) {
                let w = want.lock().unwrap().clone();
                let done = drawn.lock().unwrap().as_ref().map(|(k, _)| k.clone());
                match w {
                    Some(k) if Some(&k) != done.as_ref() => {
                        let (text, look, w, h) = &k;
                        let frame = if text.is_empty() {
                            vec![0u8; (*w * *h * 4) as usize]
                        } else {
                            draw(&setup, text, look, *w, *h).unwrap_or_else(|_| vec![0u8; (*w * *h * 4) as usize])
                        };
                        *drawn.lock().unwrap() = Some((k, Arc::new(frame)));
                    }
                    _ => std::thread::sleep(Duration::from_millis(30)),
                }
            }
        })
    };
    while !sh.stop.load(Ordering::Relaxed) {
        let mut conn = match listener.accept() {
            Ok((s, _)) => s,
            Err(_) => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        let _ = conn.set_nonblocking(false);
        let _ = conn.set_nodelay(true);
        let _ = conn.set_write_timeout(Some(Duration::from_secs(1)));
        // the box size this encoder was started with: every frame must have exactly this size
        let Some((_, w, h, _)) = (setup.look)() else { continue };
        let blank = Arc::new(vec![0u8; (w * h * 4) as usize]);
        let (mut tick, start) = (0u64, Instant::now());
        while !sh.stop.load(Ordering::Relaxed) {
            let due = start + Duration::from_millis(100 * (tick + 1));
            if let Some(d) = due.checked_duration_since(Instant::now()) {
                std::thread::sleep(d);
            }
            tick += 1;
            let (look, lines) = match (setup.look)() {
                Some((l, _, _, n)) => (l, n),
                None => (Look { font: "Kanit".into(), px: 40, color: "#ffffff".into(), outline: "#000000".into(), border: 8.0, box_color: "#000000".into(), box_opacity: 0.0 }, 2),
            };
            let text = {
                let mut c = sh.captions.lock().unwrap();
                c.width = letters_across(w, look.px);
                c.max_lines = lines.max(1);
                let now = sh.first.lock().unwrap().map(|f| f.elapsed().as_secs_f64()).unwrap_or(t0.elapsed().as_secs_f64());
                c.tick(now);
                if sh.on.load(Ordering::Relaxed) { c.text() } else { String::new() }
            };
            *want.lock().unwrap() = Some((text, look, w, h));
            // the newest drawn picture of this size (until a new one is drawn, the last one stays)
            let frame = match drawn.lock().unwrap().as_ref() {
                Some(((_, _, fw, fh), f)) if *fw == w && *fh == h => f.clone(),
                _ => blank.clone(),
            };
            if conn.write_all(&frame).is_err() {
                break; // the encoder ended, restarted, or stopped reading: wait for the next one
            }
        }
    }
    let _ = painter.join();
}

/// The lines drawn by libass into a w x h RGBA picture.
fn draw(setup: &Setup, text: &str, look: &Look, w: u32, h: u32) -> Result<Vec<u8>, String> {
    let out = setup.work.join("livesub.png");
    super::text::render(&setup.ffmpeg, &setup.fonts, &caption_ass(text, look, w, h), w, h, &out)?;
    let img = image::open(&out).map_err(|e| e.to_string())?.to_rgba8();
    if img.width() != w || img.height() != h {
        return Err("ขนาดภาพซับไม่ตรง".into());
    }
    Ok(img.into_raw())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_48k_becomes_mono_16k() {
        // 6 stereo frames: L=0.5 R=0.1 -> mono 0.3, 3 frames -> 1 sample
        let s: Vec<f32> = (0..6).flat_map(|_| [0.5f32, 0.1]).collect();
        let m = downmix(&s);
        assert_eq!(m.len(), 2);
        assert!((m[0] as f32 / 32767.0 - 0.3).abs() < 0.001, "{m:?}");
        assert_eq!(downmix(&[1.5, 1.5, 1.5, 1.5, 1.5, 1.5]), vec![32767], "clipped");
    }

    fn tone(secs: f64) -> Vec<i16> {
        (0..(secs * RATE as f64) as usize).map(|i| ((i as f64 * 0.3).sin() * 8000.0) as i16).collect()
    }
    fn hush(secs: f64) -> Vec<i16> {
        vec![0; (secs * RATE as f64) as usize]
    }

    #[test]
    fn pieces_end_at_a_pause() {
        let mut c = Chunker::default();
        let mut got = c.push(&hush(1.0));
        assert!(got.is_empty(), "silence alone is not sent");
        got.extend(c.push(&tone(2.0)));
        assert!(got.is_empty(), "still talking");
        got.extend(c.push(&hush(0.5)));
        assert_eq!(got.len(), 1);
        let secs = got[0].samples.len() as f64 / RATE as f64;
        assert!((2.0..2.6).contains(&secs), "the speech and its pause: {secs}");
        assert!((got[0].at - 1.0).abs() < 0.1, "starts where the speech started: {}", got[0].at);
    }

    #[test]
    fn long_speech_is_cut_at_the_limit() {
        let mut c = Chunker::default();
        let got = c.push(&tone(9.0));
        assert_eq!(got.len(), 2, "two full pieces, the rest waits");
        assert!(got.iter().all(|p| (p.samples.len() as f64 / RATE as f64 - MAX_PIECE).abs() < 0.01));
        assert!((got[1].at - MAX_PIECE).abs() < 0.01);
    }

    #[test]
    fn made_up_text_is_dropped() {
        assert!(made_up("ขอบคุณที่รับชม"));
        assert!(made_up(" ขอบคุณที่รับชมครับ "));
        assert!(made_up("[เพลง]"));
        assert!(made_up("..."));
        assert!(made_up(""));
        assert!(!made_up("วันนี้อากาศดีมาก"));
    }

    #[test]
    fn loops_are_cut_to_the_first_time() {
        let looped = "เกิดขึ้นในชีวิตที่เกิดขึ้นในชีวิตที่เกิดขึ้นในชีวิตที่เกิดขึ้นในชีวิตท";
        assert_eq!(unloop(looped), "เกิดขึ้นในชีวิตที่");
        assert_eq!(unloop("ครับ ครับ ครับ ครับ"), "ครับ");
        assert_eq!(unloop("  วันนี้อากาศดีมาก \n"), "วันนี้อากาศดีมาก", "normal text is only trimmed");
        assert_eq!(unloop("ดีดีดี"), "ดีดีดี", "very short repeats are real words");
    }

    #[test]
    fn wav_has_a_16k_mono_header() {
        let w = wav_bytes(&[1, -1, 300]);
        assert_eq!(w.len(), 44 + 6);
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(&w[8..16], b"WAVEfmt ");
        assert_eq!(u32::from_le_bytes([w[24], w[25], w[26], w[27]]), 16000);
        assert_eq!(u16::from_le_bytes([w[22], w[23]]), 1);
        assert_eq!(&w[44..], &[1, 0, 0xFF, 0xFF, 0x2C, 0x01]);
    }

    #[test]
    fn thai_width_skips_marks() {
        assert_eq!(visual_len("ที่นี่"), 2);
        assert_eq!(visual_len("สวัสดี"), 4);
        assert_eq!(visual_len("abc"), 3);
    }

    #[test]
    fn lines_fill_scroll_and_clear() {
        let mut c = Captions::new(14, 2);
        c.add("สวัสดีครับ", 1.0);
        assert_eq!(c.text(), "สวัสดีครับ");
        c.add("วันนี้อากาศดี", 2.0);
        assert_eq!(c.text(), "สวัสดีครับ\nวันนี้อากาศดี", "too wide for one line: a second line");
        c.add("มาก", 3.0);
        assert_eq!(c.text(), "สวัสดีครับ\nวันนี้อากาศดี มาก", "fits after the last line");
        c.add("เลยครับทุกคน", 4.0);
        assert_eq!(c.text(), "วันนี้อากาศดี มาก\nเลยครับทุกคน", "the oldest line scrolls away");
        assert!(!c.tick(6.0));
        assert!(c.tick(7.5), "3 s without words");
        assert_eq!(c.text(), "");
    }

    #[test]
    fn lines_stay_while_the_speaker_keeps_talking() {
        // continuous speech: the next words come ~4 s later, but the voice never stopped
        let mut c = Captions::new(30, 2);
        c.add("สวัสดีครับ", 1.0);
        for s in [2.0, 3.0, 4.0] {
            c.heard(s);
        }
        assert!(!c.tick(5.5), "still talking 1.5 s ago");
        assert_eq!(c.text(), "สวัสดีครับ");
        assert!(c.tick(7.1), "3 s of real silence");
    }

    #[test]
    fn a_word_wider_than_the_box_is_broken_between_letters() {
        let mut c = Captions::new(6, 2);
        c.add("ประเทศไทยสวย", 1.0);
        assert!(c.text().contains('\n'), "broken into lines: {}", c.text());
        assert!("ประเทศไทยสวย".ends_with(&c.text().replace('\n', "")), "the newest letters are kept: {}", c.text());
        for l in c.text().lines() {
            assert!(visual_len(l) <= 6, "{l}");
            assert!(!l.starts_with(|ch: char| ('\u{0E31}'..='\u{0E3A}').contains(&ch) || ('\u{0E47}'..='\u{0E4E}').contains(&ch)), "no line starts with a mark: {l}");
        }
    }

    fn look(box_opacity: f32) -> Look {
        Look { font: "Kanit".into(), px: 60, color: "#ffffff".into(), outline: "#000000".into(), border: 10.0, box_color: "#000000".into(), box_opacity }
    }

    #[test]
    fn caption_sits_at_the_bottom_with_an_optional_box() {
        let a = caption_ass("สวัสดี {ทุกคน}\nบรรทัดสอง", &look(0.0), 1600, 200);
        assert!(a.contains("PlayResX: 1600\r\nPlayResY: 200"), "{a}");
        assert!(a.contains(",1,6,0,2,"), "outline 6 px, no box, bottom centre: {a}");
        assert!(a.trim_end().ends_with(",สวัสดี (ทุกคน)\\Nบรรทัดสอง"), "{a}");
        let b = caption_ass("x", &look(0.5), 1600, 200);
        // libass BorderStyle 4: outline kept, box drawn in BackColour (alpha 0x80 = half see-through)
        assert!(b.contains(",&H80000000,-1,0,0,0,100,100,0,0,4,"), "{b}");
        assert_eq!(caption_ass("", &look(0.5), 1600, 200).matches("Dialogue").count(), 0, "nothing to draw");
    }

    fn test_shared() -> Arc<Shared> {
        Arc::new(Shared {
            on: AtomicBool::new(true),
            stop: AtomicBool::new(false),
            dead: AtomicBool::new(false),
            captions: Mutex::new(Captions::new(30, 2)),
            status: Mutex::new(SubStatus::default()),
            cues: Mutex::new(Vec::new()),
            first: Mutex::new(None),
        })
    }

    #[test]
    fn the_feed_stops_even_when_the_encoder_stops_reading() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let sh = test_shared();
        let setup = Setup {
            server: "x".into(), model: "x".into(), words: String::new(), ffmpeg: "x".into(),
            fonts: Arc::new(Vec::new()), work: std::env::temp_dir(),
            look: Arc::new(|| Some((Look { font: "Kanit".into(), px: 60, color: "#fff".into(), outline: "#000".into(), border: 9.0, box_color: "#000".into(), box_opacity: 0.0 }, 1600, 200, 2))),
        };
        let (sh2, t0) = (sh.clone(), Instant::now());
        let th = std::thread::spawn(move || feed(listener, sh2, Arc::new(setup), t0));
        // a reader that connects and then never reads: the socket fills up
        let _stuck = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        std::thread::sleep(Duration::from_secs(3));
        let asked = Instant::now();
        sh.stop.store(true, Ordering::Relaxed);
        th.join().unwrap();
        assert!(asked.elapsed() < Duration::from_secs(3), "stopped in {:?}", asked.elapsed());
    }

    #[test]
    fn srt_has_numbered_cues_with_times() {
        let s = srt(&[Cue { start: 1.5, end: 3.25, text: "สวัสดี".into() }, Cue { start: 3661.0, end: 3662.0, text: "บาย".into() }]);
        assert_eq!(s, "1\n00:00:01,500 --> 00:00:03,250\nสวัสดี\n\n2\n01:01:01,000 --> 01:01:02,000\nบาย\n");
    }
}

#[cfg(test)]
mod live_check {
    use super::*;

    /// Draws two lines with stacked Thai marks and a half see-through box; prints the PNG path.
    #[test]
    #[ignore]
    fn live_caption_png() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let fonts: Vec<(String, Vec<u8>)> = crate::burn::FONTS.iter().map(|f| (f.to_string(), std::fs::read(root.join("../ui").join(f)).unwrap())).collect();
        let look = Look { font: "Kanit".into(), px: 64, color: "#ffffff".into(), outline: "#000000".into(), border: 9.0, box_color: "#000000".into(), box_opacity: 0.55 };
        let out = std::env::temp_dir().join(format!("bk-cap-{}", std::process::id())).join("c.png");
        let ass = caption_ass("สวัสดีครับ วันนี้มาที่นี่\nญี่ปุ่น ผู้ใหญ่ ปี่ น้ำ", &look, 1400, 220);
        super::super::text::render(&root.join("bin/ffmpeg.exe"), &fonts, &ass, 1400, 220, &out).unwrap();
        println!("{}", out.display());
    }
}

#[cfg(test)]
mod live_engine {
    use super::*;

    /// The Thai test clip played into the engine as a microphone at real speed, with a reader
    /// taking the subtitle pictures like the encoder does. Needs BK_SERVER (whisper-server-vk.exe),
    /// BK_CLIP (16 kHz mono wav) and the Thai model in the app's models folder. Nothing leaves the PC.
    #[test]
    #[ignore]
    fn live_sub_engine() {
        use std::io::Read;
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let fonts: Vec<(String, Vec<u8>)> = crate::burn::FONTS.iter().map(|f| (f.to_string(), std::fs::read(root.join("../ui").join(f)).unwrap())).collect();
        let work = std::env::temp_dir().join(format!("bk-livesub-{}", std::process::id()));
        std::fs::create_dir_all(&work).unwrap();
        let (w, h) = (1600u32, 200u32);
        let look = Look { font: "Kanit".into(), px: 60, color: "#ffffff".into(), outline: "#000000".into(), border: 9.0, box_color: "#000000".into(), box_opacity: 0.5 };
        let setup = Setup {
            server: std::env::var("BK_SERVER").unwrap().into(),
            model: crate::stems::pack_dir().unwrap().join(crate::subtitle::MODEL.0),
            words: "พรีเมียร์".into(),
            ffmpeg: root.join("bin/ffmpeg.exe"),
            fonts: Arc::new(fonts),
            look: Arc::new(move || Some((look.clone(), w, h, 2))),
            work: work.clone(),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let kids = Arc::new(Kids::default());
        let eng = Engine::start(setup, rx, kids.clone(), true).unwrap();
        // the reader: counts pictures that have something on them
        let port = eng.port();
        let seen = Arc::new(Mutex::new((0u32, 0u32)));
        let s2 = seen.clone();
        let reader = std::thread::spawn(move || {
            let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            let mut f = vec![0u8; (w * h * 4) as usize];
            while c.read_exact(&mut f).is_ok() {
                let mut s = s2.lock().unwrap();
                s.0 += 1;
                if f.iter().any(|&b| b != 0) {
                    s.1 += 1;
                }
            }
        });
        // wait for the model, then play the clip at real speed (10 ms ticks of 48 kHz stereo)
        let t = Instant::now();
        while !eng.status().ready && eng.status().note.is_none() && t.elapsed() < Duration::from_secs(120) {
            std::thread::sleep(Duration::from_millis(200));
        }
        println!("ready after {:.1}s, gpu {}", t.elapsed().as_secs_f32(), eng.status().gpu);
        let clip: Vec<i16> = hound::WavReader::open(std::env::var("BK_CLIP").unwrap()).unwrap().into_samples::<i16>().map(Result::unwrap).collect();
        let start = Instant::now();
        for (i, block) in clip.chunks(160).enumerate() {
            let tick: Vec<f32> = block.iter().flat_map(|&s| { let v = s as f32 / 32768.0; [v, v, v, v, v, v] }).collect();
            let _ = tx.send(tick);
            let due = start + Duration::from_millis(10 * (i as u64 + 1));
            if let Some(d) = due.checked_duration_since(Instant::now()) { std::thread::sleep(d); }
        }
        for _ in 0..60 { let _ = tx.send(vec![0.0; 960]); std::thread::sleep(Duration::from_millis(10)); }
        std::thread::sleep(Duration::from_secs(3));
        let st = eng.status();
        let cues = eng.stop();
        kids.kill_all();
        drop(reader);
        let (frames, with_text) = *seen.lock().unwrap();
        println!("lag {:.1}s note {:?}\nframes {frames}, with text {with_text}\n{}", st.lag, st.note, srt(&cues));
        assert!(cues.len() >= 2, "heard the clip");
        assert!(with_text > 0, "subtitle pictures reached the reader");
        let _ = std::fs::remove_dir_all(work);
    }
}
