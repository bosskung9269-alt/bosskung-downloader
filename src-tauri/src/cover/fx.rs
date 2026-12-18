//! Vocal effects for AI Cover: a preset chain (rumble cut → EQ → de-ess → compressor → delay →
//! reverb) run by ffmpeg on the new vocals before they meet the music. The reverb convolves with
//! a stereo impulse made here (decaying noise with early reflections), so nothing is downloaded.

use std::path::Path;

/// One preset. Levels in dB, times in ms, reverb decay (RT60) in seconds; `mix` = wet level.
#[derive(Debug, Clone, Copy)]
pub struct Preset {
    pub id: &'static str,
    pub highpass: f32,
    pub low_mid: (f32, f32),
    pub presence: (f32, f32),
    pub air: f32,
    pub deess: f32,
    /// threshold dB, ratio, attack ms, release ms, makeup dB
    pub comp: (f32, f32, f32, f32, f32),
    /// RT60 s, pre-delay ms, mix
    pub reverb: (f32, f32, f32),
    /// time ms, feedback, mix (mix 0 = none)
    pub delay: (f32, f32, f32),
}

pub const PRESETS: &[Preset] = &[
    Preset { id: "pop", highpass: 100.0, low_mid: (300.0, -2.5), presence: (3200.0, 3.0), air: 2.5, deess: 0.45, comp: (-20.0, 4.0, 5.0, 90.0, 4.0), reverb: (1.6, 30.0, 0.16), delay: (190.0, 0.25, 0.10) },
    Preset { id: "ballad", highpass: 80.0, low_mid: (250.0, -1.5), presence: (2800.0, 2.0), air: 2.0, deess: 0.4, comp: (-20.0, 3.0, 10.0, 150.0, 3.0), reverb: (2.8, 45.0, 0.26), delay: (380.0, 0.35, 0.14) },
    Preset { id: "luktung", highpass: 110.0, low_mid: (300.0, -2.0), presence: (2200.0, 3.5), air: 1.0, deess: 0.35, comp: (-18.0, 3.5, 8.0, 120.0, 3.0), reverb: (1.8, 20.0, 0.20), delay: (130.0, 0.35, 0.20) },
    Preset { id: "hiphop", highpass: 90.0, low_mid: (350.0, -3.0), presence: (3500.0, 4.0), air: 3.0, deess: 0.5, comp: (-24.0, 6.0, 3.0, 60.0, 6.0), reverb: (0.8, 10.0, 0.07), delay: (0.0, 0.0, 0.0) },
    Preset { id: "rock", highpass: 120.0, low_mid: (400.0, -2.0), presence: (2500.0, 4.0), air: 2.0, deess: 0.4, comp: (-22.0, 5.0, 4.0, 80.0, 5.0), reverb: (1.3, 20.0, 0.12), delay: (140.0, 0.2, 0.07) },
    Preset { id: "acoustic", highpass: 80.0, low_mid: (300.0, -1.0), presence: (3000.0, 1.5), air: 1.5, deess: 0.3, comp: (-16.0, 2.5, 15.0, 150.0, 2.0), reverb: (1.0, 15.0, 0.12), delay: (0.0, 0.0, 0.0) },
    Preset { id: "hall", highpass: 90.0, low_mid: (300.0, -1.5), presence: (3000.0, 2.0), air: 2.0, deess: 0.4, comp: (-18.0, 3.0, 10.0, 150.0, 3.0), reverb: (3.6, 50.0, 0.34), delay: (0.0, 0.0, 0.0) },
];

pub fn preset(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.id == id)
}

/// What ffmpeg runs: the filters from `[vin]` to `[vout]` and, when there is reverb, the impulse
/// to make (it is read as the given input).
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub graph: String,
    /// RT60 s, pre-delay ms
    pub reverb: Option<(f32, f32)>,
}

