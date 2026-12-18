// "แยกเสียง": splits a song into vocals / drums / bass / guitar / piano / other with Demucs v4
// (htdemucs, htdemucs_6s; MIT, Meta) running in ONNX Runtime. The models and the runtime are
// downloaded on first use (checksum-verified) into the app folder's `models`.
pub mod dsp;
pub(crate) mod engine;

use crate::downloader::{last_error, ytdlp, Tools};
use dsp::{Stft, SAMPLE_RATE, SEGMENT};
use engine::{Device, Engine};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tauri::{AppHandle, Emitter};

/// Where the pack is published (a release of this app's own GitHub repository).
const PACK_URL: &str = "https://github.com/bosskung9269-alt/bosskung-downloader/releases/download/models-v1/";

/// (file, bytes, sha256)
const RUNTIME: [(&str, u64, &str); 2] = [
    // Microsoft.ML.OnnxRuntime.DirectML 1.24.4 and Microsoft.AI.DirectML 1.15.4 (NuGet, MIT / redistributable)
    ("onnxruntime.dll", 17_328_152, "e7eedec6a6f26dc39dc948276a75ef6d2bee3fff944d874ceed0bbd3b97bff40"),
    ("DirectML.dll", 18_527_776, "9c9e6d822561c6c41b90e6994b3e8857cf1d66dbfb1e0c4c799c7c89b4e92da1"),
];
// Demucs v4 exported with the STFT outside the model; GroupNorm / Split rewritten for DirectML
const MODELS: [(&str, u64, &str); 2] = [
    ("htdemucs.onnx", 174_402_101, "b5d0da53331a90ec5edea59de05a10b7951017c2cc9df95df06ead63084b1b5d"),
    ("htdemucs_6s.onnx", 114_697_714, "4777757aeb582e398cb29b0fc6a45190cda65be2c3ac747f02e93dde3c74ea08"),
];

/// Songs longer than this are refused: the whole song is held in memory while it is split.
pub const MAX_SECONDS: u64 = 20 * 60;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// vocals + everything else
    Two,
    /// vocals, drums, bass, other
    Four,
    /// + guitar, piano
    Six,
}

pub struct Output {
    pub name: &'static str,
    pub label: &'static str,
    /// which model sources are summed into this file
    pub sources: &'static [usize],
}

impl Mode {
    pub fn model(self) -> &'static str {
        match self {
            Mode::Six => "htdemucs_6s",
            _ => "htdemucs",
        }
    }
    /// htdemucs sources: drums, bass, other, vocals (+ guitar, piano for htdemucs_6s)
    pub fn outputs(self) -> Vec<Output> {
        let o = |name, label, sources| Output { name, label, sources };
        match self {
            Mode::Two => vec![o("vocals", "เสียงร้อง", &[3]), o("no_vocals", "ดนตรี (ไม่มีเสียงร้อง)", &[0, 1, 2])],
            Mode::Four => vec![o("vocals", "เสียงร้อง", &[3]), o("drums", "กลอง", &[0]), o("bass", "เบส", &[1]), o("other", "อื่น ๆ", &[2])],
            Mode::Six => vec![
                o("vocals", "เสียงร้อง", &[3]),
                o("drums", "กลอง", &[0]),
                o("bass", "เบส", &[1]),
                o("guitar", "กีตาร์", &[4]),
                o("piano", "เปียโน", &[5]),
                o("other", "อื่น ๆ", &[2]),
            ],
        }
    }
}

// ---------- the pack ----------

