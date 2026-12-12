// "เพลงนี้คือเพลงอะไร?" - free song identification:
// 1. the song the site itself names (YouTube's "Music in this video" -> yt-dlp track/artist)
// 2. an audio fingerprint (Chromaprint fpcalc) looked up on AcoustID, details from MusicBrainz.
use crate::downloader::{last_error, ytdlp, Tools};
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// AcoustID application key (acoustid.org/new-application). Empty = fingerprint lookup off.
pub const ACOUSTID_KEY: &str = "trNsuVGCBI";

#[derive(Serialize, Clone, Debug, PartialEq, Default)]
pub struct Song {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub year: Option<String>,
    /// cover image (Cover Art Archive); may not exist
    pub cover: Option<String>,
    /// "metadata" (named by the site) or "fingerprint" (matched by sound)
    pub source: String,
    /// 0-100, only for fingerprint matches
    pub score: Option<u32>,
}

fn s<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str).filter(|x| !x.trim().is_empty())
}

/// The song the site names in the clip's info (YouTube music credits, SoundCloud, Bandcamp ...).
pub fn from_metadata(info: &Value) -> Option<Song> {
    let title = s(info, "track")?;
    let artist = s(info, "artist")
        .or_else(|| s(info, "creator"))
        .or_else(|| info.get("artists").and_then(Value::as_array).and_then(|a| a.first()).and_then(Value::as_str))?;
    Some(Song {
        title: title.to_string(),
        artist: artist.to_string(),
        album: s(info, "album").map(str::to_string),
        year: info
            .get("release_year")
            .and_then(Value::as_u64)
            .map(|y| y.to_string())
            .or_else(|| s(info, "release_date").map(|d| d.chars().take(4).collect())),
        cover: None,
        source: "metadata".into(),
        score: None,
    })
}

/// Reads `fpcalc -json` output: (duration seconds, fingerprint).
pub fn parse_fpcalc(out: &str) -> Option<(f64, String)> {
    let v: Value = serde_json::from_str(out.trim()).ok()?;
    Some((v.get("duration")?.as_f64()?, s(&v, "fingerprint")?.to_string()))
}

/// The best recording in an AcoustID lookup answer.
pub fn parse_acoustid(v: &Value) -> Option<Song> {
    if s(v, "status") != Some("ok") {
        return None;
    }
    let mut best: Option<(f64, Song)> = None;
    for r in v.get("results")?.as_array()? {
        let score = r.get("score").and_then(Value::as_f64).unwrap_or(0.0);
        if score < 0.4 {
            continue;
        }
        for rec in r.get("recordings").and_then(Value::as_array).into_iter().flatten() {
            let Some(title) = s(rec, "title") else { continue };
            let artist = rec
                .get("artists")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|x| s(x, "name")).collect::<Vec<_>>().join(", "))
                .unwrap_or_default();
            // prefer an album over singles/compilations for the album line and cover
            let groups = rec.get("releasegroups").and_then(Value::as_array).cloned().unwrap_or_default();
            let group = groups
                .iter()
                .find(|g| s(g, "type") == Some("Album") && g.get("secondarytypes").is_none())
                .or_else(|| groups.first());
            let song = Song {
                title: title.to_string(),
                artist,
                album: group.and_then(|g| s(g, "title")).map(str::to_string),
                year: None,
                cover: group.and_then(|g| s(g, "id")).map(|id| format!("https://coverartarchive.org/release-group/{id}/front-250")),
                source: "fingerprint".into(),
                score: Some((score * 100.0).round() as u32),
            };
            // more complete entries win ties (artist + album present)
            let rank = score + if song.artist.is_empty() { 0.0 } else { 0.01 } + if song.album.is_some() { 0.005 } else { 0.0 };
            if best.as_ref().map_or(true, |(b, _)| rank > *b) {
                best = Some((rank, song));
            }
        }
    }
    best.map(|(_, s)| s)
}

/// "youtube" / "spotify" search page for `query` (percent-encoded).
pub fn search_url(site: &str, query: &str) -> Option<String> {
    let q: String = query
        .trim()
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    if q.is_empty() {
        return None;
    }
    match site {
        "youtube" => Some(format!("https://www.youtube.com/results?search_query={q}")),
        "spotify" => Some(format!("https://open.spotify.com/search/{q}")),
        _ => None,
    }
}

