// "ซับอัตโนมัติ": turns the speech in a video or audio file into timed text for subtitles.
// whisper.cpp (MIT, our own Vulkan build: tools/whisper/build.ps1) runs Thonburian Whisper
// large-v3 (Apache-2.0, biodatlab) on the graphics card, else on the processor. DTW timing gives
// each piece of text the moment it is spoken, so karaoke colours follow the voice. The page
// joins pieces into words and lines (ui/subs.js). Everything stays on this computer.
use crate::downloader::Tools;
use crate::stems::engine::Device;
use crate::stems::{ensure_files, missing_files, safe_file_name, unique_file, PackFile};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, RwLock};
use tauri::{AppHandle, Emitter, Manager};

/// whisper.cpp v1.9.6 whisper-cli, Vulkan, static runtime (tools/whisper/build.ps1).
const CLI: PackFile = ("whisper-cli-vk.exe", 44_796_928, "8bb19f730a8f740bef224847196a31f9b643acedf23e51894d6ef56251644016");
/// biodatlab/whisper-th-large-v3-combined -> convert-h5-to-ggml.py -> whisper-quantize q5_0.
pub(crate) const MODEL: PackFile = ("ggml-th-large-v3-q5_0.bin", 1_081_140_203, "8c79d51a0d6263c8a297e45ab88f6086dcca24850c7b2d81f3cda5f97fd07aab");
/// The same build's whisper-server: keeps the model loaded for ซับสด (tools/whisper/build.ps1).
pub(crate) const SERVER: PackFile = ("whisper-server-vk.exe", 45_009_408, "6661db95230404efd17f8130fa793294a628d5c0ec539fb609f6bbb9165867d5");
/// A piece of text never lasts longer than this, so a pause after it shows as a gap.
const MAX_PIECE: f64 = 0.5;
/// Whisper writes at most 224 tokens per 30 s window and Thai takes about one token per letter,
/// so a busy window overflows and Whisper skips ahead, dropping speech. The sound goes in as
/// pieces of at most this long, cut at the quietest moment.
const MAX_CHUNK: f64 = 10.0;
const MIN_CHUNK: f64 = 3.0;
const RATE: usize = 16_000;
/// A piece whose loudest moment is below this (dBFS) is silence: Whisper would only make up text.
const SILENT_DB: f64 = -45.0;
/// Windows' "a DLL is missing" exit code: here, vulkan-1.dll (no graphics driver).
const DLL_NOT_FOUND: i32 = 0xC000_0135_u32 as i32;

fn files() -> Vec<PackFile> {
    vec![CLI, MODEL]
}

/// What ซับสด needs: the model and the server.
pub fn live_files() -> Vec<PackFile> {
    vec![MODEL, SERVER]
}

/// Bytes still to download before the first transcription (0 = ready).
pub fn missing_bytes() -> u64 {
    missing_files(&files())
}

/// Audio extracted for transcription; emptied on every start.
pub fn work_root() -> PathBuf {
    std::env::temp_dir().join("BossKung Downloader - ซับ")
}