pub fn pack_dir() -> Result<PathBuf, String> {
    #[cfg(test)]
    if let Ok(p) = std::env::var("BK_PACK") {
        return Ok(PathBuf::from(p));
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Ok(exe.parent().ok_or("ไม่พบโฟลเดอร์โปรแกรม")?.join("models"))
}

pub(crate) type PackFile = (&'static str, u64, &'static str);

/// The runtime files every model needs.
pub(crate) fn runtime() -> Vec<PackFile> {
    RUNTIME.to_vec()
}

pub(crate) fn needed(mode: Mode) -> Vec<PackFile> {
    let mut v = RUNTIME.to_vec();
    v.extend(MODELS.iter().filter(|m| m.0 == format!("{}.onnx", mode.model())).copied());
    v
}

fn present(dir: &Path, (name, size, _): &(&str, u64, &str)) -> bool {
    std::fs::metadata(dir.join(name)).map(|m| m.is_file() && (*size == 0 || m.len() == *size)).unwrap_or(false)
}

/// Bytes still to download before `mode` can run (0 = ready).
pub fn missing_bytes(mode: Mode) -> u64 {
    let Ok(dir) = pack_dir() else { return 0 };
    needed(mode).iter().filter(|f| !present(&dir, f)).map(|f| f.1).sum()
}

fn ensure_pack(mode: Mode, report: &dyn Fn(Progress)) -> Result<PathBuf, String> {
    ensure_files(needed(mode), &|pct| report(Progress::stage("pack").pct(pct)))
}

/// Bytes of `files` not yet in the pack folder (0 = ready).
pub(crate) fn missing_files(files: &[PackFile]) -> u64 {
    let Ok(dir) = pack_dir() else { return 0 };
    files.iter().filter(|f| !present(&dir, f)).map(|f| f.1).sum()
}

/// Downloads whichever of `files` are missing (checksum-verified); `report` gets 0–100.
pub(crate) fn ensure_files(files: Vec<PackFile>, report: &dyn Fn(f64)) -> Result<PathBuf, String> {
    let dir = pack_dir()?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("สร้างโฟลเดอร์ models ไม่ได้: {e}"))?;
    let todo: Vec<_> = files.into_iter().filter(|f| !present(&dir, f)).collect();
    let total: u64 = todo.iter().map(|f| f.1).sum();
    let mut before = 0u64;
    for (name, size, sha) in todo {
        let tmp = dir.join(format!("{name}.part"));
        let hash = crate::deps::download(&format!("{PACK_URL}{name}"), &tmp, &|d, _| {
            report((before + d) as f64 * 100.0 / total.max(1) as f64)
        })?;
        if hash != sha {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("ไฟล์ {name} ที่โหลดมาไม่ตรงกับ checksum — ไม่ได้ใช้"));
        }
        std::fs::rename(&tmp, dir.join(name)).map_err(|e| e.to_string())?;
        before += size;
    }
    Ok(dir)
}

// ---------- jobs ----------

