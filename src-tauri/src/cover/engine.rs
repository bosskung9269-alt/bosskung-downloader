//! Runs the three AI Cover models with ONNX Runtime (graphics card through DirectML when it
//! works, else the processor): ContentVec (what is sung), RMVPE (the melody) and the voice.

use super::dsp::{self, Window, FPS, SR16};
use super::voice::Template;
use crate::stems::engine::{session, Device};
use ort::session::Session;
use ort::value::Tensor;
use std::path::Path;

/// ContentVec frame = 320 samples at 16 kHz (50 per second).
const CV_HOP: usize = 320;
/// RMVPE frame = 160 samples; its network needs a multiple of 32 frames.
const PITCH_HOP: usize = 160;

pub struct Shared {
    content: Session,
    pitch: Session,
    pub device: Device,
}

impl Shared {
    pub fn load(pack: &Path, device: Device) -> Result<Shared, String> {
        Ok(Shared {
            content: session(pack, &pack.join("contentvec.onnx"), device)?,
            pitch: session(pack, &pack.join("rmvpe.onnx"), device)?,
            device,
        })
    }

    /// ContentVec features at 100 frames/s (each 50/s frame repeated, as RVC does):
    /// `dim` 768 for v2 voices, 256 for v1. Long songs go 30 s at a time with 1 s of context.
    pub fn content(&mut self, wav: &[f32], dim: usize, stop: &dyn Fn() -> bool) -> Result<Vec<f32>, String> {
        let frames = wav.len() / CV_HOP;
        let name = if dim == 768 { "v2" } else { "v1" };
        let mut out = Vec::with_capacity(frames * 2 * dim);
        for w in dsp::windows(frames, 1500, 50) {
            if stop() {
                return Err(super::CANCELLED.into());
            }
            // (to-from) frames need (to-from)*320 + 80 samples (HuBERT's first frame spans 400)
            let n = (w.to - w.from) * CV_HOP + 80;
            let mut x = vec![0f32; n];
            let src = &wav[(w.from * CV_HOP).min(wav.len())..((w.from * CV_HOP + n).min(wav.len()))];
            x[..src.len()].copy_from_slice(src);
            let t = Tensor::from_array(([1usize, n], x)).map_err(|e| e.to_string())?;
            let res = self.content.run(ort::inputs!["wav" => t]).map_err(|e| e.to_string())?;
            let (shape, y) = res[name].try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
            let got = shape[1] as usize;
            for f in (w.keep_from - w.from)..(w.keep_to - w.from) {
                let row = &y[f.min(got.saturating_sub(1)) * dim..][..dim];
                out.extend_from_slice(row);
                out.extend_from_slice(row);
            }
        }
        Ok(out)
    }

    /// Melody in Hz at 100 frames/s (0 = no voice). 19.2 s at a time with 0.64 s of context.
    pub fn pitch(&mut self, wav: &[f32], stop: &dyn Fn() -> bool) -> Result<Vec<f32>, String> {
        let frames = wav.len() / PITCH_HOP + 1;
        let mut sal = Vec::with_capacity(frames * 360);
        for w in dsp::windows(frames, 1920, 64) {
            if stop() {
                return Err(super::CANCELLED.into());
            }
            let Window { from, to, keep_from, keep_to } = w;
            let padded = (to - from).div_ceil(32) * 32;
            let n = PITCH_HOP * (padded - 1);
            let mut x = vec![0f32; n];
            let a = (from * PITCH_HOP).min(wav.len());
            let src = &wav[a..(a + n).min(wav.len())];
            x[..src.len()].copy_from_slice(src);
            let t = Tensor::from_array(([1usize, n], x)).map_err(|e| e.to_string())?;
            let res = self.pitch.run(ort::inputs!["wav" => t]).map_err(|e| e.to_string())?;
            let (_, y) = res["salience"].try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
            sal.extend_from_slice(&y[(keep_from - from) * 360..(keep_to - from) * 360]);
        }
        Ok(dsp::f0_from_salience(&sal, 0.03))
    }
}

pub struct Voice {
    session: Session,
    pub t: Template,
}

impl Voice {
    pub fn load(pack: &Path, dir: &Path, t: Template, device: Device) -> Result<Voice, String> {
        Ok(Voice { session: session(pack, &dir.join("model.onnx"), device)?, t })
    }