fn hidden(c: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped())
}

/// Fingerprints a local audio/video file (first 120 s) and looks it up.
/// fpcalc reports the whole file's length, which is what AcoustID matches on.
pub fn identify_file(tools: &Tools, file: &Path) -> Result<Option<Song>, String> {
    let (duration, fp) = fingerprint(tools, file)?;
    lookup(&fp, &[duration.round() as u64])
}

fn fingerprint(tools: &Tools, file: &Path) -> Result<(f64, String), String> {
    if ACOUSTID_KEY.is_empty() {
        return Err("ยังไม่ได้ตั้งค่าบริการค้นหาเพลง (AcoustID)".into());
    }
    let fpcalc = tools.fpcalc.as_ref().ok_or("ไม่พบ fpcalc — ไปที่ ☰ → ส่วนประกอบที่จำเป็น เพื่อดาวน์โหลด")?;
    let out = hidden(&mut Command::new(fpcalc)).args(["-json", "-length", "120"]).arg(file).output().map_err(|e| e.to_string())?;
    parse_fpcalc(&String::from_utf8_lossy(&out.stdout)).ok_or_else(|| "อ่านเสียงจากไฟล์นี้ไม่ได้".into())
}

/// AcoustID only matches recordings whose length is close to `duration`, so when the real
/// song length is unknown the caller passes a few likely lengths; the first match wins.
fn lookup(fp: &str, durations: &[u64]) -> Result<Option<Song>, String> {
    for (i, d) in durations.iter().enumerate() {
        if i > 0 {
            std::thread::sleep(std::time::Duration::from_millis(350)); // AcoustID: max 3 requests/s
        }
        let resp = ureq::post("https://api.acoustid.org/v2/lookup")
            .timeout(std::time::Duration::from_secs(20))
            .send_form(&[
                ("client", ACOUSTID_KEY),
                ("duration", &d.to_string()),
                ("fingerprint", fp),
                ("meta", "recordings releasegroups compress"),
            ])
            .map_err(|e| format!("ติดต่อบริการค้นหาเพลงไม่ได้: {e}"))?;
        let v: Value = resp.into_json().map_err(|e| e.to_string())?;
        if let Some(song) = parse_acoustid(&v) {
            return Ok(Some(song));
        }
    }
    Ok(None)
}

/// Lengths to try: the clip's own length when the sample starts at its beginning (a song / MV
/// link), else the sample length and common song lengths.
pub fn durations_to_try(clip: Option<f64>, start: f64, sample: f64) -> Vec<u64> {
    match clip {
        Some(c) if start < 1.0 && c > 0.0 => vec![c.round() as u64],
        _ => {
            let mut v = vec![sample.round() as u64];
            for d in [210, 240, 180, 270, 300, 150] {
                if !v.contains(&d) {
                    v.push(d);
                }
            }
            v
        }
    }
}

