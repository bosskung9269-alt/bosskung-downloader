// Signal processing around the Demucs v4 (htdemucs) network, ported from demucs/htdemucs.py:
// the spectrogram (STFT) and its inverse are done here, outside the ONNX model,
// exactly like torch.stft / torch.istft with normalized=True, center=True, reflect padding.
use realfft::num_complex::Complex32;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use std::sync::Arc;

pub const SAMPLE_RATE: u32 = 44100;
pub const NFFT: usize = 4096;
pub const HOP: usize = NFFT / 4;
pub const BINS: usize = NFFT / 2 + 1;
/// htdemucs' training segment: 7.8 s (the model's fixed input length)
pub const SEGMENT: usize = 343_980;
/// frames the network sees per segment: ceil(SEGMENT / HOP)
pub const FRAMES: usize = SEGMENT.div_ceil(HOP);
/// the model pads each segment by this much on the left before its spectrogram (hop/2*3)
pub const SPEC_PAD: usize = HOP / 2 * 3;
/// segment length after that padding: SEGMENT + SPEC_PAD + (SPEC_PAD + FRAMES*HOP - SEGMENT)
pub const PADDED: usize = FRAMES * HOP + 2 * SPEC_PAD;
/// apply_model defaults: 25% overlap between segments, linear crossfade
pub const OVERLAP: f32 = 0.25;

pub struct Stft {
    window: Vec<f32>,
    fwd: Arc<dyn RealToComplex<f32>>,
    inv: Arc<dyn ComplexToReal<f32>>,
}

/// torch-style reflect padding (the edge sample itself is not repeated).
fn reflect(x: &[f32], left: usize, right: usize) -> Vec<f32> {
    let n = x.len();
    let mut out = Vec::with_capacity(n + left + right);
    let at = |i: isize| -> f32 {
        // reflect around 0 and n-1, repeatedly if the pad is longer than the signal
        let period = 2 * (n as isize - 1).max(1);
        let mut j = i.rem_euclid(period);
        if j >= n as isize {
            j = period - j;
        }
        x[j as usize]
    };
    for i in 0..(n + left + right) {
        out.push(at(i as isize - left as isize));
    }
    out
}

impl Stft {
    pub fn new() -> Self {
        let mut p = RealFftPlanner::<f32>::new();
        // periodic Hann window, as torch.hann_window(NFFT)
        let window = (0..NFFT).map(|n| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * n as f32 / NFFT as f32).cos()).collect();
        Stft { window, fwd: p.plan_fft_forward(NFFT), inv: p.plan_fft_inverse(NFFT) }
    }

    /// torch.stft(x, NFFT, HOP, window=hann, normalized=True, center=True, pad_mode="reflect", return_complex=True)
    /// -> [frame][bin]
    pub fn forward(&self, x: &[f32]) -> Vec<Vec<Complex32>> {
        let padded = reflect(x, NFFT / 2, NFFT / 2);
        let frames = 1 + x.len() / HOP;
        let scale = 1.0 / (NFFT as f32).sqrt();
        let mut buf = self.fwd.make_input_vec();
        let mut out = Vec::with_capacity(frames);
        for f in 0..frames {
            let s = &padded[f * HOP..f * HOP + NFFT];
            for i in 0..NFFT {
                buf[i] = s[i] * self.window[i];
            }
            let mut spec = self.fwd.make_output_vec();
            self.fwd.process(&mut buf, &mut spec).expect("fft");
            for c in spec.iter_mut() {
                *c *= scale;
            }
            out.push(spec);
        }
        out
    }

    /// torch.istft(z, NFFT, HOP, window=hann, normalized=True, center=True, length=len)
    pub fn inverse(&self, z: &[Vec<Complex32>], len: usize) -> Vec<f32> {
        let frames = z.len();
        let total = NFFT + HOP * (frames - 1);
        let mut acc = vec![0f32; total];
        let mut norm = vec![0f32; total];
        // normalized=True: the forward scaled by 1/sqrt(N); realfft's inverse is unscaled (x N)
        let scale = (NFFT as f32).sqrt() / NFFT as f32;
        let mut spec = self.inv.make_input_vec();
        let mut buf = self.inv.make_output_vec();
        for (f, frame) in z.iter().enumerate() {
            spec.copy_from_slice(frame);
            // a real signal's spectrum has no imaginary part at DC and Nyquist
            spec[0].im = 0.0;
            spec[BINS - 1].im = 0.0;
            self.inv.process(&mut spec, &mut buf).expect("ifft");
            let o = f * HOP;
            for i in 0..NFFT {
                acc[o + i] += buf[i] * scale * self.window[i];
                norm[o + i] += self.window[i] * self.window[i];
            }
        }
        let start = NFFT / 2;
        (0..len)
            .map(|i| {
                let j = start + i;
                if j < total && norm[j] > 1e-11 { acc[j] / norm[j] } else { 0.0 }
            })
            .collect()
    }
}

