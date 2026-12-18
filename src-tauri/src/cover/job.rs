//! An AI Cover job: song (link or file) -> vocals + music (แยกเสียง's model) -> vocals sung
//! by the chosen voice -> mixed back over the music. One job at a time (it takes the whole
//! graphics card). Files go to "<save folder>\AI Cover".

use super::engine::{self, Shared, Voice};
use super::library;
use super::voice::Template;
use super::CANCELLED;
use crate::downloader::Tools;
use crate::stems::{self, engine::Device, Mode, PackFile};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter};

/// ContentVec (fairseq hubert_base → ONNX, weights stored fp16) and RMVPE (mel inside the
/// graph, weights fp16), both from RVC's official release (MIT). Built by tools/rvc/export_pack.py.
pub const SHARED: [PackFile; 2] = [
    ("contentvec.onnx", 189_547_944, "70fddc3a2613b8fd061c8ce982a337d94047e552c3356a3f9432989eec7a401e"),
    ("rmvpe.onnx", 183_196_145, "276f78c0fc879d24f3517d71cd03af8b229508906a190e35bec4d9f7fd9d5c0c"),
];

/// Everything a cover needs: แยกเสียง's 2-part model + runtime, and the two shared models.
/// The key of a song file on this computer (first 4 minutes), for the key control.
pub fn song_key(tools: &Tools, file: &Path) -> Result<Option<super::key::SongKey>, String> {
    let sr = 22050;
    let x = decode_mono(tools, file, sr, Some(240))?;
    Ok(super::key::detect(&x, sr as usize))
}

/// Where finished covers go.
pub fn out_dir() -> PathBuf {
    PathBuf::from(crate::settings::load().save_dir).join("AI Cover")
}

pub fn files() -> Vec<PackFile> {
    let mut v = stems::needed(Mode::Two);
    v.extend(SHARED);
    v
}

#[derive(Clone, Debug, Deserialize)]
pub struct CoverRequest {
    /// a link (downloaded first) or a file on this computer
    pub source: String,
    pub voice: String,
    /// the song's key change in semitones (−6..6): moves the music and the vocals together
    #[serde(default)]
    pub key: f32,
    /// how far the vocals go from the original singer, in semitones (−12..12); the music follows
    /// by whatever is left over from a whole octave, so the two stay in one key
    #[serde(default)]
    pub range: Option<i32>,
    /// the first version of the range control: whole octaves only (read when `range` is missing)
    #[serde(default)]
    pub octave: i32,
    #[serde(default)]
    pub title: String,
    /// vocal effects preset ("" / "none" = none) and how wet (0..2, 1 = as the preset)
    #[serde(default)]
    pub fx: String,
    #[serde(default = "one")]
    pub amount: f32,
}

fn one() -> f32 {
    1.0
}