fn lin(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// The chain for preset `id` with `amount` (0 = dry … 1 = as the preset … 2 = twice as wet);
/// None for "none" or an unknown id. `ir` names the impulse input, e.g. "[2:a]".
pub fn plan(id: &str, amount: f32, ir: &str) -> Option<Plan> {
    let p = preset(id)?;
    let amount = amount.clamp(0.0, 2.0);
    let (th, ratio, att, rel, makeup) = p.comp;
    let mut f = format!(
        "[vin]highpass=f={hp},equalizer=f={lf}:t=q:w=1.2:g={lg},equalizer=f={pf}:t=q:w=1:g={pg},highshelf=f=10000:g={air},deesser=i={de},acompressor=threshold={th:.6}:ratio={ratio}:attack={att}:release={rel}:makeup={mk:.4}",
        hp = p.highpass, lf = p.low_mid.0, lg = p.low_mid.1, pf = p.presence.0, pg = p.presence.1,
        air = p.air, de = p.deess, th = lin(th), mk = lin(makeup),
    );
    let (ms, fb, dmix) = p.delay;
    let dmix = (dmix * amount).min(0.9);
    if dmix > 0.005 {
        let taps: Vec<(f32, f32)> = (0..3).map(|n| (ms * (n + 1) as f32, dmix * fb.powi(n))).collect();
        let d = taps.iter().map(|t| format!("{}", t.0)).collect::<Vec<_>>().join("|");
        let g = taps.iter().map(|t| format!("{:.4}", t.1)).collect::<Vec<_>>().join("|");
        f += &format!(",aecho=1:1:{d}:{g}");
    }
    let (rt60, pre, rmix) = p.reverb;
    let rmix = (rmix * amount).min(0.9);
    if rmix > 0.005 {
        f += &format!(
            ",asplit=2[vdry][vwet];[vwet]{ir}afir=irnorm=-1:irgain=1[vrev];[vdry][vrev]amix=inputs=2:weights=1 {rmix:.4}:normalize=0[vout]"
        );
        Some(Plan { graph: f, reverb: Some((rt60, pre)) })
    } else {
        f += "[vout]";
        Some(Plan { graph: f, reverb: None })
    }
}

/// A stereo reverb impulse at `sr`: silence for the pre-delay, a few early reflections, then
/// noise decaying by 60 dB over `rt60` and getting darker as it goes. Each channel has unit
/// energy, so the wet level is set by the mix alone; the two channels differ, for width.
pub fn impulse(rt60: f32, predelay_ms: f32, sr: u32) -> [Vec<f32>; 2] {
    let rt60 = rt60.clamp(0.2, 6.0);
    let pre = (predelay_ms.max(0.0) * sr as f32 / 1000.0) as usize;
    let tail = (rt60 * 1.2 * sr as f32) as usize;
    let mut out = [vec![0f32; pre + tail], vec![0f32; pre + tail]];
    for (c, ch) in out.iter_mut().enumerate() {
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15 ^ (c as u64 + 1).wrapping_mul(0xD1B5_4A32_D192_ED03);
        let mut noise = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f32 / (1u64 << 53) as f32 * 2.0 - 1.0
        };
        let mut y = 0f32;
        for i in 0..tail {
            let t = i as f32 / sr as f32;
            let env = (-6.9078 * t / rt60).exp();
            let fade = (t / 0.008).min(1.0);
            let dark = 0.15 + 0.7 * (t / rt60).min(1.0);
            y += (1.0 - dark) * (noise() - y);
            ch[pre + i] = y * env * fade * 0.6;
        }
        // early reflections, placed differently left and right
        for k in 0..6 {
            let ms = 7.0 + 6.0 * k as f32 + if c == 0 { 1.3 * k as f32 } else { 2.9 * k as f32 };
            let at = pre + (ms * sr as f32 / 1000.0) as usize;
            if at < ch.len() {
                ch[at] += 0.5 * 0.8f32.powi(k) * if (k as usize + c) % 2 == 0 { 1.0 } else { -1.0 };
            }
        }
        let e = ch.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-9);
        ch.iter_mut().for_each(|v| *v /= e);
    }
    out
}

/// ffmpeg arguments for hearing a preset on a voice's short sample (vocals alone, no music):
/// `plan` must have been made with the impulse as "[1:a]".
pub fn preview_args(sample: &Path, ir: Option<&Path>, plan: &Plan, out: &Path) -> Vec<String> {
    let mut a: Vec<String> = vec!["-v".into(), "error".into(), "-y".into(), "-i".into(), sample.to_string_lossy().into_owned()];
    if let (Some(ir), Some(_)) = (ir, plan.reverb) {
        a.extend(["-i".into(), ir.to_string_lossy().into_owned()]);
    }
    a.extend([
        "-filter_complex".into(),
        format!("[0:a]aresample=44100,pan=stereo|c0=c0|c1=c0[vin];{};[vout]alimiter=limit=0.98[p]", plan.graph),
        "-map".into(), "[p]".into(),
        "-c:a".into(), "libmp3lame".into(), "-b:a".into(), "192k".into(),
        out.to_string_lossy().into_owned(),
    ]);
    a
}

/// Where previews are written (the page may play files from here).
pub fn preview_root() -> std::path::PathBuf {
    std::env::temp_dir().join("BossKung Downloader").join("fx-preview")
}