/// The network's frequency-branch input for one stereo segment (len SEGMENT):
/// complex-as-channels spectrogram [4][2048][FRAMES], flattened (the htdemucs `_spec` + `_magnitude`).
pub fn spec_input(stft: &Stft, seg: [&[f32]; 2]) -> Vec<f32> {
    let mut x = vec![0f32; 4 * (BINS - 1) * FRAMES];
    for (c, ch) in seg.iter().enumerate() {
        let padded = reflect(ch, SPEC_PAD, SPEC_PAD + FRAMES * HOP - SEGMENT);
        let z = stft.forward(&padded); // PADDED/HOP + 1 frames
        for k in 0..FRAMES {
            let frame = &z[k + 2]; // z[..., 2: 2 + le]
            for j in 0..BINS - 1 {
                x[((2 * c) * (BINS - 1) + j) * FRAMES + k] = frame[j].re;
                x[((2 * c + 1) * (BINS - 1) + j) * FRAMES + k] = frame[j].im;
            }
        }
    }
    x
}

/// Turns the network's spectrogram output for one source ([4][2048][FRAMES] at `x`) back into
/// sound (htdemucs `_mask` with cac + `_ispec`), adding the time-branch output `xt` ([2][SEGMENT]).
pub fn source_output(stft: &Stft, x: &[f32], xt: &[f32]) -> [Vec<f32>; 2] {
    let frames = PADDED / HOP + 1;
    let mut out: [Vec<f32>; 2] = [vec![], vec![]];
    for c in 0..2 {
        let mut z = vec![vec![Complex32::new(0.0, 0.0); BINS]; frames];
        for k in 0..FRAMES {
            for j in 0..BINS - 1 {
                z[k + 2][j] = Complex32::new(
                    x[((2 * c) * (BINS - 1) + j) * FRAMES + k],
                    x[((2 * c + 1) * (BINS - 1) + j) * FRAMES + k],
                );
            }
        }
        let wave = stft.inverse(&z, PADDED);
        out[c] = (0..SEGMENT).map(|i| wave[SPEC_PAD + i] + xt[c * SEGMENT + i]).collect();
    }
    out
}

/// apply_model's crossfade weight for one segment: a triangle, 1..peak..1, normalized to max 1.
pub fn segment_weight() -> Vec<f32> {
    let half = SEGMENT / 2;
    let mut w: Vec<f32> = (1..=half).map(|i| i as f32).collect();
    w.extend((1..=SEGMENT - half).rev().map(|i| i as f32));
    let max = w.iter().cloned().fold(0.0, f32::max);
    w.iter().map(|v| v / max).collect()
}

/// Segment offsets for a song of `len` samples (apply_model: stride = (1 - overlap) * segment).
pub fn offsets(len: usize) -> Vec<usize> {
    let stride = ((1.0 - OVERLAP) * SEGMENT as f32) as usize;
    (0..len).step_by(stride.max(1)).collect()
}

pub fn stride() -> usize {
    ((1.0 - OVERLAP) * SEGMENT as f32) as usize
}

/// The SEGMENT samples fed to the model for the chunk at `offset` (TensorChunk.padded):
/// a short last chunk is centered, with real sound around it where there is some, zeros beyond.
pub fn chunk_window(ch: &[f32], offset: usize) -> (Vec<f32>, usize, usize) {
    let len = (ch.len() - offset).min(SEGMENT);
    let delta = SEGMENT - len;
    let start = offset as isize - (delta / 2) as isize;
    let seg = (0..SEGMENT)
        .map(|i| {
            let j = start + i as isize;
            if j >= 0 && (j as usize) < ch.len() { ch[j as usize] } else { 0.0 }
        })
        .collect();
    (seg, delta / 2, len) // result samples [delta/2 .. delta/2 + len) belong to the chunk
}

