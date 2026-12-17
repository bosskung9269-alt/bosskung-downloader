//! Finds a song's key (e.g. G major, A minor) so the AI Cover key control can say
//! "G → A" instead of "+2": a 12-note chroma of the whole song correlated with the
//! Krumhansl–Kessler major / minor key profiles.

use realfft::RealFftPlanner;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct SongKey {
    /// 0 = C, 1 = C#/Db … 11 = B
    pub tonic: u8,
    pub minor: bool,
    /// how much better the best key fits than the runner-up that isn't its relative (0..1)
    pub confidence: f32,
}

const MAJOR: [f32; 12] = [6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88];
const MINOR: [f32; 12] = [6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17];

fn pearson(a: &[f32; 12], b: &[f32; 12]) -> f32 {
    let ma = a.iter().sum::<f32>() / 12.0;
    let mb = b.iter().sum::<f32>() / 12.0;
    let (mut num, mut da, mut db) = (0f32, 0f32, 0f32);
    for i in 0..12 {
        num += (a[i] - ma) * (b[i] - mb);
        da += (a[i] - ma).powi(2);
        db += (b[i] - mb).powi(2);
    }
    if da <= 0.0 || db <= 0.0 {
        return 0.0;
    }
    num / (da.sqrt() * db.sqrt())
}

/// The key whose profile best matches `chroma` (energy per pitch class, C first).
pub fn key_of_chroma(chroma: &[f32; 12]) -> Option<SongKey> {
    if chroma.iter().sum::<f32>() <= 1e-9 {
        return None;
    }
    let mut scores: Vec<(f32, u8, bool)> = Vec::with_capacity(24);
    for t in 0..12u8 {
        // the profile turned so index i is the weight of pitch class i in key t
        let turn = |p: &[f32; 12]| -> [f32; 12] { std::array::from_fn(|i| p[(i + 12 - t as usize) % 12]) };
        scores.push((pearson(chroma, &turn(&MAJOR)), t, false));
        scores.push((pearson(chroma, &turn(&MINOR)), t, true));
    }
    scores.sort_by(|a, b| b.0.total_cmp(&a.0));
    let (best, tonic, minor) = scores[0];
    // the relative major/minor shares every note: compare with the best other key instead
    let relative = if minor { ((tonic + 3) % 12, false) } else { ((tonic + 9) % 12, true) };
    let second = scores.iter().skip(1).find(|s| (s.1, s.2) != relative).map(|s| s.0).unwrap_or(0.0);
    Some(SongKey { tonic, minor, confidence: (best - second).clamp(0.0, 1.0) })
}

/// Energy per pitch class of mono `samples` at `sr` Hz (notes between 55 Hz and 2 kHz).
pub fn chroma(samples: &[f32], sr: usize) -> [f32; 12] {
    // ~0.37 s windows: fine enough to tell neighbouring low notes apart
    let n = (sr as f32 * 0.37).round() as usize;
    let n = n.next_power_of_two();
    let hop = n / 2;
    let mut out = [0f32; 12];
    if samples.len() < n {
        return out;
    }
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(n);
    let window: Vec<f32> = (0..n).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / n as f32).cos()).collect();
    // which pitch class each bin belongs to (None outside 55 Hz .. 2 kHz)
    let class: Vec<Option<usize>> = (0..n / 2 + 1)
        .map(|b| {
            let f = b as f32 * sr as f32 / n as f32;
            (55.0..=2000.0).contains(&f).then(|| ((12.0 * (f / 440.0).log2()).round() as i32 + 69).rem_euclid(12) as usize)
        })
        .collect();
    let mut input = fft.make_input_vec();
    let mut spec = fft.make_output_vec();
    let mut start = 0;
    while start + n <= samples.len() {
        for i in 0..n {
            input[i] = samples[start + i] * window[i];
        }
        if fft.process(&mut input, &mut spec).is_ok() {
            let mut frame = [0f32; 12];
            for (b, c) in class.iter().enumerate() {
                if let Some(c) = c {
                    frame[*c] += spec[b].norm();
                }
            }
            // each window counts the same however loud it is (loud choruses don't decide alone)
            let total: f32 = frame.iter().sum();
            if total > 1e-6 {
                for i in 0..12 {
                    out[i] += (frame[i] / total).sqrt();
                }
            }
        }
        start += hop;
    }
    out
}

pub fn detect(samples: &[f32], sr: usize) -> Option<SongKey> {
    key_of_chroma(&chroma(samples, sr))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rotate(p: &[f32; 12], tonic: usize) -> [f32; 12] {
        std::array::from_fn(|i| p[(i + 12 - tonic) % 12])
    }

    #[test]
    fn the_profiles_themselves_are_found_in_every_key() {
        for t in 0..12 {
            let k = key_of_chroma(&rotate(&MAJOR, t)).unwrap();
            assert_eq!((k.tonic as usize, k.minor), (t, false));
            let k = key_of_chroma(&rotate(&MINOR, t)).unwrap();
            assert_eq!((k.tonic as usize, k.minor), (t, true));
        }
    }

    #[test]
    fn silence_has_no_key() {
        assert_eq!(key_of_chroma(&[0.0; 12]), None);
        assert_eq!(detect(&vec![0.0; 44100], 44100), None);
    }

    /// Triads as sine tones (with a little 2nd harmonic), half a second each.
    fn song(chords: &[[f32; 3]], sr: usize) -> Vec<f32> {
        let mut out = vec![];
        for c in chords {
            for i in 0..sr / 2 {
                let t = i as f32 / sr as f32;
                let mut s = 0.0;
                for &midi in c {
                    let f = 440.0 * 2f32.powf((midi - 69.0) / 12.0);
                    s += (std::f32::consts::TAU * f * t).sin() + 0.3 * (std::f32::consts::TAU * 2.0 * f * t).sin();
                }
                out.push(s * 0.1);
            }
        }
        out
    }

    #[test]
    fn a_major_song_and_a_minor_song() {
        // I–IV–V–I in G major: G B D, C E G, D F# A, G B D
        let g = song(&[[55.0, 59.0, 62.0], [60.0, 64.0, 67.0], [62.0, 66.0, 69.0], [55.0, 59.0, 62.0], [55.0, 59.0, 62.0]], 22050);
        let k = detect(&g, 22050).unwrap();
        assert_eq!((k.tonic, k.minor), (7, false), "{k:?}");
        // i–iv–V–i in A minor: A C E, D F A, E G# B, A C E
        let a = song(&[[57.0, 60.0, 64.0], [62.0, 65.0, 69.0], [64.0, 68.0, 71.0], [57.0, 60.0, 64.0], [57.0, 60.0, 64.0]], 22050);
        let k = detect(&a, 22050).unwrap();
        assert_eq!((k.tonic, k.minor), (9, true), "{k:?}");
    }

    #[test]
    fn a_single_tone_lands_on_its_pitch_class() {
        let sr = 16000;
        let a440: Vec<f32> = (0..sr).map(|i| (std::f32::consts::TAU * 440.0 * i as f32 / sr as f32).sin()).collect();
        let c = chroma(&a440, sr);
        let top = c.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap().0;
        assert_eq!(top, 9); // A
    }
}
