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
        self.last = now;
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

    #[test]
    fn srt_has_numbered_cues_with_times() {
        let s = srt(&[Cue { start: 1.5, end: 3.25, text: "สวัสดี".into() }, Cue { start: 3661.0, end: 3662.0, text: "บาย".into() }]);
        assert_eq!(s, "1\n00:00:01,500 --> 00:00:03,250\nสวัสดี\n\n2\n01:01:01,000 --> 01:01:02,000\nบาย\n");
    }
}