impl CoverRequest {
    /// the vocals' move from the original singer (−12..12)
    pub fn range(&self) -> i32 {
        self.range.unwrap_or(12 * self.octave.clamp(-1, 1)).clamp(-12, 12)
    }
    pub fn music_shift(&self) -> f32 {
        let r = self.range();
        let octaves = (r as f32 / 12.0).round() as i32;
        self.key.clamp(-6.0, 6.0) + (r - 12 * octaves) as f32
    }
    pub fn vocal_shift(&self) -> f32 {
        self.key.clamp(-6.0, 6.0) + self.range() as f32
    }
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct Progress {
    pub id: u64,
    /// queued | pack | fetching | decoding | separating | content | pitch | voice | mixing | done | error | cancelled
    pub state: String,
    pub percent: Option<f64>,
    pub device: Option<Device>,
    pub message: Option<String>,
    pub title: Option<String>,
    pub voice: Option<String>,
    /// the finished song and the new vocals alone
    pub cover: Option<String>,
    pub vocals: Option<String>,
    /// the song's key, once known (for the key control: "G → A")
    pub key: Option<super::key::SongKey>,
}

fn stage(s: &str, pct: Option<f64>) -> Progress {
    Progress { state: s.into(), percent: pct.map(|p| p.clamp(0.0, 100.0)), ..Default::default() }
}

/// Root-mean-square level.
pub fn rms(x: &[f32]) -> f32 {
    if x.is_empty() {
        return 0.0;
    }
    (x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len() as f64).sqrt() as f32
}

/// Gain that brings the new vocals to the original vocals' level (never more than ×4, so a
/// near-silent result isn't pumped into noise).
pub fn level_gain(original: f32, new: f32) -> f32 {
    if new <= 1e-6 || original <= 1e-6 {
        return 1.0;
    }
    (original / new).clamp(0.25, 4.0)
}

/// ffmpeg arguments: music (44.1 kHz stereo wav, moved `shift` semitones) + vocals (mono,
/// voice rate) -> mp3.
#[cfg(test)]
pub fn mix_args(music: &Path, vocals: &Path, out: &Path, shift: f32) -> Vec<String> {
    mix_args_fx(music, vocals, out, shift, None, None)
}

/// The same, with the vocals going through an effects `plan` first; a plan with reverb reads
/// its impulse from `ir` as the third input ("[2:a]").
pub fn mix_args_fx(music: &Path, vocals: &Path, out: &Path, shift: f32, fx: Option<&super::fx::Plan>, ir: Option<&Path>) -> Vec<String> {
    let (pre, m) = if shift.abs() < 0.01 {
        (String::new(), "[0:a]")
    } else {
        (format!("[0:a]rubberband=pitch={:.6}:pitchq=quality[mu];", 2f64.powf(shift as f64 / 12.0)), "[mu]")
    };
    let (vocal, v) = match fx {
        Some(p) => (format!("[1:a]aresample=44100,pan=stereo|c0=c0|c1=c0[vin];{};", p.graph), "[vout]"),
        None => ("[1:a]aresample=44100,pan=stereo|c0=c0|c1=c0[v];".to_string(), "[v]"),
    };
    let mut a: Vec<String> = vec![
        "-v".into(), "error".into(), "-y".into(),
        "-i".into(), music.to_string_lossy().into_owned(),
        "-i".into(), vocals.to_string_lossy().into_owned(),
    ];
    if let (Some(p), Some(ir)) = (fx, ir) {
        if p.reverb.is_some() {
            a.extend(["-i".into(), ir.to_string_lossy().into_owned()]);
        }
    }
    a.extend([
        "-filter_complex".into(),
        format!("{pre}{vocal}{m}{v}amix=inputs=2:duration=first:normalize=0,alimiter=limit=0.98[m]"),
        "-map".into(), "[m]".into(),
        "-c:a".into(), "libmp3lame".into(), "-b:a".into(), "320k".into(),
        out.to_string_lossy().into_owned(),
    ]);
    a
}

/// A voice's sample with preset `fx` on it, as a file the page can play; "none" gives the
/// sample itself. Older previews are removed.
pub fn fx_preview(tools: &Tools, root: &Path, voice: &str, fx: &str, amount: f32) -> Result<String, String> {
    let meta = library::read_meta(root, voice)?;
    let sample = library::dir(root, voice).map(|d| d.join(&meta.sample)).filter(|p| !meta.sample.is_empty() && p.is_file());
    let sample = sample.ok_or("ยังไม่มีตัวอย่างของเสียงนี้ ทำ AI Cover ด้วยเสียงนี้สักเพลงก่อน แล้วจะฟังตัวอย่างเอฟเฟกต์ได้")?;
    let Some(plan) = super::fx::plan(fx, amount, "[1:a]") else {
        return Ok(sample.to_string_lossy().into_owned());
    };
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = super::fx::preview_root();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    for old in std::fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten() {
        if old.file_name().to_string_lossy().starts_with("fx-") {
            let _ = std::fs::remove_file(old.path());
        }
    }
    let ir = plan.reverb.map(|(rt60, pre)| (dir.join(format!("ir-{rt60}-{pre}.wav")), rt60, pre));
    if let Some((p, rt60, pre)) = &ir {
        if !p.is_file() {
            super::fx::write_impulse(p, *rt60, *pre, 44100)?;
        }
    }
    let out = dir.join(format!("fx-{}-{}.mp3", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let args = super::fx::preview_args(&sample, ir.as_ref().map(|i| i.0.as_path()), &plan, &out);
    let r = stems::ffmpeg(tools)?.args(args).output().map_err(|e| format!("เปิด FFmpeg ไม่ได้: {e}"))?;
    if !out.is_file() {
        return Err(format!("ทำตัวอย่างไม่ได้: {}", String::from_utf8_lossy(&r.stderr).lines().last().unwrap_or("").trim()));
    }
    Ok(out.to_string_lossy().into_owned())
}

pub struct CoverQueue {
    tx: Mutex<Sender<(u64, CoverRequest)>>,
    next: AtomicU64,
    cancelled: Arc<Mutex<HashSet<u64>>>,
    app: AppHandle,
}

fn emit(app: &AppHandle, p: Progress) {
    let _ = app.emit("cover-job", p);
}

/// Models kept loaded between jobs.
#[derive(Default)]
struct Loaded {
    stems: Option<stems::engine::Engine>,
    shared: Option<Shared>,
    voice: Option<(String, Voice)>,
}

impl CoverQueue {
    pub fn new(app: AppHandle, tools: Arc<std::sync::RwLock<Tools>>) -> Self {
        let (tx, rx) = channel::<(u64, CoverRequest)>();
        let cancelled = Arc::new(Mutex::new(HashSet::new()));
        let (c2, app2) = (cancelled.clone(), app.clone());
        std::thread::spawn(move || {
            let mut loaded = Loaded::default();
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
                let temp = std::env::temp_dir().join(format!("bosskung-cover-{}-{id}", std::process::id()));
                let r = run(&tools, &req, &mut loaded, &report, &stop, &temp, &out_dir(), &library::root());
                let _ = std::fs::remove_dir_all(&temp);
                let mut done = match r {
                    Ok(p) => p,
                    Err(e) if e == CANCELLED => stage("cancelled", None),
                    Err(e) => Progress { state: "error".into(), message: Some(e), ..Default::default() },
                };
                done.id = id;
                if done.title.is_none() && !req.title.is_empty() {
                    done.title = Some(req.title.clone());
                }
                if let Some(parent) = done.cover.as_deref().and_then(|c| Path::new(c).parent()) {
                    // the save folder may have changed since start: let the page play from it
                    use tauri::Manager as _;
                    let _ = app2.asset_protocol_scope().allow_directory(parent, false);
                }
                notify(&app2, &done);
                emit(&app2, done);
            }
        });
        CoverQueue { tx: Mutex::new(tx), next: AtomicU64::new(1), cancelled, app }
    }

    pub fn start(&self, req: CoverRequest) -> u64 {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        emit(&self.app, Progress { id, state: "queued".into(), ..Default::default() });
        let _ = self.tx.lock().unwrap().send((id, req));
        id
    }

    pub fn cancel(&self, id: u64) {
        self.cancelled.lock().unwrap().insert(id);
    }
}

fn notify(app: &AppHandle, p: &Progress) {
    use tauri::Manager as _;
    use tauri_plugin_notification::NotificationExt;
    let name = p.title.clone().unwrap_or_default();
    let (head, body) = match p.state.as_str() {
        "done" => ("AI Cover เสร็จแล้ว", format!("{name} — ฟังได้ในแท็บ AI Cover")),
        "error" => ("AI Cover ไม่สำเร็จ", format!("{name} — {}", p.message.clone().unwrap_or_default())),
        _ => return,
    };
    if !crate::settings::load().notify || app.get_webview_window("main").and_then(|w| w.is_focused().ok()).unwrap_or(false) {
        return;
    }
    let _ = app.notification().builder().title(head).body(body).show();
}

/// `f` on the graphics card; if that fails (driver, memory) once more on the processor.
fn gpu_then_cpu<T>(mut f: impl FnMut(Device) -> Result<T, String>) -> Result<T, String> {
    match f(Device::Gpu) {
        Err(e) if e != CANCELLED => f(Device::Cpu),
        r => r,
    }
}

/// 16 kHz mono float samples of any audio file.
fn decode16(tools: &Tools, file: &Path) -> Result<Vec<f32>, String> {
    decode_mono(tools, file, 16000, None)
}

/// Mono float samples at `sr`, at most `max_secs` of them.
fn decode_mono(tools: &Tools, file: &Path, sr: u32, max_secs: Option<u32>) -> Result<Vec<f32>, String> {
    let mut c = stems::ffmpeg(tools)?;
    c.args(["-v", "error", "-i"]).arg(file);
    if let Some(t) = max_secs {
        c.args(["-t", &t.to_string()]);
    }
    let out = c
        .args(["-vn", "-ac", "1", "-ar", &sr.to_string(), "-f", "f32le", "-"])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err("อ่านเสียงร้องไม่ได้".into());
    }
    Ok(out.stdout.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect())
}

fn write_wav(path: &Path, samples: &[f32], sr: u32) -> Result<(), String> {
    let spec = hound::WavSpec { channels: 1, sample_rate: sr, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut w = hound::WavWriter::create(path, spec).map_err(|e| format!("เขียนไฟล์ไม่ได้: {e}"))?;
    for s in samples {
        w.write_sample(*s).map_err(|e| e.to_string())?;
    }
    w.finalize().map_err(|e| e.to_string())
}

#[allow(clippy::too_many_arguments)]
fn run(tools: &Tools, req: &CoverRequest, loaded: &mut Loaded, report: &dyn Fn(Progress), stop: &dyn Fn() -> bool, temp: &Path, dir: &Path, root: &Path) -> Result<Progress, String> {
    let meta = library::read_meta(root, &req.voice)?;
    let vdir = library::dir(root, &req.voice).ok_or("ไม่พบเสียงนี้")?;
    let pack = stems::ensure_files(files(), &|p| report(stage("pack", Some(p))))?;
    if stop() {
        return Err(CANCELLED.into());
    }
    std::fs::create_dir_all(temp).map_err(|e| e.to_string())?;

    // 1) the song
    let is_link = req.source.starts_with("http://") || req.source.starts_with("https://");
    let input = if is_link {
        report(stage("fetching", None));
        stems::fetch_audio(tools, &req.source, temp, &|p| report(stage("fetching", p.percent)), stop)?
    } else {
        PathBuf::from(&req.source)
    };
    if !input.is_file() {
        return Err("ไม่พบไฟล์เพลง".into());
    }
    let title = if req.title.trim().is_empty() {
        input.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "เพลง".into())
    } else {
        req.title.clone()
    };
    report(Progress { title: Some(title.clone()), voice: Some(meta.name.clone()), ..stage("decoding", None) });
    let (l, r) = stems::decode(tools, &input)?;
    if l.len() < stems::dsp::SAMPLE_RATE as usize {
        return Err("ไฟล์นี้ไม่มีเสียง หรือสั้นเกินไป".into());
    }
    let mono: Vec<f32> = l.iter().zip(&r).map(|(a, b)| (a + b) * 0.5).collect();
    let song_key = super::key::detect(&mono, stems::dsp::SAMPLE_RATE as usize);
    drop(mono);
    let base = |s: &str| Progress { title: Some(title.clone()), voice: Some(meta.name.clone()), key: song_key, ..stage(s, None) };
    report(base("decoding"));

    // 2) vocals / music
    let outputs = Mode::Two.outputs();
    let wavs: Vec<PathBuf> = outputs.iter().map(|o| temp.join(format!("{}.wav", o.name))).collect();
    let sep_report = |p: stems::Progress| report(Progress { percent: p.percent, device: p.device, ..base("separating") });
    gpu_then_cpu(|device| {
        if loaded.stems.as_ref().map(|e| e.device != device || e.model != Mode::Two.model()).unwrap_or(true) {
            loaded.stems = None;
            loaded.stems = Some(stems::engine::Engine::load(&pack, Mode::Two.model(), device)?);
        }
        let mut writers = wavs.iter().map(|p| stems::wav_writer(p)).collect::<Result<Vec<_>, _>>()?;
        let res = stems::separate(loaded.stems.as_mut().unwrap(), &l, &r, &outputs, &mut writers, &sep_report, stop);
        stems::finish(writers)?;
        if res.is_err() {
            loaded.stems = None;
        }
        res
    })?;
    drop((l, r));
    loaded.stems = None; // free the graphics card for the voice models

    // 3) the new voice
    let vocals16 = decode16(tools, &wavs[0])?;
    let progress = |s: &str, p: f64| {
        let state = match s {
            "voice" => "voice",
            "pitch" => "pitch",
            _ => "content",
        };
        report(Progress { percent: Some(p * 100.0), ..base(state) })
    };
    let mut sung = gpu_then_cpu(|device| {
        if loaded.shared.as_ref().map(|s| s.device != device).unwrap_or(true) {
            loaded.shared = None;
            loaded.shared = Some(Shared::load(&pack, device)?);
        }
        if loaded.voice.as_ref().map(|(id, _)| id != &req.voice).unwrap_or(true) || loaded.shared.as_ref().unwrap().device != device {
            loaded.voice = None;
            loaded.voice = Some((req.voice.clone(), Voice::load(&pack, &vdir, Template::read(&vdir)?, device)?));
        }
        let shared = loaded.shared.as_mut().unwrap();
        let voice = &mut loaded.voice.as_mut().unwrap().1;
        let r = engine::convert(shared, voice, &vocals16, req.vocal_shift(), stop, &progress);
        if r.is_err() {
            loaded.shared = None;
            loaded.voice = None;
        }
        r
    })?;
    let sr = loaded.voice.as_ref().map(|(_, v)| v.t.sr).unwrap_or(40000);
    let g = level_gain(rms(&vocals16), rms(&sung));
    sung.iter_mut().for_each(|s| *s *= g);

    // 4) mix and save
    report(base("mixing"));
    let vocals_wav = temp.join("new_vocals.wav");
    write_wav(&vocals_wav, &sung, sr as u32)?;
    std::fs::create_dir_all(dir).map_err(|e| format!("สร้างโฟลเดอร์ไม่ได้: {e}"))?;
    let name = stems::safe_file_name(&format!("{title} (AI Cover - {})", meta.name));
    let cover = stems::unique_file(dir, &name, "mp3");
    let plan = super::fx::plan(&req.fx, req.amount, "[2:a]");
    let ir = temp.join("reverb.wav");
    if let Some((rt60, pre)) = plan.as_ref().and_then(|p| p.reverb) {
        super::fx::write_impulse(&ir, rt60, pre, 44100)?;
    }
    let args = mix_args_fx(&wavs[1], &vocals_wav, &cover, req.music_shift(), plan.as_ref(), Some(&ir));
    let st = stems::ffmpeg(tools)?.args(args).status().map_err(|e| e.to_string())?;
    if !st.success() {
        return Err("รวมเสียงร้องกับดนตรีไม่สำเร็จ".into());
    }
    let vocals = stems::unique_file(dir, &stems::safe_file_name(&format!("{title} (เสียงร้อง AI - {})", meta.name)), "wav");
    std::fs::copy(&vocals_wav, &vocals).map_err(|e| e.to_string())?;

    // a 20 s sample for the voice card, from where the singing starts
    let first = sung.iter().position(|s| s.abs() > 0.05).unwrap_or(0) / sr * sr;
    let sample = temp.join("sample.mp3");
    let ok = stems::ffmpeg(tools)?
        .args(["-v", "error", "-y", "-ss", &format!("{}", first as f64 / sr as f64), "-t", "20", "-i"])
        .arg(&vocals_wav)
        .args(["-c:a", "libmp3lame", "-b:a", "128k"])
        .arg(&sample)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    library::used(root, &req.voice, req.key.clamp(-6.0, 6.0), req.range(), ok.then_some(sample.as_path()));

    Ok(Progress {
        key: song_key,
        state: "done".into(),
        percent: Some(100.0),
        title: Some(title),
        voice: Some(meta.name),
        cover: Some(cover.to_string_lossy().into_owned()),
        vocals: Some(vocals.to_string_lossy().into_owned()),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_vocals_are_brought_to_the_old_level() {
        assert_eq!(level_gain(0.2, 0.1), 2.0);
        assert_eq!(level_gain(0.1, 0.2), 0.5);
        assert_eq!(level_gain(0.5, 0.01), 4.0); // capped
        assert_eq!(level_gain(0.0, 0.3), 1.0);
        assert_eq!(level_gain(0.3, 0.0), 1.0);
        assert!((rms(&[0.5, -0.5, 0.5, -0.5]) - 0.5).abs() < 1e-6);
        assert_eq!(rms(&[]), 0.0);
    }

    #[test]
    fn vocals_go_where_asked_and_the_music_follows_to_stay_in_key() {
        let r = |key: f32, range: i32| CoverRequest { source: String::new(), voice: String::new(), key, octave: 0, range: Some(range), title: String::new(), fx: String::new(), amount: 1.0 };
        let both = |q: CoverRequest| (q.vocal_shift(), q.music_shift());
        assert_eq!(both(r(2.0, 0)), (2.0, 2.0)); // song key: everything moves
        assert_eq!(both(r(0.0, 12)), (12.0, 0.0)); // whole octave: music untouched
        assert_eq!(both(r(0.0, 10)), (10.0, -2.0)); // 10 up: music down 2, an octave apart
        assert_eq!(both(r(0.0, -9)), (-9.0, 3.0));
        assert_eq!(both(r(0.0, 5)), (5.0, 5.0)); // nearer no octave: all move together
        assert_eq!(both(r(1.0, 10)), (11.0, -1.0));
        for k in -6..=6 {
            for g in -12..=12 {
                let (v, m) = both(r(k as f32, g));
                assert_eq!((v - m).rem_euclid(12.0), 0.0, "key {k} range {g}");
                assert_eq!(v, (k + g) as f32);
            }
        }
        // out of range values are kept to −6..6 and −12..12
        assert_eq!(both(r(9.0, 30)), (18.0, 6.0));
        // the first split version sent whole octaves; older still sent only the key
        let oct: CoverRequest = serde_json::from_str(r#"{"source":"a","voice":"b","key":1,"octave":1}"#).unwrap();
        assert_eq!(both(oct), (13.0, 1.0));
        let old: CoverRequest = serde_json::from_str(r#"{"source":"a","voice":"b","key":1}"#).unwrap();
        assert_eq!(both(old), (1.0, 1.0));
    }

    #[test]
    fn music_is_shifted_only_when_the_song_key_changes() {
        let f = |shift: f32| {
            let a = mix_args(Path::new("m.wav"), Path::new("v.wav"), Path::new("out.mp3"), shift);
            a[a.iter().position(|x| x == "-filter_complex").unwrap() + 1].clone()
        };
        assert!(!f(0.0).contains("rubberband"));
        let up = f(2.0);
        assert!(up.contains("[0:a]rubberband=pitch=1.122462:pitchq=quality[mu]"), "{up}");
        assert!(up.contains("[mu][v]amix"));
        assert!(f(-12.0).contains("pitch=0.500000"));
    }

    #[test]
    fn vocal_effects_run_between_the_vocals_and_the_mix_with_the_impulse_as_third_input() {
        let plan = super::super::fx::plan("pop", 1.0, "[2:a]").unwrap();
        let a = mix_args_fx(Path::new("m.wav"), Path::new("v.wav"), Path::new("out.mp3"), 0.0, Some(&plan), Some(Path::new("ir.wav")));
        assert_eq!(&a[3..9], ["-i", "m.wav", "-i", "v.wav", "-i", "ir.wav"]);
        let f = &a[a.iter().position(|x| x == "-filter_complex").unwrap() + 1];
        assert!(f.contains("pan=stereo|c0=c0|c1=c0[vin];[vin]highpass"), "{f}");
        assert!(f.contains("[vout]amix=inputs=2") || f.contains("[0:a][vout]amix"), "{f}");
        // without reverb there is no third input
        let dry = super::super::fx::plan("pop", 0.0, "[2:a]").unwrap();
        let a = mix_args_fx(Path::new("m.wav"), Path::new("v.wav"), Path::new("out.mp3"), 0.0, Some(&dry), Some(Path::new("ir.wav")));
        assert_eq!(a.iter().filter(|x| *x == "-i").count(), 2);
        // the request: no fx field = no effects, amount defaults to as the preset
        let old: CoverRequest = serde_json::from_str(r#"{"source":"a","voice":"b"}"#).unwrap();
        assert_eq!((old.fx.as_str(), old.amount), ("", 1.0));
    }

    #[test]
    fn mix_puts_mono_vocals_in_both_ears_over_the_music() {
        let a = mix_args(Path::new("m.wav"), Path::new("v.wav"), Path::new("out.mp3"), 0.0);
        let f = &a[a.iter().position(|x| x == "-filter_complex").unwrap() + 1];
        assert!(f.contains("pan=stereo|c0=c0|c1=c0") && f.contains("amix=inputs=2:duration=first:normalize=0"));
        assert_eq!(a.last().unwrap(), "out.mp3");
        assert_eq!(&a[3..7], ["-i", "m.wav", "-i", "v.wav"]);
    }

    #[test]
    fn previewing_needs_a_sample_and_none_plays_it_dry() {
        let root = std::env::temp_dir().join(format!("bk-fxprev-{}", std::process::id()));
        let tools = crate::downloader::find_tools(None);
        std::fs::create_dir_all(root.join("v1-a")).unwrap();
        library::write_meta(&root, &library::Meta { id: "v1-a".into(), name: "ก".into(), ..Default::default() }).unwrap();
        let e = fx_preview(&tools, &root, "v1-a", "pop", 1.0).unwrap_err();
        assert!(e.contains("ยังไม่มีตัวอย่าง"), "{e}");
        std::fs::write(root.join("v1-a").join("sample-1.mp3"), b"mp3").unwrap();
        library::write_meta(&root, &library::Meta { id: "v1-a".into(), name: "ก".into(), sample: "sample-1.mp3".into(), ..Default::default() }).unwrap();
        let dry = fx_preview(&tools, &root, "v1-a", "none", 1.0).unwrap();
        assert!(dry.ends_with("sample-1.mp3"), "{dry}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The preview on a real sample: BK_SAMPLE (an mp3), BK_FFMPEG_DIR.
    #[test]
    #[ignore]
    fn preview_a_real_sample() {
        let root = std::env::temp_dir().join(format!("bk-fxprev-real-{}", std::process::id()));
        std::fs::create_dir_all(root.join("v1-a")).unwrap();
        std::fs::copy(std::env::var("BK_SAMPLE").unwrap(), root.join("v1-a").join("sample-1.mp3")).unwrap();
        library::write_meta(&root, &library::Meta { id: "v1-a".into(), name: "ก".into(), sample: "sample-1.mp3".into(), ..Default::default() }).unwrap();
        let mut tools = crate::downloader::find_tools(None);
        tools.ffmpeg_dir = Some(PathBuf::from(std::env::var("BK_FFMPEG_DIR").unwrap()));
        for fx in ["pop", "luktung", "hall", "hiphop"] {
            let t = std::time::Instant::now();
            let out = fx_preview(&tools, &root, "v1-a", fx, 1.0).unwrap();
            let n = std::fs::metadata(&out).unwrap().len();
            println!("{fx}: {out} {n} bytes in {:?}", t.elapsed());
            assert!(n > 10_000);
        }
    }

    /// The whole job on a real song: BK_PACK (all pack files), BK_PTH (an RVC .pth), BK_SONG.
    /// Writes into a temp folder and prints where.
    #[test]
    #[ignore]
    fn cover_a_song() {
        let pack = std::env::var("BK_PACK").unwrap();
        let tmp = std::env::temp_dir().join(format!("bk-cover-e2e-{}", std::process::id()));
        let root = tmp.join("voices");
        let out = tmp.join("out");
        let card = library::import(&root, Path::new(&std::env::var("BK_PTH").unwrap()), "ทดสอบ", None).unwrap();
        let mut tools = crate::downloader::find_tools(None);
        if let Ok(d) = std::env::var("BK_FFMPEG_DIR") {
            tools.ffmpeg_dir = Some(PathBuf::from(d));
        }
        std::env::set_var("BK_PACK", &pack);
        let key = std::env::var("BK_KEY").ok().and_then(|k| k.parse().ok()).unwrap_or(0.0);
        let range = std::env::var("BK_RANGE").ok().and_then(|k| k.parse().ok());
        let req = CoverRequest { source: std::env::var("BK_SONG").unwrap(), voice: card.meta.id.clone(), key, octave: 0, range, title: String::new(), fx: std::env::var("BK_FX").unwrap_or_default(), amount: 1.0 };
        let mut loaded = Loaded::default();
        let t0 = std::time::Instant::now();
        let last = std::sync::Mutex::new(String::new());
        let report = |p: Progress| {
            let s = format!("{} {:?} {:?}", p.state, p.percent.map(|x| x as i64), p.device);
            let mut l = last.lock().unwrap();
            if p.state != l.split(' ').next().unwrap_or("") {
                eprintln!("  {:>6.1}s {s}", t0.elapsed().as_secs_f32());
            }
            *l = s;
        };
        let done = run(&tools, &req, &mut loaded, &report, &|| false, &tmp.join("work"), &out, &root).unwrap();
        eprintln!("done in {:?}: {:?} / {:?}", t0.elapsed(), done.cover, done.vocals);
        let m = library::read_meta(&root, &card.meta.id).unwrap();
        assert_eq!(m.uses, 1);
        assert!(!m.sample.is_empty());
        assert!(Path::new(done.cover.as_ref().unwrap()).metadata().unwrap().len() > 10_000);
    }

    #[test]
    fn the_pack_includes_separation_and_both_shared_models() {
        let names: Vec<&str> = files().iter().map(|f| f.0).collect();
        for n in ["onnxruntime.dll", "DirectML.dll", "htdemucs.onnx", "contentvec.onnx", "rmvpe.onnx"] {
            assert!(names.contains(&n), "{n}");
        }
    }
}