/// Downloads `section` (default: the first 2 minutes) of a link's audio to %TEMP% and identifies it.
pub fn identify_url(tools: &Tools, url: &str, section: Option<[f64; 2]>) -> Result<Option<Song>, String> {
    if ACOUSTID_KEY.is_empty() {
        return Err("ยังไม่ได้ตั้งค่าบริการค้นหาเพลง (AcoustID)".into());
    }
    let dir = std::env::temp_dir().join(format!("bosskung-songid-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let [a, b] = section.unwrap_or([0.0, 120.0]);
    let mut c = ytdlp(tools);
    c.args(["--no-playlist", "--no-warnings", "-f", "bestaudio[ext=m4a]/bestaudio/best", "--download-sections"])
        .arg(format!("*{a}-{}", b.min(a + 180.0)))
        .args(["-o", "clip.%(ext)s", "--print", "after_move:BKDUR %(duration)s|%(filepath)s", "-P"])
        .arg(&dir);
    if let Some(d) = &tools.ffmpeg_dir {
        c.arg("--ffmpeg-location").arg(d);
    }
    let out = c.arg("--").arg(url.trim()).output().map_err(|e| e.to_string())?;
    let result = if out.status.success() {
        let printed = String::from_utf8_lossy(&out.stdout);
        let line = printed.lines().filter_map(|l| l.trim().strip_prefix("BKDUR ")).last().unwrap_or("");
        let (clip, file) = line.split_once('|').unwrap_or(("", line));
        let file = PathBuf::from(file.trim());
        if file.is_file() {
            fingerprint(tools, &file).and_then(|(sample, fp)| lookup(&fp, &durations_to_try(clip.trim().parse().ok(), a, sample)))
        } else {
            Err("โหลดเสียงตัวอย่างไม่สำเร็จ".into())
        }
    } else {
        Err(crate::progress::friendly_error(&last_error(&String::from_utf8_lossy(&out.stderr))))
    };
    let _ = std::fs::remove_dir_all(&dir);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_site_music_credits() {
        let v = json!({"title": "MV", "track": "Blinding Lights", "artist": "The Weeknd", "album": "After Hours", "release_year": 2020});
        let s = from_metadata(&v).unwrap();
        assert_eq!((s.title.as_str(), s.artist.as_str(), s.year.as_deref()), ("Blinding Lights", "The Weeknd", Some("2020")));
        assert!(from_metadata(&json!({"title": "vlog"})).is_none());
        assert!(from_metadata(&json!({"track": "x"})).is_none(), "a track without an artist is not enough");
    }

    /// BK_SONG=<link> cargo test --release live_songid -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_songid() {
        let url = std::env::var("BK_SONG").expect("BK_SONG");
        let bin = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin");
        let tools = Tools { ytdlp: bin.join("yt-dlp.exe"), ffmpeg_dir: Some(bin.clone()), deno: Some(bin.join("deno.exe")), fpcalc: Some(bin.join("fpcalc.exe")) };
        let section = std::env::var("BK_FROM").ok().and_then(|s| s.parse::<f64>().ok()).map(|a| [a, a + 60.0]);
        let song = identify_url(&tools, &url, section).unwrap();
        println!("{song:#?}");
        assert!(song.is_some(), "no match");
    }

    #[test]
    fn tries_the_right_song_lengths() {
        assert_eq!(durations_to_try(Some(212.6), 0.0, 120.0), vec![213]);
        let v = durations_to_try(Some(900.0), 95.0, 60.2);
        assert_eq!(v[0], 60);
        assert!(v.contains(&240) && v.len() == 7);
        assert_eq!(durations_to_try(None, 0.0, 180.0)[0], 180);
    }

    #[test]
    fn search_links() {
        assert_eq!(search_url("youtube", "A & B ก").as_deref(), Some("https://www.youtube.com/results?search_query=A%20%26%20B%20%E0%B8%81"));
        assert_eq!(search_url("spotify", "Song").as_deref(), Some("https://open.spotify.com/search/Song"));
        assert_eq!(search_url("evil", "x"), None);
        assert_eq!(search_url("youtube", "  "), None);
    }

    #[test]
    fn reads_fpcalc_and_acoustid() {
        assert_eq!(parse_fpcalc(r#"{"duration": 120.05, "fingerprint": "AQAD"}"#), Some((120.05, "AQAD".into())));
        assert_eq!(parse_fpcalc("garbage"), None);
        let v = json!({"status": "ok", "results": [
            {"score": 0.2, "recordings": [{"title": "Weak"}]},
            {"score": 0.93, "recordings": [
                {"title": "Song", "artists": [{"name": "A"}, {"name": "B"}], "releasegroups": [
                    {"id": "c1", "title": "Hits", "type": "Album", "secondarytypes": ["Compilation"]},
                    {"id": "a1", "title": "Debut", "type": "Album"}]},
                {"title": "Song"}
            ]}
        ]});
        let s = parse_acoustid(&v).unwrap();
        assert_eq!(s.title, "Song");
        assert_eq!(s.artist, "A, B");
        assert_eq!(s.album.as_deref(), Some("Debut"));
        assert_eq!(s.cover.as_deref(), Some("https://coverartarchive.org/release-group/a1/front-250"));
        assert_eq!(s.score, Some(93));
        assert!(parse_acoustid(&json!({"status": "ok", "results": []})).is_none());
        assert!(parse_acoustid(&json!({"status": "error"})).is_none());
    }
}