#[derive(Clone, Debug, Deserialize)]
pub struct StemRequest {
    /// a link (downloaded first) or a file on this computer
    pub source: String,
    pub mode: Mode,
    /// "wav" | "mp3" (only with `dir`)
    #[serde(default)]
    pub format: String,
    /// empty (normal): the parts go to the app's work folder and are saved later with
    /// "ดาวน์โหลด"; otherwise a "<title> (แยกเสียง)" folder is made inside it
    #[serde(default)]
    pub dir: String,
    #[serde(default)]
    pub title: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct OutFile {
    pub name: String,
    pub label: String,
    pub path: String,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct Progress {
    pub id: u64,
    /// queued | pack | fetching | decoding | separating | writing | done | error | cancelled
    pub state: String,
    pub percent: Option<f64>,
    pub eta: Option<u64>,
    pub device: Option<Device>,
    pub message: Option<String>,
    pub folder: Option<String>,
    pub files: Vec<OutFile>,
    /// song name (for a link: its title) once known
    pub title: Option<String>,
}

impl Progress {
    fn stage(s: &str) -> Self {
        Progress { state: s.into(), ..Default::default() }
    }
    fn pct(mut self, p: f64) -> Self {
        self.percent = Some(p.clamp(0.0, 100.0));
        self
    }
}

impl Default for Device {
    fn default() -> Self {
        Device::Cpu
    }
}

pub struct StemQueue {
    tx: Mutex<Sender<(u64, StemRequest)>>,
    next: AtomicU64,
    cancelled: Arc<Mutex<HashSet<u64>>>,
    app: AppHandle,
}

fn emit(app: &AppHandle, p: Progress) {
    let _ = app.emit("stem-job", p);
}

impl StemQueue {
    /// One worker: splitting takes the whole graphics card / processor, so songs go one at a time.
    pub fn new(app: AppHandle, tools: Arc<std::sync::RwLock<Tools>>) -> Self {
        let (tx, rx) = channel::<(u64, StemRequest)>();
        let cancelled = Arc::new(Mutex::new(HashSet::new()));
        let (c2, app2) = (cancelled.clone(), app.clone());
        // parts left from last time (the list is not kept between runs)
        let _ = std::fs::remove_dir_all(work_root());
        std::thread::spawn(move || {
            let mut engine: Option<Engine> = None;
            for (id, req) in rx {
                if c2.lock().unwrap().contains(&id) {
                    continue;
                }
                let tools = tools.read().unwrap().clone();
                let stop = || c2.lock().unwrap().contains(&id);
                let report = |mut p: Progress| {
                    p.id = id;
                    emit(&app2, p)
                };
                let mut done = run(&tools, &req, &mut engine, &report, &stop);
                if done.title.is_none() && !req.title.is_empty() {
                    done.title = Some(req.title.clone());
                }
                done.id = id;
                if let Some(folder) = &done.folder {
                    // the page plays the parts from here (asset protocol: only folders allowed this way)
                    use tauri::Manager as _;
                    let _ = app2.asset_protocol_scope().allow_directory(folder, false);
                }
                notify(&app2, &req, &done);
                emit(&app2, done);
            }
        });
        StemQueue { tx: Mutex::new(tx), next: AtomicU64::new(1), cancelled, app }
    }

    pub fn start(&self, req: StemRequest) -> u64 {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        emit(&self.app, Progress { id, state: "queued".into(), ..Default::default() });
        let _ = self.tx.lock().unwrap().send((id, req));
        id
    }

    pub fn cancel(&self, id: u64) {
        self.cancelled.lock().unwrap().insert(id);
    }
}

fn notify(app: &AppHandle, req: &StemRequest, p: &Progress) {
    use tauri::Manager as _;
    use tauri_plugin_notification::NotificationExt;
    let name = p.title.clone().filter(|t| !t.is_empty()).unwrap_or_else(|| req.title.clone());
    let (head, body) = match p.state.as_str() {
        "done" => ("แยกเสียงเสร็จแล้ว", format!("{name} — กดฟังและดาวน์โหลดได้ในแท็บ แยกเสียง")),
        "error" => ("แยกเสียงไม่สำเร็จ", format!("{name} — {}", p.message.clone().unwrap_or_default())),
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

fn run(tools: &Tools, req: &StemRequest, engine: &mut Option<Engine>, report: &dyn Fn(Progress), stop: &dyn Fn() -> bool) -> Progress {
    let temp = std::env::temp_dir().join(format!("bosskung-stems-{}", std::process::id()));
    let r = separate_job(tools, req, engine, report, stop, &temp);
    let _ = std::fs::remove_dir_all(&temp);
    match r {
        Ok((folder, files, title)) => Progress { state: "done".into(), percent: Some(100.0), folder: Some(folder), files, title: Some(title), ..Default::default() },
        Err(e) if e == CANCELLED => Progress::stage("cancelled"),
        Err(e) => Progress { state: "error".into(), message: Some(e), ..Default::default() },
    }
}

pub(crate) const CANCELLED: &str = "\u{0}cancelled";

fn separate_job(
    tools: &Tools,
    req: &StemRequest,
    engine: &mut Option<Engine>,
    report: &dyn Fn(Progress),
    stop: &dyn Fn() -> bool,
    temp: &Path,
) -> Result<(String, Vec<OutFile>, String), String> {
    let pack = ensure_pack(req.mode, report)?;
    if stop() {
        return Err(CANCELLED.into());
    }
    std::fs::create_dir_all(temp).map_err(|e| e.to_string())?;
    let is_link = req.source.starts_with("http://") || req.source.starts_with("https://");
    let input = if is_link {
        report(Progress::stage("fetching"));
        fetch_audio(tools, &req.source, temp, report, stop)?
    } else {
        PathBuf::from(&req.source)
    };
    if !input.is_file() {
        return Err("ไม่พบไฟล์เพลง".into());
    }
    report(Progress::stage("decoding"));
    let (l, r) = decode(tools, &input)?;
    if l.len() < SAMPLE_RATE as usize / 2 {
        return Err("ไฟล์นี้ไม่มีเสียง หรือสั้นเกินไป".into());
    }
    if stop() {
        return Err(CANCELLED.into());
    }

    let title = if req.title.trim().is_empty() {
        input.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "เพลง".into())
    } else {
        req.title.clone()
    };
    let parent = if req.dir.trim().is_empty() { work_root() } else { PathBuf::from(&req.dir) };
    let folder = unique_dir(&parent, &format!("{} (แยกเสียง)", safe_file_name(&title)));
    std::fs::create_dir_all(&folder).map_err(|e| format!("สร้างโฟลเดอร์ไม่ได้: {e}"))?;
    let outputs = req.mode.outputs();
    let wavs: Vec<PathBuf> = outputs.iter().map(|o| folder.join(format!("{}.wav", o.name))).collect();

    let result = (|| -> Result<(), String> {
        let model = req.mode.model();
        if engine.as_ref().map(|e| e.model != model).unwrap_or(true) {
            *engine = None; // free the other model first
            *engine = Some(match Engine::load(&pack, model, Device::Gpu) {
                Ok(e) => e,
                Err(_) => Engine::load(&pack, model, Device::Cpu)?,
            });
        }
        let mut writers = wavs.iter().map(|p| wav_writer(p)).collect::<Result<Vec<_>, _>>()?;
        let e = engine.as_mut().unwrap();
        let res = separate(e, &l, &r, &outputs, &mut writers, report, stop);
        let res = match res {
            // the graphics card can fail on its first real run (driver, memory): redo it on the processor
            Err(err) if e.device == Device::Gpu && err != CANCELLED => {
                *engine = Some(Engine::load(&pack, model, Device::Cpu)?);
                let mut writers = wavs.iter().map(|p| wav_writer(p)).collect::<Result<Vec<_>, _>>()?;
                let r = separate(engine.as_mut().unwrap(), &l, &r, &outputs, &mut writers, report, stop);
                finish(writers)?;
                return r;
            }
            other => other,
        };
        finish(writers)?;
        res
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_dir_all(&folder);
        return Err(e);
    }

    let mut files = vec![];
    for (o, wav) in outputs.iter().zip(&wavs) {
        let path = if req.format == "mp3" && !req.dir.trim().is_empty() {
            report(Progress::stage("writing"));
            let mp3 = wav.with_extension("mp3");
            to_mp3(tools, wav, &mp3)?;
            let _ = std::fs::remove_file(wav);
            mp3
        } else {
            wav.clone()
        };
        files.push(OutFile { name: o.name.into(), label: o.label.into(), path: path.to_string_lossy().into_owned() });
    }
    Ok((folder.to_string_lossy().into_owned(), files, title))
}

/// Where separated parts wait until the user saves them ("ดาวน์โหลด"); emptied on every start.
pub fn work_root() -> PathBuf {
    std::env::temp_dir().join("BossKung Downloader - แยกเสียง")
}

/// Removes a job's parts from the work folder (never anything outside it).
pub fn discard(folder: &str) {
    let root = work_root();
    let p = Path::new(folder);
    if let (Ok(r), Ok(f)) = (root.canonicalize(), p.canonicalize()) {
        if f.starts_with(&r) && f != r {
            let _ = std::fs::remove_dir_all(f);
        }
    }
}

pub(crate) type Writer = hound::WavWriter<std::io::BufWriter<std::fs::File>>;

pub(crate) fn wav_writer(p: &Path) -> Result<Writer, String> {
    let spec = hound::WavSpec { channels: 2, sample_rate: SAMPLE_RATE, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    hound::WavWriter::create(p, spec).map_err(|e| format!("เขียนไฟล์ไม่ได้: {e}"))
}

pub(crate) fn finish(writers: Vec<Writer>) -> Result<(), String> {
    for w in writers {
        w.finalize().map_err(|e| format!("เขียนไฟล์ไม่ได้: {e}"))?;
    }
    Ok(())
}

/// apply_model (split, overlap 0.25, no shifts) over the whole song, writing each output as
/// soon as no later segment can still change it, so memory stays small for long songs.
pub fn separate(
    engine: &mut Engine,
    l: &[f32],
    r: &[f32],
    outputs: &[Output],
    writers: &mut [Writer],
    report: &dyn Fn(Progress),
    stop: &dyn Fn() -> bool,
) -> Result<(), String> {
    let stft = Stft::new();
    let n = l.len();
    let (mean, std) = dsp::mix_stats(l, r);
    let nl: Vec<f32> = l.iter().map(|v| (v - mean) / std).collect();
    let nr: Vec<f32> = r.iter().map(|v| (v - mean) / std).collect();
    let weight = dsp::segment_weight();
    let offsets = dsp::offsets(n);
    let ns = engine.sources;
    // acc[source][channel][i] covers song samples base.. ; sum_w likewise
    let mut base = 0usize;
    let mut acc: Vec<[Vec<f32>; 2]> = (0..ns).map(|_| [vec![], vec![]]).collect();
    let mut sum_w: Vec<f32> = vec![];
    let started = Instant::now();
    for (i, &off) in offsets.iter().enumerate() {
        if stop() {
            return Err(CANCELLED.into());
        }
        let (sl, from, len) = dsp::chunk_window(&nl, off);
        let (sr, _, _) = dsp::chunk_window(&nr, off);
        let spec = dsp::spec_input(&stft, [&sl, &sr]);
        let mut mix = sl;
        mix.extend_from_slice(&sr);
        let (x, xt) = engine.run(mix, spec)?;
        let xs = x.len() / ns;
        let xts = xt.len() / ns;
        let end = off + len;
        let need = end - base;
        if sum_w.len() < need {
            sum_w.resize(need, 0.0);
            for a in acc.iter_mut() {
                a[0].resize(need, 0.0);
                a[1].resize(need, 0.0);
            }
        }
        // the parts must add back up to the song; a graphics driver that miscomputes fails this
        let mut back = [vec![0f32; len], vec![0f32; len]];
        for s in 0..ns {
            let [ol, or] = dsp::source_output(&stft, &x[s * xs..(s + 1) * xs], &xt[s * xts..(s + 1) * xts]);
            for k in 0..len {
                let j = off - base + k;
                acc[s][0][j] += weight[k] * ol[from + k];
                acc[s][1][j] += weight[k] * or[from + k];
                back[0][k] += ol[from + k];
                back[1][k] += or[from + k];
            }
        }
        if i == 0 && !adds_up(&back, [&nl[off..off + len], &nr[off..off + len]]) {
            return Err("ผลแยกเสียงจากการ์ดจอผิดปกติ".into()); // the caller retries on the processor
        }
        for k in 0..len {
            sum_w[off - base + k] += weight[k];
        }
        // everything before the next segment's start is final
        let ready = offsets.get(i + 1).copied().unwrap_or(n).min(n);
        let count = ready - base;
        for (o, w) in outputs.iter().zip(writers.iter_mut()) {
            for j in 0..count {
                for ch in 0..2 {
                    let v: f32 = o.sources.iter().map(|&s| acc[s][ch][j] / sum_w[j] * std + mean).sum();
                    w.write_sample(v).map_err(|e| format!("เขียนไฟล์ไม่ได้: {e}"))?;
                }
            }
        }
        sum_w.drain(..count);
        for a in acc.iter_mut() {
            a[0].drain(..count);
            a[1].drain(..count);
        }
        base = ready;
        let done = i + 1;
        let per = started.elapsed().as_secs_f64() / done as f64;
        report(Progress {
            state: "separating".into(),
            percent: Some(done as f64 * 100.0 / offsets.len() as f64),
            eta: Some((per * (offsets.len() - done) as f64).round() as u64),
            device: Some(engine.device),
            ..Default::default()
        });
    }
    Ok(())
}

/// Demucs' parts sum to roughly the input (typically within a few percent of its energy).
pub fn adds_up(parts_sum: &[Vec<f32>; 2], mix: [&[f32]; 2]) -> bool {
    let (mut err, mut sig) = (0f64, 0f64);
    for c in 0..2 {
        for (a, b) in parts_sum[c].iter().zip(mix[c]) {
            if !a.is_finite() {
                return false;
            }
            err += ((a - b) as f64).powi(2);
            sig += (*b as f64).powi(2);
        }
    }
    sig < 1e-9 || err / sig < 0.25
}

// ---------- audio in / out (FFmpeg) ----------

pub(crate) fn ffmpeg(tools: &Tools) -> Result<Command, String> {
    let exe = tools.ffmpeg_dir.as_ref().map(|d| d.join("ffmpeg.exe")).filter(|p| p.is_file()).ok_or("ไม่พบ FFmpeg — ไปที่ ☰ → ส่วนประกอบที่จำเป็น")?;
    let mut c = Command::new(exe);
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    Ok(c)
}

/// Any audio or video file -> 44.1 kHz stereo float samples (left, right).
pub fn decode(tools: &Tools, file: &Path) -> Result<(Vec<f32>, Vec<f32>), String> {
    let mut child = ffmpeg(tools)?
        .args(["-v", "error", "-i"])
        .arg(file)
        .args(["-vn", "-ac", "2", "-ar", "44100", "-f", "f32le", "-"])
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let err = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = BufReader::new(stderr).read_to_string(&mut s);
        s
    });
    let limit = MAX_SECONDS as usize * SAMPLE_RATE as usize * 2 * 4;
    let mut bytes = vec![];
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let k = stdout.read(&mut buf).map_err(|e| e.to_string())?;
        if k == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..k]);
        if bytes.len() > limit {
            let _ = child.kill();
            return Err(format!("เพลงยาวเกิน {} นาที — ตัดให้สั้นลงก่อนแยกเสียง", MAX_SECONDS / 60));
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let msg = err.join().unwrap_or_default();
    if !status.success() || bytes.is_empty() {
        return Err(format!("อ่านไฟล์เสียงไม่ได้: {}", msg.lines().last().unwrap_or("ไม่รู้จักไฟล์นี้")));
    }
    let n = bytes.len() / 8;
    let (mut l, mut r) = (Vec::with_capacity(n), Vec::with_capacity(n));
    for f in bytes.chunks_exact(8) {
        l.push(f32::from_le_bytes([f[0], f[1], f[2], f[3]]));
        r.push(f32::from_le_bytes([f[4], f[5], f[6], f[7]]));
    }
    Ok((l, r))
}

pub(crate) fn to_mp3(tools: &Tools, wav: &Path, mp3: &Path) -> Result<(), String> {
    let out = ffmpeg(tools)?
        .args(["-v", "error", "-y", "-i"])
        .arg(wav)
        .args(["-codec:a", "libmp3lame", "-b:a", "320k"])
        .arg(mp3)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("แปลงเป็น MP3 ไม่ได้: {}", String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("")));
    }
    Ok(())
}