    /// Sings `feats` (100/s, `t.dim` wide) along `f0` -> samples at the voice's own rate.
    pub fn sing(&mut self, feats: &[f32], f0: &[f32], stop: &dyn Fn() -> bool, progress: &dyn Fn(f64)) -> Result<Vec<f32>, String> {
        let (chunk, upp, dim) = (self.t.chunk, self.t.upp, self.t.dim);
        let total = f0.len().min(feats.len() / dim);
        let pitch = dsp::coarse(f0);
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let session = &mut self.session;
        dsp::stitch(total, chunk, 40, upp, &mut |start, len| {
            if stop() {
                return Err(super::CANCELLED.into());
            }
            progress((start + len) as f64 / total.max(1) as f64);
            let mut ph = vec![0f32; chunk * dim];
            ph[..len * dim].copy_from_slice(&feats[start * dim..(start + len) * dim]);
            let mut pc = vec![1i64; chunk];
            pc[..len].copy_from_slice(&pitch[start..start + len]);
            let mut pf = vec![0f32; chunk];
            pf[..len].copy_from_slice(&f0[start..start + len]);
            let rnd = normal(&mut seed, 192 * chunk);
            let noise = normal(&mut seed, chunk * upp);
            let inputs = ort::inputs![
                "phone" => Tensor::from_array(([1usize, chunk, dim], ph)).map_err(|e| e.to_string())?,
                "phone_lengths" => Tensor::from_array(([1usize], vec![len as i64])).map_err(|e| e.to_string())?,
                "pitch" => Tensor::from_array(([1usize, chunk], pc)).map_err(|e| e.to_string())?,
                "pitchf" => Tensor::from_array(([1usize, chunk], pf)).map_err(|e| e.to_string())?,
                "sid" => Tensor::from_array(([1usize], vec![0i64])).map_err(|e| e.to_string())?,
                "rnd" => Tensor::from_array(([1usize, 192, chunk], rnd)).map_err(|e| e.to_string())?,
                "noise" => Tensor::from_array(([1usize, chunk * upp, 1], noise)).map_err(|e| e.to_string())?,
            ];
            let res = session.run(inputs).map_err(|e| e.to_string())?;
            let (_, y) = res["audio"].try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
            Ok(y.to_vec())
        })
    }
}

/// Gaussian noise (xorshift + Box–Muller); the voice model wants N(0,1) inputs.
fn normal(seed: &mut u64, n: usize) -> Vec<f32> {
    let mut next = || {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        ((*seed >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    };
    (0..n)
        .map(|_| {
            let (u, v) = (next(), next());
            ((-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos()) as f32
        })
        .collect()
}

/// Whole conversion of a 16 kHz vocal: features, melody (moved by `key` semitones), voice.
pub fn convert(
    shared: &mut Shared,
    voice: &mut Voice,
    wav: &[f32],
    key: f32,
    stop: &dyn Fn() -> bool,
    progress: &dyn Fn(&str, f64),
) -> Result<Vec<f32>, String> {
    progress("content", 0.0);
    let feats = shared.content(wav, voice.t.dim, stop)?;
    progress("pitch", 0.0);
    let mut f0 = shared.pitch(wav, stop)?;
    dsp::shift(&mut f0, key);
    let frames = (wav.len() * FPS / SR16).min(f0.len()).min(feats.len() / voice.t.dim);
    f0.truncate(frames);
    voice.sing(&feats[..frames * voice.t.dim], &f0, stop, &|p| progress("voice", p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noise_is_standard_normal() {
        let mut s = 1u64;
        let v = normal(&mut s, 200_000);
        let mean = v.iter().map(|x| *x as f64).sum::<f64>() / v.len() as f64;
        let var = v.iter().map(|x| (*x as f64 - mean).powi(2)).sum::<f64>() / v.len() as f64;
        assert!(mean.abs() < 0.01 && (var - 1.0).abs() < 0.02, "{mean} {var}");
    }

    /// End to end on a real clip: BK_PACK (contentvec/rmvpe), BK_VOICE (a voice folder made by
    /// import), BK_CLIP (16 kHz mono wav). Writes BK_CLIP.cover.wav next to it.
    #[test]
    #[ignore]
    fn cover_a_clip() {
        let pack = std::path::PathBuf::from(std::env::var("BK_PACK").unwrap());
        let vdir = std::path::PathBuf::from(std::env::var("BK_VOICE").unwrap());
        let clip = std::env::var("BK_CLIP").unwrap();
        let mut r = hound::WavReader::open(&clip).unwrap();
        let wav: Vec<f32> = r.samples::<i16>().map(|s| s.unwrap() as f32 / 32768.0).collect();
        let t = Template::read(&vdir).unwrap();
        let sr = t.sr;
        for device in [Device::Gpu, Device::Cpu] {
            let t0 = std::time::Instant::now();
            let mut shared = Shared::load(&pack, device).unwrap();
            let mut voice = Voice::load(&pack, &vdir, Template::read(&vdir).unwrap(), device).unwrap();
            let loaded = t0.elapsed();
            let t1 = std::time::Instant::now();
            let out = convert(&mut shared, &mut voice, &wav, 0.0, &|| false, &|_, _| {}).unwrap();
            eprintln!("{device:?}: load {loaded:?}, convert {:?} for {:.1}s of audio", t1.elapsed(), wav.len() as f32 / 16000.0);
            assert_eq!(out.len(), wav.len() * FPS / SR16 * t.upp);
            let mut w = hound::WavWriter::create(format!("{clip}.{device:?}.cover.wav"), hound::WavSpec { channels: 1, sample_rate: sr as u32, bits_per_sample: 32, sample_format: hound::SampleFormat::Float }).unwrap();
            out.iter().for_each(|s| w.write_sample(*s).unwrap());
            w.finalize().unwrap();
        }
    }
}