/// Write the impulse for `plan` as a 32-bit float stereo wav.
pub fn write_impulse(path: &Path, rt60: f32, predelay_ms: f32, sr: u32) -> Result<(), String> {
    let [l, r] = impulse(rt60, predelay_ms, sr);
    let spec = hound::WavSpec { channels: 2, sample_rate: sr, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut w = hound::WavWriter::create(path, spec).map_err(|e| e.to_string())?;
    for (a, b) in l.iter().zip(&r) {
        w.write_sample(*a).map_err(|e| e.to_string())?;
        w.write_sample(*b).map_err(|e| e.to_string())?;
    }
    w.finalize().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preset_has_a_card_on_the_page() {
        let ui = include_str!("../../../ui/cover.js");
        let mut ids: Vec<_> = PRESETS.iter().map(|p| p.id).collect();
        for id in &ids {
            assert!(ui.contains(&format!("id: '{id}'")), "ui/cover.js has no card for {id}");
        }
        assert!(ui.contains("id: 'none'"));
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), PRESETS.len(), "ids must be unique");
    }

    #[test]
    fn the_preview_runs_the_chain_on_the_voice_sample_alone() {
        let plan = plan("hall", 1.0, "[1:a]").unwrap();
        let a = preview_args(Path::new("s.mp3"), Some(Path::new("ir.wav")), &plan, Path::new("fx-1.mp3"));
        assert_eq!(&a[3..7], ["-i", "s.mp3", "-i", "ir.wav"]);
        let f = &a[a.iter().position(|x| x == "-filter_complex").unwrap() + 1];
        assert!(f.starts_with("[0:a]aresample=44100,pan=stereo|c0=c0|c1=c0[vin];[vin]highpass"), "{f}");
        assert!(f.contains("[vwet][1:a]afir") && f.ends_with("[vout];[vout]alimiter=limit=0.98[p]"), "{f}");
        assert_eq!(a.last().unwrap(), "fx-1.mp3");
        // no reverb: no impulse input
        let dry = plan_dry();
        let a = preview_args(Path::new("s.mp3"), Some(Path::new("ir.wav")), &dry, Path::new("o.mp3"));
        assert_eq!(a.iter().filter(|x| *x == "-i").count(), 1);
    }

    fn plan_dry() -> Plan {
        plan("pop", 0.0, "[1:a]").unwrap()
    }

    #[test]
    fn none_or_unknown_means_no_effects() {
        assert_eq!(plan("none", 1.0, "[2:a]"), None);
        assert_eq!(plan("nope", 1.0, "[2:a]"), None);
    }

    #[test]
    fn a_preset_runs_the_whole_chain_from_vin_to_vout() {
        let p = plan("pop", 1.0, "[2:a]").unwrap();
        let g = &p.graph;
        assert!(g.starts_with("[vin]highpass=f=100,"), "{g}");
        for f in ["equalizer=f=300:", "equalizer=f=3200:", "highshelf=f=10000:g=2.5", "deesser=i=0.45", "acompressor=threshold=0.100000:ratio=4"] {
            assert!(g.contains(f), "{f} missing in {g}");
        }
        assert!(g.contains("aecho=1:1:190|380|570:0.1000|0.0250|0.0063"), "{g}");
        assert!(g.contains("[vwet][2:a]afir=irnorm=-1:irgain=1[vrev]"), "{g}");
        assert!(g.contains("weights=1 0.1600") && g.ends_with("[vout]"));
        assert_eq!(p.reverb, Some((1.6, 30.0)));
    }

    #[test]
    fn the_amount_scales_echo_and_reverb_and_zero_is_dry() {
        let twice = plan("pop", 2.0, "[2:a]").unwrap().graph;
        assert!(twice.contains("weights=1 0.3200") && twice.contains(":0.2000|0.0500|"), "{twice}");
        let dry = plan("pop", 0.0, "[2:a]").unwrap();
        assert!(!dry.graph.contains("aecho") && !dry.graph.contains("afir"), "{}", dry.graph);
        assert!(dry.graph.contains("acompressor") && dry.graph.ends_with("[vout]"));
        assert_eq!(dry.reverb, None);
        // a preset without delay has no echo
        assert!(!plan("hall", 1.0, "[2:a]").unwrap().graph.contains("aecho"));
    }

    #[test]
    fn the_impulse_waits_decays_and_is_wide() {
        let sr = 44100;
        let [l, r] = impulse(1.6, 30.0, sr);
        assert_eq!(l.len(), r.len());
        assert_eq!(l.len(), (0.030 * sr as f32) as usize + (1.6 * 1.2 * sr as f32) as usize);
        assert!(l[..1300].iter().all(|v| *v == 0.0), "pre-delay is silent");
        for ch in [&l, &r] {
            let e: f32 = ch.iter().map(|v| v * v).sum();
            assert!((e - 1.0).abs() < 1e-3, "unit energy: {e}");
            let q = ch.len() / 4;
            let first: f32 = ch[..q].iter().map(|v| v * v).sum();
            let last: f32 = ch[3 * q..].iter().map(|v| v * v).sum();
            assert!(last < first * 1e-3, "decays: {first} {last}");
        }
        let dot: f32 = l.iter().zip(&r).map(|(a, b)| a * b).sum();
        assert!(dot.abs() < 0.3, "left and right differ: {dot}");
    }
}