/// Downloads a link's best audio into `dir` (no conversion: FFmpeg decodes it afterwards).
pub(crate) fn fetch_audio(tools: &Tools, url: &str, dir: &Path, report: &dyn Fn(Progress), stop: &dyn Fn() -> bool) -> Result<PathBuf, String> {
    let mut c = ytdlp(tools);
    c.args(["--no-playlist", "--newline", "-f", "bestaudio/best", "-o", "%(title).100B.%(ext)s", "--print", "after_move:BKFILE %(filepath)s", "-P"])
        .arg(dir);
    if let Some(d) = &tools.ffmpeg_dir {
        c.arg("--ffmpeg-location").arg(d);
    }
    let mut child = c.arg("--").arg(url.trim()).spawn().map_err(|e| format!("เปิดตัวโหลด (yt-dlp) ไม่ได้: {e}"))?;
    let stderr = child.stderr.take().unwrap();
    let err = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = BufReader::new(stderr).read_to_string(&mut s);
        s
    });
    let mut file = None;
    for line in BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok) {
        if stop() {
            let _ = child.kill();
            return Err(CANCELLED.into());
        }
        if let Some(f) = line.strip_prefix("BKFILE ") {
            file = Some(PathBuf::from(f.trim()));
        } else if let Some(p) = line.split_whitespace().find_map(|w| w.strip_suffix('%').and_then(|n| n.parse::<f64>().ok())) {
            report(Progress::stage("fetching").pct(p));
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let msg = err.join().unwrap_or_default();
    match file {
        Some(f) if status.success() && f.is_file() => Ok(f),
        _ => Err(crate::progress::friendly_error(&last_error(&msg))),
    }
}

// ---------- timeline + mix export ----------

/// Loudness outline of a stem for the timeline: `buckets` peak values in 0..1.
pub fn peaks(tools: &Tools, file: &Path, buckets: usize) -> Result<Vec<f32>, String> {
    let out = ffmpeg(tools)?
        .args(["-v", "error", "-i"])
        .arg(file)
        .args(["-vn", "-ac", "1", "-ar", "8000", "-f", "f32le", "-"])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(last_error(&String::from_utf8_lossy(&out.stderr)));
    }
    let samples: Vec<f32> = out.stdout.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
    Ok(bucket_peaks(&samples, buckets))
}