/// Text spoken from `s` to `e` seconds. `w` may start with a space (Whisper heard a break).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Piece {
    pub s: f64,
    pub e: f64,
    pub w: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Progress {
    pub id: u64,
    /// queued | pack | audio | working | done | error | cancelled
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<Device>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pieces: Option<Vec<Piece>>,
    /// length of the clip in seconds
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn emit(app: &AppHandle, p: Progress) {
    let _ = app.emit("sub-job", p);
}

struct Job {
    id: u64,
    path: String,
    /// names and words to spell right (Whisper's prompt)
    words: String,
}

pub struct SubQueue {
    tx: Mutex<Sender<Job>>,
    next: AtomicU64,
    cancelled: Arc<Mutex<HashSet<u64>>>,
    /// the whisper-cli that is running, so cancel can stop it at once
    running: Arc<Mutex<Option<(u64, Child)>>>,
    app: AppHandle,
}

impl SubQueue {
    /// One worker: one clip at a time (the model fills most of a graphics card).
    pub fn new(app: AppHandle, tools: Arc<RwLock<Tools>>) -> Self {
        let (tx, rx) = channel::<Job>();
        let cancelled = Arc::new(Mutex::new(HashSet::new()));
        let running = Arc::new(Mutex::new(None));
        let (c2, r2, app2) = (cancelled.clone(), running.clone(), app.clone());
        let root = work_root();
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::create_dir_all(&root);
        std::thread::spawn(move || {
            for job in rx {
                let id = job.id;
                if c2.lock().unwrap().contains(&id) {
                    continue;
                }
                let report = |mut p: Progress| {
                    p.id = id;
                    emit(&app2, p)
                };
                let stop = || c2.lock().unwrap().contains(&id);
                let tools = tools.read().unwrap().clone();
                let dir = work_root().join(id.to_string());
                let mut done = run(&job, &tools, &dir, &r2, &report, &stop).unwrap_or_else(|e| Progress { state: "error".into(), error: Some(e), ..Default::default() });
                let _ = std::fs::remove_dir_all(&dir);
                if stop() {
                    done = Progress { state: "cancelled".into(), ..Default::default() };
                }
                done.id = id;
                emit(&app2, done);
            }
        });
        SubQueue { tx: Mutex::new(tx), next: AtomicU64::new(1), cancelled, running, app }
    }

    pub fn start(&self, path: String, words: String) -> u64 {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let _ = self.app.asset_protocol_scope().allow_file(&path);
        emit(&self.app, Progress { id, state: "queued".into(), ..Default::default() });
        let _ = self.tx.lock().unwrap().send(Job { id, path, words });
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

fn hidden(c: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
}

/// The clip's sound as 16 kHz mono 16-bit WAV, what Whisper listens to. Returns its length.
fn extract_audio(tools: &Tools, src: &Path, wav: &Path) -> Result<f64, String> {
    let out = crate::stems::ffmpeg(tools)?
        .args(["-v", "error", "-y", "-i"])
        .arg(src)
        .args(["-vn", "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le"])
        .arg(wav)
        .output()
        .map_err(|e| format!("เปิด FFmpeg ไม่ได้: {e}"))?;
    let len = std::fs::metadata(wav).map(|m| m.len()).unwrap_or(0);
    if !out.status.success() || len <= 44 {
        let why = String::from_utf8_lossy(&out.stderr);
        return Err(if why.contains("does not contain any stream") || why.contains("Output file #0 does not contain") || len <= 44 && out.status.success() {
            "ไฟล์นี้ไม่มีเสียง".into()
        } else {
            format!("อ่านเสียงจากไฟล์นี้ไม่ได้: {}", why.lines().last().unwrap_or("").trim())
        });
    }
    Ok((len - 44) as f64 / 32000.0)
}

fn run(job: &Job, tools: &Tools, dir: &Path, running: &Mutex<Option<(u64, Child)>>, report: &dyn Fn(Progress), stop: &dyn Fn() -> bool) -> Result<Progress, String> {
    let src = Path::new(&job.path);
    if !src.is_file() {
        return Err("ไม่พบไฟล์นี้แล้ว".into());
    }
    if missing_bytes() > 0 {
        report(Progress { state: "pack".into(), pct: Some(0.0), ..Default::default() });
    }
    let pack = ensure_files(files(), &|pct| report(Progress { state: "pack".into(), pct: Some(pct), ..Default::default() }))?;
    if stop() {
        return Ok(Progress::default());
    }
    report(Progress { state: "audio".into(), ..Default::default() });
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let wav = dir.join("audio.wav");
    let duration = extract_audio(tools, src, &wav)?;
    if stop() {
        return Ok(Progress::default());
    }
    report(Progress { state: "working".into(), pct: Some(0.0), duration: Some(duration), ..Default::default() });

    let samples = read_wav(&wav)?;
    let chunks: Vec<(usize, usize)> = chunks(&samples).into_iter().filter(|&(a, b)| !silent(&samples[a..b])).collect();
    if chunks.is_empty() {
        return Ok(Progress { state: "done".into(), pct: Some(100.0), duration: Some(duration), pieces: Some(Vec::new()), ..Default::default() });
    }
    let spec = hound::WavSpec { channels: 1, sample_rate: RATE as u32, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut c = Command::new(pack.join(CLI.0));
    c.current_dir(dir).arg("-m").arg(pack.join(MODEL.0));
    for (i, &(a, b)) in chunks.iter().enumerate() {
        let name = format!("c{i:04}.wav");
        let mut w = hound::WavWriter::create(dir.join(&name), spec).map_err(|e| e.to_string())?;
        for &s in &samples[a..b] {
            w.write_sample(s).map_err(|e| e.to_string())?;
        }
        w.finalize().map_err(|e| e.to_string())?;
        // short names: hours of sound are hundreds of pieces on one command line
        c.arg("-f").arg(name);
    }
    drop(samples);
    let _ = std::fs::remove_file(&wav);
    // greedy decoding gave the same text as beam 5 on test clips, faster; DTW needs flash
    // attention off; each piece's result goes to c0000.wav.json…
    c.args(["-l", "th", "-bs", "1", "-dtw", "large.v3", "-nfa", "-ojf", "-nt"]);
    if !job.words.trim().is_empty() {
        c.arg("--prompt").arg(job.words.trim());
    }
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    hidden(&mut c);
    let mut child = c.spawn().map_err(|e| format!("เปิดตัวถอดเสียงไม่ได้: {e}"))?;
    let err = child.stderr.take().unwrap();
    *running.lock().unwrap() = Some((job.id, child));
    let mut device = Device::Cpu;
    let mut tail = Vec::new();
    let mut started = 0usize;
    for line in BufReader::new(err).split(b'\n') {
        let Ok(line) = line else { break };
        let line = String::from_utf8_lossy(&line);
        if line.contains("using Vulkan") && line.contains("backend") {
            device = Device::Gpu;
        }
        if line.starts_with("main: processing '") {
            started += 1;
            let pct = (started - 1) as f64 * 100.0 / chunks.len() as f64;
            report(Progress { state: "working".into(), pct: Some(pct.min(99.0)), device: Some(device), duration: Some(duration), ..Default::default() });
        }
        tail.push(line.into_owned());
        if tail.len() > 8 {
            tail.remove(0);
        }
    }
    let status = running.lock().unwrap().take().map(|(_, mut ch)| ch.wait());
    if stop() {
        return Ok(Progress::default());
    }
    let status = status.ok_or("ตัวถอดเสียงหายไป")?.map_err(|e| e.to_string())?;
    if !status.success() {
        if status.code() == Some(DLL_NOT_FOUND) {
            return Err("เครื่องนี้ไม่มีไดรเวอร์การ์ดจอที่รองรับ Vulkan — อัปเดตไดรเวอร์การ์ดจอแล้วลองใหม่".into());
        }
        return Err(format!("ถอดเสียงไม่สำเร็จ: {}", tail.iter().rev().find(|l| !l.trim().is_empty()).map(|l| l.trim()).unwrap_or("")));
    }
    let mut pieces = Vec::new();
    for (i, &(a, b)) in chunks.iter().enumerate() {
        let json = std::fs::read(dir.join(format!("c{i:04}.wav.json"))).map_err(|e| format!("ไม่ได้ผลการถอดเสียง: {e}"))?;
        let at = a as f64 / RATE as f64;
        pieces.extend(pieces_of(&json, (b - a) as f64 / RATE as f64)?.into_iter().map(|p| Piece { s: p.s + at, e: p.e + at, w: p.w }));
    }
    Ok(Progress { state: "done".into(), pct: Some(100.0), device: Some(device), duration: Some(duration), pieces: Some(pieces), ..Default::default() })
}

// ---------- cutting the sound ----------

fn read_wav(path: &Path) -> Result<Vec<i16>, String> {
    let r = hound::WavReader::open(path).map_err(|e| format!("อ่านเสียงไม่ได้: {e}"))?;
    r.into_samples::<i16>().collect::<Result<_, _>>().map_err(|e| format!("อ่านเสียงไม่ได้: {e}"))
}

/// Loudness of each 20 ms frame, in dBFS.
fn frame_db(s: &[i16]) -> Vec<f64> {
    s.chunks(RATE / 50)
        .map(|f| {
            let p = f.iter().map(|&x| (x as f64 / 32768.0).powi(2)).sum::<f64>() / f.len() as f64;
            10.0 * (p + 1e-12).log10()
        })
        .collect()
}

fn silent(s: &[i16]) -> bool {
    frame_db(s).into_iter().fold(f64::MIN, f64::max) < SILENT_DB
}

/// Sample ranges of at most MAX_CHUNK seconds covering all of `s`, each cut at the quietest
/// 100 ms between MIN_CHUNK and MAX_CHUNK after the last cut.
pub fn chunks(s: &[i16]) -> Vec<(usize, usize)> {
    const FRAME: usize = RATE / 50;
    let db = frame_db(s);
    // 100 ms average, so a single quiet frame inside a word does not win
    let smooth: Vec<f64> = (0..db.len()).map(|i| {
        let w = &db[i.saturating_sub(2)..(i + 3).min(db.len())];
        w.iter().sum::<f64>() / w.len() as f64
    }).collect();
    let (max, min) = ((MAX_CHUNK * 50.0) as usize, (MIN_CHUNK * 50.0) as usize);
    let mut out = Vec::new();
    let mut start = 0usize; // in frames
    while start < db.len() {
        if db.len() - start <= max {
            out.push((start * FRAME, s.len()));
            break;
        }
        let (lo, hi) = (start + min, start + max);
        // the quietest frame; among equals the latest, so pieces stay long
        let cut = (lo..=hi).fold(lo, |best, i| if smooth[i] <= smooth[best] { i } else { best });
        out.push((start * FRAME, cut * FRAME));
        start = cut;
    }
    out
}

// ---------- whisper-cli JSON -> pieces ----------

/// Token text as raw bytes: a Thai letter (3 bytes) can be split across two tokens, which would
/// make the text invalid UTF-8 on its own.
struct Raw(Vec<u8>);

impl<'de> Deserialize<'de> for Raw {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Raw;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("text")
            }
            fn visit_bytes<E>(self, v: &[u8]) -> Result<Raw, E> {
                Ok(Raw(v.to_vec()))
            }
            fn visit_byte_buf<E>(self, v: Vec<u8>) -> Result<Raw, E> {
                Ok(Raw(v))
            }
            fn visit_str<E>(self, v: &str) -> Result<Raw, E> {
                Ok(Raw(v.as_bytes().to_vec()))
            }
        }
        d.deserialize_bytes(V)
    }
}

#[derive(Deserialize)]
struct Out {
    transcription: Vec<Seg>,
}
#[derive(Deserialize)]
struct Seg {
    offsets: Offsets,
    tokens: Vec<Tok>,
}
#[derive(Deserialize)]
struct Offsets {
    to: i64,
}
#[derive(Deserialize)]
struct Tok {
    text: Raw,
    #[serde(default = "no_time")]
    t_dtw: i64,
}
fn no_time() -> i64 {
    -1
}

/// whisper-cli's full JSON -> text pieces with their times (seconds), in order.
pub fn pieces_of(json: &[u8], duration: f64) -> Result<Vec<Piece>, String> {
    let out: Out = serde_json::from_slice(json).map_err(|e| format!("อ่านผลการถอดเสียงไม่ได้: {e}"))?;
    let mut all = Vec::new();
    for seg in out.transcription {
        let seg_end = (seg.offsets.to as f64 / 100.0).min(duration);
        let mut part: Vec<(f64, String)> = Vec::new();
        let (mut pending, mut pending_t) = (Vec::<u8>::new(), 0.0);
        for t in seg.tokens {
            // [_BEG_], [_TT_123], [_SOT_]… are Whisper's own markers, not speech
            if t.text.0.starts_with(b"[_") || t.t_dtw < 0 {
                continue;
            }
            let at = t.t_dtw as f64 / 100.0;
            if pending.is_empty() {
                pending_t = at;
            }
            pending.extend_from_slice(&t.text.0);
            let (text, rest) = whole_chars(&pending);
            if !text.is_empty() {
                part.push((pending_t, text));
            }
            pending = rest;
            pending_t = at;
        }
        for i in 0..part.len() {
            let s = part[i].0.min(duration);
            let next = part.get(i + 1).map(|p| p.0).unwrap_or(seg_end.max(s));
            let e = next.min(s + MAX_PIECE).max(s + 0.02).min(duration.max(s + 0.02));
            all.push(Piece { s, e, w: std::mem::take(&mut part[i].1) });
        }
    }
    all.sort_by(|a, b| a.s.total_cmp(&b.s));
    Ok(all)
}

/// The complete characters at the start of `b`, and the bytes of an unfinished one at its end.
/// Bytes that can never be text are dropped.
fn whole_chars(b: &[u8]) -> (String, Vec<u8>) {
    let mut text = String::new();
    let mut rest = b;
    loop {
        match std::str::from_utf8(rest) {
            Ok(s) => {
                text.push_str(s);
                return (text, Vec::new());
            }
            Err(e) => {
                let (ok, bad) = rest.split_at(e.valid_up_to());
                text.push_str(std::str::from_utf8(ok).unwrap());
                match e.error_len() {
                    Some(n) => rest = &bad[n..],
                    None => return (text, bad.to_vec()),
                }
            }
        }
    }
}

/// Writes the subtitles as "<name>.srt" in `dir` (never over an existing file).
pub fn save_srt(text: &str, dir: &str, name: &str) -> Result<String, String> {
    let dir = Path::new(dir);
    std::fs::create_dir_all(dir).map_err(|e| format!("สร้างโฟลเดอร์ไม่ได้: {e}"))?;
    let to = unique_file(dir, &safe_file_name(name), "srt");
    // a byte-order mark makes older players read Thai as UTF-8
    let mut data = vec![0xEF, 0xBB, 0xBF];
    data.extend_from_slice(text.replace('\n', "\r\n").as_bytes());
    std::fs::write(&to, data).map_err(|e| format!("บันทึกไม่ได้: {e}"))?;
    Ok(to.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tok(text: &[u8], t: i64) -> String {
        let mut s = String::from("{\"text\": \"");
        // whisper.cpp writes token bytes as they are, even half a letter
        s.push_str(unsafe { std::str::from_utf8_unchecked(text) });
        s.push_str(&format!("\", \"id\": 1, \"p\": 0.9, \"t_dtw\": {t}}}"));
        s
    }

    fn json(segs: &[(i64, Vec<String>)]) -> Vec<u8> {
        let segs: Vec<String> = segs.iter().map(|(to, toks)| format!("{{\"offsets\": {{\"from\": 0, \"to\": {to}}}, \"text\": \"\", \"tokens\": [{}]}}", toks.join(","))).collect();
        format!("{{\"transcription\": [{}]}}", segs.join(",")).into_bytes()
    }

    #[test]
    fn markers_skipped_and_times_follow_the_next_piece() {
        let j = json(&[(300, vec![tok(b"[_BEG_]", 0), tok("สวั".as_bytes(), 10), tok("สดี".as_bytes(), 40), tok(" ครับ".as_bytes(), 80), tok(b"[_TT_150]", 150)])]);
        let p = pieces_of(&j, 10.0).unwrap();
        assert_eq!(p.iter().map(|p| p.w.as_str()).collect::<Vec<_>>(), ["สวั", "สดี", " ครับ"]);
        assert_eq!((p[0].s, p[0].e), (0.1, 0.4));
        assert_eq!((p[1].s, p[1].e), (0.4, 0.8));
        // the last piece ends at the segment's end, at most MAX_PIECE after it starts
        assert_eq!((p[2].s, p[2].e), (0.8, 0.8 + MAX_PIECE));
    }

    #[test]
    fn a_letter_split_across_tokens_is_joined_whole() {
        let k = "ก".as_bytes(); // 3 bytes
        let j = json(&[(500, vec![tok(&k[..1], 100), tok(&[&k[1..], "า".as_bytes()].concat(), 120), tok("ร".as_bytes(), 140)])]);
        let p = pieces_of(&j, 10.0).unwrap();
        assert_eq!(p.iter().map(|p| p.w.as_str()).collect::<Vec<_>>(), ["กา", "ร"]);
        assert_eq!(p[0].s, 1.0); // the letter's time is where it began
    }

    #[test]
    fn a_pause_leaves_a_gap_and_times_stay_inside_the_clip() {
        let j = json(&[(300, vec![tok("ก".as_bytes(), 100), tok("ข".as_bytes(), 400)]), (900, vec![tok("ค".as_bytes(), 880)])]);
        let p = pieces_of(&j, 8.9).unwrap();
        assert_eq!(p[0].e, 1.0 + MAX_PIECE);
        assert!(p[1].s - p[0].e > 2.0);
        assert!(p.iter().all(|p| p.e <= 8.9 && p.s < p.e));
    }

    #[test]
    fn sound_is_cut_at_quiet_moments_into_short_pieces() {
        // 25 s of tone with a quiet gap at 6.0–6.3 s and 14.0–14.3 s
        let s: Vec<i16> = (0..25 * RATE).map(|i| {
            let t = i as f64 / RATE as f64;
            if (6.0..6.3).contains(&t) || (14.0..14.3).contains(&t) { 0 } else { ((t * 2000.0).sin() * 8000.0) as i16 }
        }).collect();
        let c = chunks(&s);
        assert_eq!(c.first().unwrap().0, 0);
        assert_eq!(c.last().unwrap().1, s.len());
        assert!(c.windows(2).all(|w| w[0].1 == w[1].0));
        assert!(c.iter().all(|&(a, b)| b - a <= MAX_CHUNK as usize * RATE));
        let cut1 = c[0].1 as f64 / RATE as f64;
        assert!((6.0..6.3).contains(&cut1), "cut at {cut1}");
        assert!(!silent(&s[c[0].0..c[0].1]));
        assert!(silent(&vec![3i16; RATE]));
        assert_eq!(chunks(&s[..RATE * 4]), vec![(0, RATE * 4)]);
    }

    #[test]
    fn broken_bytes_are_dropped() {
        assert_eq!(whole_chars(&[0xff, b'a', 0xE0]), ("a".to_string(), vec![0xE0]));
    }

    #[test]
    fn srt_is_saved_with_bom_and_windows_lines() {
        let dir = std::env::temp_dir().join(format!("bk-srt-{}", std::process::id()));
        let a = save_srt("1\n00:00:00,000 --> 00:00:01,000\nสวัสดี\n", dir.to_str().unwrap(), "คลิป: ทดสอบ").unwrap();
        let b = save_srt("x", dir.to_str().unwrap(), "คลิป: ทดสอบ").unwrap();
        assert_ne!(a, b);
        let data = std::fs::read(&a).unwrap();
        assert_eq!(&data[..3], &[0xEF, 0xBB, 0xBF]);
        assert!(String::from_utf8_lossy(&data).contains("สวัสดี\r\n"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Real run: BK_PACK = folder with whisper-cli-vk.exe and the model, BK_CLIP = a clip.
    #[test]
    #[ignore]
    fn live_transcribe() {
        let bin = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin");
        let tools = Tools { ytdlp: bin.join("yt-dlp.exe"), ffmpeg_dir: Some(bin), deno: None, fpcalc: None };
        let clip = std::env::var("BK_CLIP").unwrap();
        let dir = std::env::temp_dir().join("bk-sub-live");
        let job = Job { id: 1, path: clip, words: String::new() };
        let t = std::time::Instant::now();
        let p = run(&job, &tools, &dir, &Mutex::new(None), &|p| if p.state != "working" { println!("{} {:?}", p.state, p.pct) }, &|| false).unwrap();
        let pieces = p.pieces.unwrap();
        println!("{:?} {:.1}s for {:.1}s of sound, {} pieces", p.device, t.elapsed().as_secs_f64(), p.duration.unwrap(), pieces.len());
        println!("{}", pieces.iter().map(|p| p.w.as_str()).collect::<String>());
        assert!(pieces.windows(2).all(|w| w[0].s <= w[1].s));
        if let Ok(f) = std::env::var("BK_DUMP") {
            std::fs::write(f, serde_json::to_vec(&pieces).unwrap()).unwrap();
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
