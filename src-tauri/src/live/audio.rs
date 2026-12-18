// Sound for ไลฟ์: the microphone and what the computer plays (WASAPI loopback of the default output),
// mixed in Rust so volume / mute change at once during a live, with level meters for the tab.
// Out: 48 kHz stereo f32 little-endian, written to the encoder's stdin at a steady pace; a device that
// sends nothing is filled with silence so the encoder's clock never waits.
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const RATE: usize = 48000;
/// samples (stereo, so 2 per frame) mixed per 10 ms tick
pub const TICK: usize = RATE / 100 * 2;
/// a device more than this far ahead (samples) loses its oldest sound, so the delay cannot grow
pub const MAX_BACKLOG: usize = RATE / 5 * 2;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Gains {
    pub mic: f32,
    pub desk: f32,
    pub mic_on: bool,
    pub desk_on: bool,
}

impl Default for Gains {
    fn default() -> Self {
        Gains { mic: 1.0, desk: 1.0, mic_on: true, desk_on: true }
    }
}

/// Peak level (0..1) of each source after its gain, for the meters.
#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq)]
pub struct Levels {
    pub mic: f32,
    pub desk: f32,
}

/// Mixes interleaved stereo blocks of the same length into `out` (cleared first), clamped to ±1.
pub fn mix(mic: &[f32], desk: &[f32], g: Gains, out: &mut Vec<f32>) -> Levels {
    let gm = if g.mic_on { g.mic } else { 0.0 };
    let gd = if g.desk_on { g.desk } else { 0.0 };
    out.clear();
    let mut l = Levels::default();
    for (m, d) in mic.iter().zip(desk) {
        let (m, d) = (m * gm, d * gd);
        l.mic = l.mic.max(m.abs());
        l.desk = l.desk.max(d.abs());
        out.push((m + d).clamp(-1.0, 1.0));
    }
    l
}

/// Takes exactly `n` samples from a device's queue: silence where it has too little, and the oldest
/// sound dropped first when it is more than MAX_BACKLOG ahead.
pub fn take(q: &mut VecDeque<f32>, n: usize) -> Vec<f32> {
    let excess = q.len().saturating_sub(MAX_BACKLOG + n);
    let excess = excess - excess % 2; // keep left/right in step
    q.drain(..excess);
    let got = n.min(q.len());
    let mut v: Vec<f32> = q.drain(..got).collect();
    v.resize(n, 0.0);
    v
}

/// What the live subtitles hear of one tick: the microphone as it was captured (volume does not
/// matter to them), or silence while the mic is muted — muted words must never reach the screen.
pub fn tap_block(mic: &[f32], g: Gains) -> Vec<f32> {
    if g.mic_on { mic.to_vec() } else { vec![0.0; mic.len()] }
}

/// Where the microphone goes for the live subtitles; can be set while the sound runs.
pub type Tap = Arc<Mutex<Option<std::sync::mpsc::Sender<Vec<f32>>>>>;

/// The microphones Windows knows (friendly names).
pub fn input_devices() -> Vec<String> {
    let _ = wasapi::initialize_mta();
    let Ok(e) = wasapi::DeviceEnumerator::new() else { return Vec::new() };
    let Ok(list) = e.get_device_collection(wasapi::Direction::Capture) else { return Vec::new() };
    (&list).into_iter().filter_map(|d| d.ok()?.get_friendlyname().ok()).collect()
}

type Queue = Arc<Mutex<VecDeque<f32>>>;