pub fn bucket_peaks(samples: &[f32], buckets: usize) -> Vec<f32> {
    if samples.is_empty() || buckets == 0 {
        return vec![];
    }
    let n = buckets.min(samples.len());
    (0..n)
        .map(|i| {
            let a = i * samples.len() / n;
            let b = ((i + 1) * samples.len() / n).max(a + 1);
            samples[a..b].iter().fold(0f32, |m, x| m.max(x.abs())).min(1.0)
        })
        .collect()
}

#[derive(Deserialize, Clone, Debug)]
pub struct MixPart {
    pub path: String,
    /// 0 = silent, 1 = as separated
    pub gain: f32,
}

#[derive(Deserialize, Clone, Debug)]
pub struct ExportPart {
    pub path: String,
    /// shown name, e.g. "เสียงร้อง" - the file name in "separate" mode
    pub label: String,
    /// 0 = silent, 1 = as separated (used by "mix")
    pub gain: f32,
}

#[derive(Deserialize, Clone, Debug)]
pub struct ExportRequest {
    pub parts: Vec<ExportPart>,
    /// "mix" = one file at the chosen volumes; "separate" = one file per part, each at full level
    pub mode: String,
    /// "wav" or "mp3"
    pub format: String,
    /// save folder
    pub dir: String,
    pub title: String,
}

