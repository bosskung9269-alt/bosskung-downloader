//! The arithmetic around the three models, kept free of ONNX so it can be tested:
//! RMVPE's salience -> pitch, RVC's pitch bins, and cutting long songs into windows
//! that are stitched back together.

/// 16 kHz input for ContentVec and RMVPE.
pub const SR16: usize = 16000;
/// Pitch / generator frames per second (RMVPE hop 160 at 16 kHz).
pub const FPS: usize = 100;

/// RMVPE salience [frames][360] -> pitch in Hz (0 = no voice), RVC's local-average decode.
pub fn f0_from_salience(sal: &[f32], threshold: f32) -> Vec<f32> {
    const BINS: usize = 360;
    let cents = |b: f32| 20.0 * b + 1997.3794;
    sal.chunks_exact(BINS)
        .map(|row| {
            let (peak, max) = row.iter().enumerate().fold((0, f32::MIN), |a, (i, &v)| if v > a.1 { (i, v) } else { a });
            if max <= threshold {
                return 0.0;
            }
            // weighted average of the 9 bins around the peak (bins outside 0..360 count as 0)
            let (mut num, mut den) = (0f64, 0f64);
            for b in peak.saturating_sub(4)..(peak + 5).min(BINS) {
                num += row[b] as f64 * cents(b as f32) as f64;
                den += row[b] as f64;
            }
            if den <= 0.0 {
                return 0.0;
            }
            (10.0 * 2f64.powf(num / den / 1200.0)) as f32
        })
        .collect()
}

/// Key change in semitones.
pub fn shift(f0: &mut [f32], semitones: f32) {
    let k = 2f32.powf(semitones / 12.0);
    f0.iter_mut().for_each(|f| *f *= k);
}

/// RVC's 1..=255 pitch bins (mel scale between 50 and 1100 Hz; 1 = unvoiced).
pub fn coarse(f0: &[f32]) -> Vec<i64> {
    let mel = |f: f64| 1127.0 * (1.0 + f / 700.0).ln();
    let (lo, hi) = (mel(50.0), mel(1100.0));
    f0.iter()
        .map(|&f| {
            if f <= 0.0 {
                return 1;
            }
            let c = (mel(f as f64) - lo) * 254.0 / (hi - lo) + 1.0;
            c.round_ties_even().clamp(1.0, 255.0) as i64
        })
        .collect()
}

/// One piece of a long input: run the model on `from..to` (with context), keep `keep_from..keep_to`.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub from: usize,
    pub to: usize,
    pub keep_from: usize,
    pub keep_to: usize,
}

/// Windows of `core` frames with `ctx` frames of context on each side covering `0..total`.
/// Context is cut at the ends of the input; every frame is kept exactly once.
pub fn windows(total: usize, core: usize, ctx: usize) -> Vec<Window> {
    let core = core.max(1);
    (0..total)
        .step_by(core)
        .map(|keep_from| {
            let keep_to = (keep_from + core).min(total);
            Window { from: keep_from.saturating_sub(ctx), to: (keep_to + ctx).min(total), keep_from, keep_to }
        })
        .collect()
}