/// mean and (unbiased) standard deviation of the mono mix - demucs normalizes with these.
pub fn mix_stats(l: &[f32], r: &[f32]) -> (f32, f32) {
    let n = l.len().max(1) as f64;
    let mean = l.iter().zip(r).map(|(a, b)| (*a as f64 + *b as f64) / 2.0).sum::<f64>() / n;
    let var = l.iter().zip(r).map(|(a, b)| ((*a as f64 + *b as f64) / 2.0 - mean).powi(2)).sum::<f64>() / (n - 1.0).max(1.0);
    (mean as f32, (var.sqrt() as f32).max(1e-8))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(n: usize) -> Vec<f32> {
        (0..n).map(|i| (i as f32 * 0.031).sin() * 0.5 + (i as f32 * 0.0071).cos() * 0.3).collect()
    }

    #[test]
    fn sizes_match_htdemucs() {
        assert_eq!(FRAMES, 336);
        assert_eq!(SPEC_PAD, 1536);
        assert_eq!(PADDED, 347_136);
        assert_eq!(PADDED / HOP + 1, 340);
        assert_eq!(stride(), 257_985);
    }

    #[test]
    fn reflect_pads_like_torch() {
        assert_eq!(reflect(&[1., 2., 3., 4.], 2, 2), vec![3., 2., 1., 2., 3., 4., 3., 2.]);
    }

    #[test]
    fn stft_roundtrip() {
        let s = Stft::new();
        let x = tone(20_000);
        let y = s.inverse(&s.forward(&x), x.len());
        let err = x.iter().zip(&y).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(err < 1e-4, "max error {err}");
        // normalized=True: a full-scale sine has |bin| ~ N/4 / sqrt(N) = sqrt(N)/4
        let sine: Vec<f32> = (0..8192).map(|i| (2.0 * std::f32::consts::PI * 64.0 * i as f32 / NFFT as f32).sin()).collect();
        let z = s.forward(&sine);
        let peak = z[3][64].norm();
        assert!((peak - (NFFT as f32).sqrt() / 4.0).abs() < 0.1, "peak {peak}");
    }

    #[test]
    fn spec_and_back_is_identity() {
        // the network's input spectrogram, fed straight back as its output (with xt = 0),
        // must return the segment: proves the frame / bin bookkeeping of _spec / _ispec
        let s = Stft::new();
        let l = tone(SEGMENT);
        let r: Vec<f32> = l.iter().map(|v| v * -0.5).collect();
        let x = spec_input(&s, [&l, &r]);
        let zero = vec![0f32; 2 * SEGMENT];
        let [ol, or] = source_output(&s, &x, &zero);
        // the dropped Nyquist bin and outer frames only touch the far edges
        let mid = 4096..SEGMENT - 4096;
        let err = mid.clone().map(|i| (ol[i] - l[i]).abs().max((or[i] - r[i]).abs())).fold(0.0, f32::max);
        assert!(err < 2e-3, "max error {err}");
    }

    #[test]
    fn crossfade_sums_cover_song() {
        let w = segment_weight();
        assert_eq!(w.len(), SEGMENT);
        assert!((w[SEGMENT / 2 - 1] - 1.0).abs() < 1e-6 && w[0] > 0.0);
        let len = 1_000_000;
        let mut sum = vec![0f32; len];
        for o in offsets(len) {
            let n = (len - o).min(SEGMENT);
            for k in 0..n {
                sum[o + k] += w[k];
            }
        }
        assert!(sum.iter().all(|v| *v > 0.0), "every sample gets some weight");
        let x: Vec<f32> = (0..1000).map(|i| i as f32).collect();
        let (seg, from, n) = chunk_window(&x, 0);
        assert_eq!((from, n), ((SEGMENT - 1000) / 2, 1000));
        assert_eq!(seg[from], 0.0);
        assert_eq!(seg[from + 999], 999.0);
        let (m, sd) = mix_stats(&[1., 3.], &[1., 3.]);
        assert!((m - 2.0).abs() < 1e-6 && (sd - 2f32.sqrt()).abs() < 1e-5);
    }
}