/// FFmpeg filter that scales each input and adds them up (no auto level change, so all parts
/// at 100% gives back the original song).
pub fn mix_filter(gains: &[f32]) -> String {
    let mut f = String::new();
    for (i, g) in gains.iter().enumerate() {
        f += &format!("[{i}:a]volume={g:.3}[a{i}];");
    }
    for i in 0..gains.len() {
        f += &format!("[a{i}]");
    }
    f + &format!("amix=inputs={}:normalize=0:duration=longest[out]", gains.len())
}

/// Saves the separated song: one mixed file, or a folder with a file per part.
/// Returns what was made (the file, or the folder).
pub fn export(tools: &Tools, req: &ExportRequest) -> Result<String, String> {
    let mp3 = req.format == "mp3";
    let ext = if mp3 { "mp3" } else { "wav" };
    let dir = Path::new(&req.dir);
    std::fs::create_dir_all(dir).map_err(|e| format!("สร้างโฟลเดอร์ไม่ได้: {e}"))?;
    let title = safe_file_name(&req.title);
    if req.mode == "mix" {
        let parts: Vec<&ExportPart> = req.parts.iter().filter(|p| p.gain > 0.001).collect();
        if parts.is_empty() {
            return Err("ปิดเสียงทุกส่วนอยู่ — เปิดอย่างน้อย 1 ส่วนก่อนดาวน์โหลด".into());
        }
        let out = unique_file(dir, &format!("{title} (มิกซ์)"), ext);
        let mut c = ffmpeg(tools)?;
        c.args(["-v", "error", "-y"]);
        for p in &parts {
            c.arg("-i").arg(&p.path);
        }
        let gains: Vec<f32> = parts.iter().map(|p| p.gain.min(2.0)).collect();
        c.args(["-filter_complex", &mix_filter(&gains), "-map", "[out]"]);
        c.args(if mp3 { ["-c:a", "libmp3lame", "-b:a", "320k"].as_slice() } else { ["-c:a", "pcm_f32le"].as_slice() });
        let r = c.arg(&out).output().map_err(|e| e.to_string())?;
        if !r.status.success() {
            let _ = std::fs::remove_file(&out);
            return Err(format!("รวมเสียงไม่สำเร็จ: {}", last_error(&String::from_utf8_lossy(&r.stderr))));
        }
        return Ok(out.to_string_lossy().into_owned());
    }
    if req.parts.is_empty() {
        return Err("ยังไม่ได้เลือกส่วนที่จะดาวน์โหลด".into());
    }
    let folder = unique_dir(dir, &format!("{title} (แยกเสียง)"));
    std::fs::create_dir_all(&folder).map_err(|e| format!("สร้างโฟลเดอร์ไม่ได้: {e}"))?;
    let made = (|| -> Result<(), String> {
        for p in &req.parts {
            let out = folder.join(format!("{}.{ext}", safe_file_name(&p.label)));
            if mp3 {
                to_mp3(tools, Path::new(&p.path), &out)?;
            } else {
                std::fs::copy(&p.path, &out).map_err(|e| format!("บันทึกไฟล์ไม่ได้: {e}"))?;
            }
        }
        Ok(())
    })();
    if let Err(e) = made {
        let _ = std::fs::remove_dir_all(&folder);
        return Err(e);
    }
    Ok(folder.to_string_lossy().into_owned())
}