/// Captures one device into `q` until `stop`; `loopback` = what the default output device plays.
fn capture(name: Option<String>, loopback: bool, q: Queue, stop: Arc<AtomicBool>) -> Result<(), String> {
    use wasapi::{Direction, SampleType, StreamMode, WaveFormat};
    let _ = wasapi::initialize_mta();
    let e = wasapi::DeviceEnumerator::new().map_err(|e| e.to_string())?;
    let device = match (&name, loopback) {
        (_, true) => e.get_default_device(Direction::Render).map_err(|e| e.to_string())?,
        (Some(n), false) => {
            let list = e.get_device_collection(Direction::Capture).map_err(|e| e.to_string())?;
            let found = (&list).into_iter().filter_map(Result::ok).find(|d| d.get_friendlyname().ok().as_deref() == Some(n.as_str()));
            found.ok_or_else(|| format!("ไม่พบไมค์ {n}"))?
        }
        (None, false) => e.get_default_device(Direction::Capture).map_err(|e| e.to_string())?,
    };
    let mut client = device.get_iaudioclient().map_err(|e| e.to_string())?;
    let fmt = WaveFormat::new(32, 32, SampleType::Float, RATE, 2, None);
    // polling: a loopback stream sends no events while nothing is playing
    let (_, min) = client.get_device_period().map_err(|e| e.to_string())?;
    let mode = StreamMode::PollingShared { autoconvert: true, buffer_duration_hns: min.max(200_000) * 4 };
    client.initialize_client(&fmt, Direction::Capture, mode, None).map_err(|e| e.to_string())?;
    let cap = client.get_audiocaptureclient().map_err(|e| e.to_string())?;
    client.start_stream().map_err(|e| e.to_string())?;
    let mut bytes: VecDeque<u8> = VecDeque::new();
    while !stop.load(Ordering::Relaxed) {
        if cap.read_from_device_to_deque(&mut bytes).is_err() {
            break;
        }
        let whole = bytes.len() / 4 * 4;
        if whole > 0 {
            let raw: Vec<u8> = bytes.drain(..whole).collect();
            let mut q = q.lock().unwrap();
            q.extend(raw.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = client.stop_stream();
    Ok(())
}

/// The running sound: two capture threads and the mixer writing to the encoder.
pub struct Audio {
    stop: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Audio {
    /// `out` = the encoder's stdin, or None for meters only (preview); `tap` gets each tick of the
    /// microphone for the live subtitles (see `tap_block`).
    pub fn start(
        mic: Option<String>,
        out: Option<Box<dyn Write + Send>>,
        gains: Arc<Mutex<Gains>>,
        on_levels: impl Fn(Levels) + Send + 'static,
        tap: Tap,
    ) -> Audio {
        let stop = Arc::new(AtomicBool::new(false));
        let (mq, dq): (Queue, Queue) = Default::default();
        let mut threads = Vec::new();
        for (name, loopback, q) in [(mic, false, mq.clone()), (None, true, dq.clone())] {
            let stop = stop.clone();
            // a device that fails (no mic, unplugged) just stays silent
            threads.push(std::thread::spawn(move || {
                let _ = capture(name, loopback, q, stop);
            }));
        }
        let stop2 = stop.clone();
        threads.push(std::thread::spawn(move || {
            let mut out = out;
            let start = Instant::now();
            let (mut ticks, mut block) = (0u64, Vec::with_capacity(TICK));
            let mut peak = Levels::default();
            let mut bytes: Vec<u8> = Vec::with_capacity(TICK * 4);
            while !stop2.load(Ordering::Relaxed) {
                // steady 10 ms ticks against the wall clock, whatever the devices do
                let due = start + Duration::from_millis(10 * (ticks + 1));
                if let Some(wait) = due.checked_duration_since(Instant::now()) {
                    std::thread::sleep(wait);
                }
                ticks += 1;
                let m = take(&mut mq.lock().unwrap(), TICK);
                let d = take(&mut dq.lock().unwrap(), TICK);
                let g = *gains.lock().unwrap();
                if let Some(t) = tap.lock().unwrap().as_ref() {
                    let _ = t.send(tap_block(&m, g));
                }
                let l = mix(&m, &d, g, &mut block);
                peak = Levels { mic: peak.mic.max(l.mic), desk: peak.desk.max(l.desk) };
                if ticks % 5 == 0 {
                    on_levels(peak);
                    peak = Levels::default();
                }
                if let Some(w) = out.as_mut() {
                    bytes.clear();
                    bytes.extend(block.iter().flat_map(|s| s.to_le_bytes()));
                    if w.write_all(&bytes).is_err() {
                        out = None; // the encoder ended; keep the meters going
                    }
                }
            }
        }));
        Audio { stop, threads }
    }

    pub fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mix_applies_gain_and_mute() {
        let mut out = Vec::new();
        let g = Gains { mic: 2.0, desk: 1.0, mic_on: true, desk_on: false };
        let l = mix(&[0.25, -0.25], &[0.5, 0.5], g, &mut out);
        assert_eq!(out, vec![0.5, -0.5]);
        assert_eq!(l, Levels { mic: 0.5, desk: 0.0 });
    }

    #[test]
    fn subtitles_hear_the_mic_but_not_while_muted() {
        let g = Gains { mic: 0.2, desk: 1.0, mic_on: true, desk_on: true };
        assert_eq!(tap_block(&[0.5, -0.5], g), vec![0.5, -0.5], "volume does not change what is heard");
        assert_eq!(tap_block(&[0.5, -0.5], Gains { mic_on: false, ..g }), vec![0.0, 0.0]);
    }

    #[test]
    fn mix_clamps() {
        let mut out = vec![9.0; 7];
        mix(&[0.8, -0.8], &[0.8, -0.8], Gains::default(), &mut out);
        assert_eq!(out, vec![1.0, -1.0]);
    }

    #[test]
    fn levels_are_peaks_after_gain() {
        let mut out = Vec::new();
        let g = Gains { mic: 0.5, desk: 2.0, mic_on: true, desk_on: true };
        let l = mix(&[0.2, -0.6, 0.1, 0.0], &[0.1, 0.0, -0.3, 0.2], g, &mut out);
        assert!((l.mic - 0.3).abs() < 1e-6 && (l.desk - 0.6).abs() < 1e-6, "{l:?}");
    }

    #[test]
    fn take_pads_with_silence() {
        let mut q: VecDeque<f32> = vec![0.1, 0.2].into();
        assert_eq!(take(&mut q, 4), vec![0.1, 0.2, 0.0, 0.0]);
        assert!(q.is_empty());
    }

    #[test]
    fn take_drops_the_oldest_when_far_behind() {
        let mut q: VecDeque<f32> = (0..MAX_BACKLOG + 100).map(|i| i as f32).collect();
        let got = take(&mut q, 4);
        // what is left after taking is at most MAX_BACKLOG, and the newest sound is kept
        assert!(q.len() <= MAX_BACKLOG);
        assert_eq!(*q.back().unwrap(), (MAX_BACKLOG + 99) as f32);
        // 96 oldest dropped, the next 4 taken, exactly MAX_BACKLOG left
        assert_eq!(got, vec![96.0, 97.0, 98.0, 99.0]);
        assert_eq!(q.len(), MAX_BACKLOG);
    }
}

#[cfg(test)]
mod live_check {
    use super::*;

    /// Prints the meters for 3 s from the real default mic and the computer's sound (play something).
    #[test]
    #[ignore]
    fn live_audio_meters() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        let a = Audio::start(None, Some(Box::new(std::io::sink())), Arc::new(Mutex::new(Gains::default())), move |l| s.lock().unwrap().push(l), Default::default());
        std::thread::sleep(Duration::from_secs(3));
        a.stop();
        let v = seen.lock().unwrap();
        println!("mics: {:?}", input_devices());
        println!("{} level updates; max mic {:.3}, max desk {:.3}", v.len(), v.iter().map(|l| l.mic).fold(0.0, f32::max), v.iter().map(|l| l.desk).fold(0.0, f32::max));
        assert!(v.len() >= 50, "meters every 50 ms");
    }
}