/// Runs the voice model in fixed `chunk`-frame pieces overlapping by `overlap` frames and
/// crossfades them, so the joins don't click. `run(start, len)` returns `chunk * upp` samples
/// whose first `len * upp` belong to frames `start..start+len`.
pub fn stitch(
    total: usize,
    chunk: usize,
    overlap: usize,
    upp: usize,
    run: &mut dyn FnMut(usize, usize) -> Result<Vec<f32>, String>,
) -> Result<Vec<f32>, String> {
    assert!(chunk > 2 * overlap);
    let mut out = vec![0f32; total * upp];
    let mut start = 0usize;
    // `faded`: samples at the start of this run that overlap the previous one (fade in over them)
    let mut faded = 0usize;
    loop {
        let len = chunk.min(total - start);
        let y = run(start, len)?;
        if y.len() < len * upp {
            return Err("โมเดลเสียงให้ผลสั้นกว่าที่ขอ".into());
        }
        let base = start * upp;
        for i in 0..len * upp {
            let v = y[i];
            if i < faded {
                // linear crossfade: previous run fades out, this one fades in
                let w = (i as f32 + 0.5) / faded as f32;
                out[base + i] = out[base + i] * (1.0 - w) + v * w;
            } else {
                out[base + i] = v;
            }
        }
        if start + len >= total {
            break;
        }
        // next run starts `overlap` frames before this one's end
        let next = start + len - overlap;
        faded = overlap * upp;
        start = next;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn salience_peaks_become_pitch() {
        // frame 0: a clear peak at bin 100 -> cents 20*100+1997.38 -> 10*2^(cents/1200)
        // frame 1: nothing above the threshold -> 0
        let mut sal = vec![0f32; 360 * 2];
        sal[100] = 0.9;
        sal[360 + 50] = 0.01;
        let f0 = f0_from_salience(&sal, 0.03);
        let want = 10.0 * 2f32.powf((20.0 * 100.0 + 1997.3794) / 1200.0);
        assert!((f0[0] - want).abs() < 0.01, "{} vs {want}", f0[0]);
        assert_eq!(f0[1], 0.0);
        // a peak spread over two bins lands between them
        let mut s2 = vec![0f32; 360];
        s2[200] = 0.5;
        s2[201] = 0.5;
        let mid = 10.0 * 2f32.powf((20.0 * 200.5 + 1997.3794) / 1200.0);
        assert!((f0_from_salience(&s2, 0.03)[0] - mid).abs() < 0.01);
    }

    #[test]
    fn key_shift_moves_voiced_frames_only() {
        let mut f = vec![220.0, 0.0, 440.0];
        shift(&mut f, 12.0);
        assert_eq!(f, vec![440.0, 0.0, 880.0]);
        shift(&mut f, -24.0);
        assert_eq!(f, vec![110.0, 0.0, 220.0]);
    }

    #[test]
    fn pitch_bins_match_rvc() {
        // values from RVC's own formula
        assert_eq!(coarse(&[0.0, 50.0, 220.0, 440.0, 1100.0, 3000.0]), vec![1, 1, 60, 122, 255, 255]);
    }

    #[test]
    fn windows_cover_every_frame_once() {
        for (total, core, ctx) in [(1, 10, 3), (10, 10, 3), (25, 10, 3), (1000, 192, 32), (95, 30, 0)] {
            let ws = windows(total, core, ctx);
            let mut seen = vec![0; total];
            for w in &ws {
                assert!(w.from <= w.keep_from && w.keep_from < w.keep_to && w.keep_to <= w.to && w.to <= total, "{w:?}");
                assert!(w.to - w.from <= core + 2 * ctx);
                for f in w.keep_from..w.keep_to {
                    seen[f] += 1;
                }
            }
            assert!(seen.iter().all(|&n| n == 1), "{total} {core} {ctx}: {ws:?}");
        }
        assert_eq!(windows(25, 10, 3)[1], Window { from: 7, to: 23, keep_from: 10, keep_to: 20 });
    }

    #[test]
    fn stitching_keeps_length_and_crossfades_cleanly() {
        let (chunk, overlap, upp) = (20, 4, 3);
        for total in [1, 7, 20, 33, 100] {
            let mut calls = vec![];
            // a model that outputs 1.0 everywhere it was given frames: the crossfade must sum to 1
            let out = stitch(total, chunk, overlap, upp, &mut |start, len| {
                assert!(len <= chunk && start + len <= total);
                calls.push((start, len));
                let mut v = vec![1.0; len * upp];
                v.resize(chunk * upp, 9.0); // padding must never reach the output
                Ok(v)
            })
            .unwrap();
            assert_eq!(out.len(), total * upp, "{total}");
            assert!(out.iter().all(|x| (x - 1.0).abs() < 1e-6), "{total}: {out:?}");
            assert_eq!(calls[0].0, 0);
        }
        // each sample comes from the run that covered it: a ramp in, ramp out
        let out = stitch(30, 20, 4, 1, &mut |start, len| Ok((0..20).map(|i| if i < len { (start + i) as f32 } else { -1.0 }).collect())).unwrap();
        assert_eq!(out, (0..30).map(|i| i as f32).collect::<Vec<_>>());
    }
}