pub(crate) fn unique_file(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    (1..).map(|i| dir.join(if i == 1 { format!("{stem}.{ext}") } else { format!("{stem} ({i}).{ext}") })).find(|p| !p.exists()).unwrap()
}

pub(crate) fn safe_file_name(s: &str) -> String {
    let t: String = s.chars().map(|c| if "<>:\"/\\|?*".contains(c) || c.is_control() { ' ' } else { c }).collect();
    let t = t.trim().trim_end_matches('.').trim().to_string();
    let t: String = t.chars().take(80).collect();
    if t.is_empty() { "เพลง".into() } else { t }
}

pub(crate) fn unique_dir(parent: &Path, name: &str) -> PathBuf {
    let first = parent.join(name);
    if !first.exists() {
        return first;
    }
    (2..).map(|i| parent.join(format!("{name} ({i})"))).find(|p| !p.exists()).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeline_peaks_and_mix_filter() {
        assert_eq!(bucket_peaks(&[0.1, -0.5, 0.2, 0.3], 2), vec![0.5, 0.3]);
        assert_eq!(bucket_peaks(&[0.2, 2.0], 5), vec![0.2, 1.0], "never more buckets than samples, capped at 1");
        assert!(bucket_peaks(&[], 10).is_empty());
        assert_eq!(
            mix_filter(&[1.0, 0.5]),
            "[0:a]volume=1.000[a0];[1:a]volume=0.500[a1];[a0][a1]amix=inputs=2:normalize=0:duration=longest[out]"
        );
    }

    #[test]
    fn modes_cover_every_source_once() {
        for (m, n) in [(Mode::Two, 4), (Mode::Four, 4), (Mode::Six, 6)] {
            let mut seen: Vec<usize> = m.outputs().iter().flat_map(|o| o.sources.iter().copied()).collect();
            seen.sort();
            assert_eq!(seen, (0..n).collect::<Vec<_>>(), "{m:?}");
        }
        assert_eq!(Mode::Six.model(), "htdemucs_6s");
        assert_eq!(safe_file_name("a/b: c?."), "a b  c");
        assert_eq!(safe_file_name("   "), "เพลง");
        let mix = [vec![0.5f32, -0.2, 0.1], vec![0.3f32, 0.0, -0.4]];
        assert!(adds_up(&[vec![0.49, -0.21, 0.1], vec![0.3, 0.01, -0.39]], [&mix[0], &mix[1]]));
        assert!(!adds_up(&[vec![50.0, 1.0, 9.0], vec![0.3, 0.0, -0.4]], [&mix[0], &mix[1]]));
        assert!(!adds_up(&[vec![f32::NAN, 0.0, 0.0], vec![0.0; 3]], [&mix[0], &mix[1]]));
    }

    /// BK_JOB=<link> BK_PACK=<pack dir> cargo test --release live_stem_job -- --ignored --nocapture
    /// the whole queued job: download the link, split (2 parts), MP3 files in a "(แยกเสียง)" folder
    #[test]
    #[ignore]
    fn live_stem_job() {
        let url = std::env::var("BK_JOB").expect("BK_JOB");
        let mut tools = crate::downloader::find_tools(None);
        let bin = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin");
        tools.ffmpeg_dir = Some(bin.clone());
        tools.ytdlp = bin.join("yt-dlp.exe");
        tools.deno = Some(bin.join("deno.exe"));
        let dir = std::env::temp_dir().join("bk-stem-job");
        let _ = std::fs::remove_dir_all(&dir);
        let req = StemRequest { source: url, mode: Mode::Two, format: String::new(), dir: String::new(), title: String::new() };
        let mut engine = None;
        let p = run(&tools, &req, &mut engine, &|p| eprint!("\r{} {:.0}%      ", p.state, p.percent.unwrap_or(0.0)), &|| false);
        println!("\n{} {:?} {:?}", p.state, p.message, p.folder);
        assert_eq!(p.state, "done");
        for f in &p.files {
            let len = std::fs::metadata(&f.path).unwrap().len();
            println!("{} ({}) {} bytes", f.label, f.path, len);
            assert!(f.path.ends_with(".wav") && len > 10_000);
        }
        let folder = p.folder.unwrap();
        assert!(folder.ends_with("(แยกเสียง)"));
        // timeline outline + "ดาวน์โหลด": one mix (vocals 30%) and separate files
        let pk = peaks(&tools, Path::new(&p.files[0].path), 1200).unwrap();
        assert_eq!(pk.len(), 1200);
        assert!(pk.iter().any(|v| *v > 0.1));
        let parts: Vec<ExportPart> = p.files.iter().zip([0.3, 1.0]).map(|(f, g)| ExportPart { path: f.path.clone(), label: f.label.clone(), gain: g }).collect();
        let save = dir.join("saved");
        let mix = export(&tools, &ExportRequest { parts: parts.clone(), mode: "mix".into(), format: "mp3".into(), dir: save.to_string_lossy().into(), title: p.title.clone().unwrap() }).unwrap();
        println!("mix: {mix} {} bytes", std::fs::metadata(&mix).unwrap().len());
        assert!(mix.ends_with("(มิกซ์).mp3") && std::fs::metadata(&mix).unwrap().len() > 1_000_000);
        let sep = export(&tools, &ExportRequest { parts, mode: "separate".into(), format: "wav".into(), dir: save.to_string_lossy().into(), title: p.title.clone().unwrap() }).unwrap();
        let names: Vec<String> = std::fs::read_dir(&sep).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        println!("separate: {sep} {names:?}");
        assert!(names.contains(&"เสียงร้อง.wav".to_string()) && names.len() == 2);
        assert!(folder.starts_with(&*work_root().to_string_lossy()), "parts wait in the work folder");
        discard(&folder);
        assert!(!Path::new(&folder).exists());
    }

    /// BK_STEMS=<audio file> cargo test live_stems -- --ignored --nocapture
    /// needs the pack in target/debug/models (or BK_PACK) and ffmpeg in src-tauri/bin
    #[test]
    #[ignore]
    fn live_stems() {
        let file = std::env::var("BK_STEMS").expect("BK_STEMS");
        let pack = std::env::var("BK_PACK").map(PathBuf::from).unwrap_or_else(|_| pack_dir().unwrap());
        let mut tools = crate::downloader::find_tools(None);
        tools.ffmpeg_dir = Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin")); // release tests skip the dev folder
        let (l, r) = decode(&tools, Path::new(&file)).unwrap();
        println!("decoded {:.1}s", l.len() as f64 / SAMPLE_RATE as f64);
        let mode = match std::env::var("BK_MODE").as_deref() {
            Ok("six") => Mode::Six,
            _ => Mode::Four,
        };
        let device = if std::env::var("BK_CPU").is_ok() { Device::Cpu } else { Device::Gpu };
        let mut e = Engine::load(&pack, mode.model(), device).unwrap();
        let out_dir = std::env::temp_dir().join("bk-stems-test");
        let _ = std::fs::remove_dir_all(&out_dir);
        std::fs::create_dir_all(&out_dir).unwrap();
        let outputs = mode.outputs();
        let mut writers: Vec<_> = outputs.iter().map(|o| wav_writer(&out_dir.join(format!("{}.wav", o.name))).unwrap()).collect();
        let t = Instant::now();
        separate(&mut e, &l, &r, &outputs, &mut writers, &|p| eprint!("\r{:?} {:.0}% ", p.device, p.percent.unwrap_or(0.0)), &|| false).unwrap();
        finish(writers).unwrap();
        println!("\n{:?}: {:.1}s for {:.1}s of audio -> {}", e.device, t.elapsed().as_secs_f64(), l.len() as f64 / SAMPLE_RATE as f64, out_dir.display());
    }
}
