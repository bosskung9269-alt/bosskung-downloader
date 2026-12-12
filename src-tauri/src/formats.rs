// Turns yt-dlp's JSON (`yt-dlp -J`) into the list of qualities the user picks from:
// one entry per resolution + frame rate, frame rates above 60 left out.
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

pub const MAX_FPS: u32 = 60;

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Quality {
    /// e.g. "1080p60"
    pub label: String,
    /// yt-dlp `-f` value
    pub selector: String,
    /// the short side in pixels (1080 for both 1920x1080 and a 1080x1920 Short)
    pub p: u32,
    pub fps: u32,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// "H.264", "VP9", "AV1", "H.265" or ""
    pub codec: String,
    /// estimated bytes, video + audio
    pub size: Option<u64>,
}

#[derive(Serialize, Debug)]
pub struct VideoInfo {
    pub title: String,
    pub thumbnail: Option<String>,
    pub duration: Option<f64>,
    pub platform: String,
    pub uploader: Option<String>,
    pub url: String,
    pub qualities: Vec<Quality>,
    /// "youtube:abc123" - the same clip gets the same key, used to spot repeat downloads
    pub key: String,
    /// YYYYMMDD
    pub upload_date: Option<String>,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct PlaylistEntry {
    pub url: String,
    pub title: String,
    pub duration: Option<f64>,
    pub thumbnail: Option<String>,
    pub key: String,
}

#[derive(Serialize, Debug)]
pub struct PlaylistInfo {
    pub title: String,
    pub uploader: Option<String>,
    pub platform: String,
    pub url: String,
    pub entries: Vec<PlaylistEntry>,
}

pub const MAX_PLAYLIST: usize = 500;

/// A playlist page or a channel page (not a single clip that happens to carry &list=).
pub fn is_playlist_url(url: &str) -> bool {
    let u = url.to_ascii_lowercase();
    let u = u.split('#').next().unwrap_or("");
    if u.contains("youtube.com/playlist") {
        return true;
    }
    if u.contains("youtube.com/@") || u.contains("youtube.com/channel/") || u.contains("youtube.com/c/") {
        return !u.contains("/watch") && !u.contains("/shorts/");
    }
    false
}

/// The list id of a watch?v=…&list=… link when it is a real playlist (not a Mix "RD…" radio).
pub fn playlist_of_watch_url(url: &str) -> Option<String> {
    let q = url.split_once('?')?.1;
    let list = q.split('&').find_map(|kv| kv.strip_prefix("list="))?;
    let list = list.split('#').next().unwrap_or(list);
    (!list.is_empty() && !list.starts_with("RD") && !list.starts_with("UL")).then(|| list.to_string())
}

pub fn clip_key(extractor: &str, id: &str) -> String {
    if extractor.is_empty() || id.is_empty() {
        return String::new();
    }
    format!("{}:{}", extractor.to_ascii_lowercase(), id)
}

pub fn parse_playlist(root: &Value) -> PlaylistInfo {
    let empty = vec![];
    let ie = s(root, "ie_key").or_else(|| s(root, "extractor_key")).unwrap_or("");
    let entries = root
        .get("entries")
        .and_then(Value::as_array)
        .unwrap_or(&empty)
        .iter()
        .filter_map(|e| {
            let url = s(e, "url").or_else(|| s(e, "webpage_url"))?;
            let url = if url.starts_with("http") { url.to_string() } else { format!("https://www.youtube.com/watch?v={url}") };
            let thumb = s(e, "thumbnail").map(str::to_string).or_else(|| {
                e.get("thumbnails").and_then(Value::as_array).and_then(|t| t.last()).and_then(|t| s(t, "url")).map(str::to_string)
            });
            let title = s(e, "title").unwrap_or("(ไม่มีชื่อ)");
            // flat entries of deleted/private videos come back with these titles
            if title == "[Deleted video]" || title == "[Private video]" {
                return None;
            }
            Some(PlaylistEntry {
                key: clip_key(s(e, "ie_key").unwrap_or(ie), s(e, "id").unwrap_or("")),
                url,
                title: title.to_string(),
                duration: f(e, "duration"),
                thumbnail: thumb,
            })
        })
        .take(MAX_PLAYLIST)
        .collect();
    PlaylistInfo {
        title: s(root, "title").unwrap_or("Playlist").to_string(),
        uploader: s(root, "uploader").or_else(|| s(root, "channel")).map(str::to_string),
        platform: platform_name(root),
        url: s(root, "webpage_url").or_else(|| s(root, "original_url")).unwrap_or("").to_string(),
        entries,
    }
}

/// The yt-dlp -f value for a playlist-wide quality ("best", "1080", "720").
pub fn preset_selector(preset: &str) -> String {
    let h = match preset {
        "1080" => "[height<=1080]",
        "720" => "[height<=720]",
        _ => "",
    };
    format!("bv*{h}[fps<=?60][dynamic_range=?SDR]+ba[ext=m4a]/bv*{h}[fps<=?60]+ba[ext=m4a]/bv*{h}[fps<=?60]+ba/b{h}[fps<=?60]/b{h}/b")
}

pub fn codec_name(vcodec: &str) -> &'static str {
    let v = vcodec.to_ascii_lowercase();
    if v.starts_with("avc") || v.starts_with("h264") {
        "H.264"
    } else if v.starts_with("vp9") || v.starts_with("vp09") {
        "VP9"
    } else if v.starts_with("av01") || v.starts_with("av1") {
        "AV1"
    } else if v.starts_with("hev") || v.starts_with("hvc") || v.starts_with("h265") || v.starts_with("bytevc1") {
        "H.265"
    } else {
        ""
    }
}

// Same resolution and frame rate: H.264 first (plays and edits everywhere), then the rest.
fn codec_rank(name: &str) -> u8 {
    match name {
        "H.264" => 4,
        "VP9" | "H.265" => 3,
        "AV1" => 2,
        _ => 1,
    }
}

fn s<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}
fn f(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(Value::as_f64)
}
fn u(v: &Value, k: &str) -> Option<u32> {
    f(v, k).filter(|x| *x > 0.0).map(|x| x.round() as u32)
}

fn has_video(fmt: &Value) -> bool {
    if s(fmt, "vcodec") == Some("none") || s(fmt, "ext") == Some("mhtml") {
        return false;
    }
    u(fmt, "height").is_some()
}

fn has_audio(fmt: &Value) -> bool {
    matches!(s(fmt, "acodec"), Some(a) if a != "none")
}

fn est_size(fmt: &Value, duration: Option<f64>) -> Option<u64> {
    if let Some(b) = f(fmt, "filesize").or_else(|| f(fmt, "filesize_approx")) {
        return Some(b as u64);
    }
    match (f(fmt, "tbr"), duration) {
        (Some(tbr), Some(d)) => Some((tbr * d * 125.0) as u64), // kbit/s -> bytes
        _ => None,
    }
}

pub fn platform_name(info: &Value) -> String {
    let key = s(info, "extractor_key").unwrap_or("").to_ascii_lowercase();
    let name = match key.as_str() {
        k if k.starts_with("youtube") => "YouTube",
        k if k.starts_with("tiktok") => "TikTok",
        k if k.starts_with("facebook") => "Facebook",
        k if k.starts_with("instagram") => "Instagram",
        k if k.starts_with("twitter") => "X / Twitter",
        _ => "",
    };
    if !name.is_empty() {
        return name.to_string();
    }
    s(info, "extractor_key")
        .or_else(|| s(info, "webpage_url_domain"))
        .unwrap_or("เว็บไซต์")
        .to_string()
}

pub fn qualities(info: &Value) -> Vec<Quality> {
    let empty = vec![];
    let formats = info.get("formats").and_then(Value::as_array).unwrap_or(&empty);
    let duration = f(info, "duration");

    // biggest audio-only stream, used for size estimates of video-only formats
    let audio_size = formats
        .iter()
        .filter(|x| !has_video(x) && has_audio(x))
        .filter_map(|x| est_size(x, duration))
        .max()
        .unwrap_or(0);

    // (p, fps) -> (rank, tbr, format)
    let mut best: BTreeMap<(u32, u32), (u8, f64, &Value)> = BTreeMap::new();
    for fmt in formats.iter().filter(|x| has_video(x)) {
        let height = u(fmt, "height").unwrap();
        let p = u(fmt, "width").map_or(height, |w| w.min(height));
        let fps = u(fmt, "fps").unwrap_or(0);
        if fps > MAX_FPS {
            continue;
        }
        // SDR beats HDR (HDR looks washed out in most players and editors), then codec, then bitrate
        let sdr = matches!(s(fmt, "dynamic_range"), None | Some("SDR")) as u8;
        let rank = sdr * 10 + codec_rank(codec_name(s(fmt, "vcodec").unwrap_or("")));
        let tbr = f(fmt, "tbr").unwrap_or(0.0);
        let better = match best.get(&(p, fps)) {
            None => true,
            Some((r, t, _)) => (rank, tbr) > (*r, *t),
        };
        if better {
            best.insert((p, fps), (rank, tbr, fmt));
        }
    }

    let mut out: Vec<Quality> = best
        .into_iter()
        .map(|((p, fps), (_, _, fmt))| {
            let id = s(fmt, "format_id").unwrap_or("best");
            let with_audio = has_audio(fmt);
            let selector = if with_audio {
                id.to_string()
            } else {
                format!("{id}+bestaudio[ext=m4a]/{id}+bestaudio/{id}")
            };
            let size = est_size(fmt, duration).map(|b| if with_audio { b } else { b + audio_size });
            Quality {
                label: if fps > 0 { format!("{p}p{fps}") } else { format!("{p}p") },
                selector,
                p,
                fps,
                width: u(fmt, "width"),
                height: u(fmt, "height"),
                codec: codec_name(s(fmt, "vcodec").unwrap_or("")).to_string(),
                size,
            }
        })
        .collect();
    out.sort_by(|a, b| (b.p, b.fps).cmp(&(a.p, a.fps)));
    out
}

pub fn parse_info(root: &Value) -> VideoInfo {
    // a playlist page with --no-playlist can still come back wrapped: take the first entry
    let info = root
        .get("entries")
        .and_then(Value::as_array)
        .and_then(|e| e.first())
        .unwrap_or(root);
    VideoInfo {
        title: s(info, "title").unwrap_or("(ไม่มีชื่อ)").to_string(),
        thumbnail: s(info, "thumbnail").map(str::to_string),
        duration: f(info, "duration"),
        platform: platform_name(info),
        uploader: s(info, "uploader").or_else(|| s(info, "channel")).map(str::to_string),
        url: s(info, "webpage_url").or_else(|| s(info, "original_url")).unwrap_or("").to_string(),
        qualities: qualities(info),
        key: clip_key(s(info, "extractor_key").unwrap_or(""), s(info, "id").unwrap_or("")),
        upload_date: s(info, "upload_date").map(str::to_string),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn youtube() -> Value {
        json!({
            "title": "Test 4K", "extractor_key": "Youtube", "duration": 100.0,
            "thumbnail": "https://i.ytimg.com/x.jpg", "webpage_url": "https://www.youtube.com/watch?v=x",
            "formats": [
                {"format_id": "sb0", "ext": "mhtml", "vcodec": "none", "acodec": "none", "height": 90, "width": 160},
                {"format_id": "140", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2", "filesize": 1_600_000},
                {"format_id": "251", "ext": "webm", "vcodec": "none", "acodec": "opus", "filesize": 1_700_000},
                {"format_id": "18", "ext": "mp4", "vcodec": "avc1.42001E", "acodec": "mp4a.40.2", "height": 360, "width": 640, "fps": 30, "tbr": 500.0},
                {"format_id": "299", "ext": "mp4", "vcodec": "avc1.64002a", "acodec": "none", "height": 1080, "width": 1920, "fps": 60, "tbr": 4000.0, "filesize": 50_000_000},
                {"format_id": "303", "ext": "webm", "vcodec": "vp9", "acodec": "none", "height": 1080, "width": 1920, "fps": 60, "tbr": 4500.0},
                {"format_id": "137", "ext": "mp4", "vcodec": "avc1.640028", "acodec": "none", "height": 1080, "width": 1920, "fps": 30, "tbr": 3000.0},
                {"format_id": "315", "ext": "webm", "vcodec": "vp9", "acodec": "none", "height": 2160, "width": 3840, "fps": 60, "tbr": 20000.0},
                {"format_id": "401", "ext": "mp4", "vcodec": "av01.0.13M.08", "acodec": "none", "height": 2160, "width": 3840, "fps": 60, "tbr": 18000.0},
                {"format_id": "999", "ext": "mp4", "vcodec": "avc1", "acodec": "none", "height": 1080, "width": 1920, "fps": 120, "tbr": 9000.0}
            ]
        })
    }

    #[test]
    fn groups_by_resolution_and_fps_highest_first() {
        let q = qualities(&youtube());
        let labels: Vec<&str> = q.iter().map(|x| x.label.as_str()).collect();
        assert_eq!(labels, vec!["2160p60", "1080p60", "1080p30", "360p30"]);
    }

    #[test]
    fn drops_frame_rates_above_60_and_storyboards() {
        let q = qualities(&youtube());
        assert!(q.iter().all(|x| x.fps <= 60));
        assert!(q.iter().all(|x| !x.selector.contains("sb0")));
    }

    #[test]
    fn prefers_h264_at_same_resolution_and_fps() {
        let q = qualities(&youtube());
        let hd60 = q.iter().find(|x| x.label == "1080p60").unwrap();
        assert_eq!(hd60.codec, "H.264");
        assert!(hd60.selector.starts_with("299+bestaudio"));
        // 4K has no H.264: VP9 beats AV1
        let uhd = q.iter().find(|x| x.label == "2160p60").unwrap();
        assert_eq!(uhd.codec, "VP9");
    }

    #[test]
    fn video_only_adds_audio_and_size_includes_it() {
        let q = qualities(&youtube());
        let hd60 = q.iter().find(|x| x.label == "1080p60").unwrap();
        assert_eq!(hd60.selector, "299+bestaudio[ext=m4a]/299+bestaudio/299");
        assert_eq!(hd60.size, Some(50_000_000 + 1_700_000));
        // a format that already has sound is used alone
        let sd = q.iter().find(|x| x.label == "360p30").unwrap();
        assert_eq!(sd.selector, "18");
        assert_eq!(sd.size, Some(500 * 100 * 125));
    }

    #[test]
    fn prefers_sdr_over_higher_bitrate_hdr() {
        let v = json!({"formats": [
            {"format_id": "337", "vcodec": "vp09.02.51.10", "acodec": "none", "height": 2160, "width": 3840, "fps": 60, "tbr": 28187.0, "dynamic_range": "HDR10"},
            {"format_id": "315", "vcodec": "vp9", "acodec": "none", "height": 2160, "width": 3840, "fps": 60, "tbr": 25631.0, "dynamic_range": "SDR"},
            {"format_id": "701", "vcodec": "av01.0.13M.10", "acodec": "none", "height": 2160, "width": 3840, "fps": 60, "tbr": 27158.0, "dynamic_range": "HDR10"}
        ]});
        assert!(qualities(&v)[0].selector.starts_with("315+"));
    }

    #[test]
    fn vertical_video_uses_short_side_for_label() {
        let v = json!({"extractor_key": "TikTok", "formats": [
            {"format_id": "h264_540p", "vcodec": "h264", "acodec": "aac", "width": 576, "height": 1024, "fps": 30},
            {"format_id": "bytevc1_1080p", "vcodec": "bytevc1", "acodec": "aac", "width": 1080, "height": 1920, "fps": 30, "tbr": 1500.0},
            {"format_id": "h264_1080p", "vcodec": "h264", "acodec": "aac", "width": 1080, "height": 1920, "fps": 30, "tbr": 1200.0}
        ]});
        let q = qualities(&v);
        let labels: Vec<&str> = q.iter().map(|x| x.label.as_str()).collect();
        assert_eq!(labels, vec!["1080p30", "576p30"]);
        assert_eq!(q[0].selector, "h264_1080p");
        assert_eq!(platform_name(&v), "TikTok");
    }

    #[test]
    fn missing_fps_and_codec_still_listed() {
        let v = json!({"extractor_key": "Facebook", "formats": [
            {"format_id": "hd", "height": 720, "width": 1280},
            {"format_id": "sd", "height": 360, "width": 640}
        ]});
        let q = qualities(&v);
        assert_eq!(q[0].label, "720p");
        assert_eq!(q[0].selector, "hd+bestaudio[ext=m4a]/hd+bestaudio/hd");
    }

    #[test]
    fn playlist_urls() {
        assert!(is_playlist_url("https://www.youtube.com/playlist?list=PLabc"));
        assert!(is_playlist_url("https://www.youtube.com/@SomeChannel/videos"));
        assert!(!is_playlist_url("https://www.youtube.com/watch?v=x&list=PLabc"));
        assert!(!is_playlist_url("https://www.tiktok.com/@user/video/1"));
        assert_eq!(playlist_of_watch_url("https://www.youtube.com/watch?v=x&list=PLabc&index=2").as_deref(), Some("PLabc"));
        assert_eq!(playlist_of_watch_url("https://www.youtube.com/watch?v=rVG0yP9Nx3o&list=RDrVG0yP9Nx3o&start_radio=1"), None);
        assert_eq!(playlist_of_watch_url("https://www.youtube.com/watch?v=x"), None);
    }

    #[test]
    fn parses_flat_playlist() {
        let v = json!({"_type": "playlist", "title": "My list", "uploader": "Ch", "extractor_key": "YoutubeTab",
            "webpage_url": "https://www.youtube.com/playlist?list=PL1", "entries": [
            {"ie_key": "Youtube", "id": "aaa", "url": "https://www.youtube.com/watch?v=aaa", "title": "One", "duration": 61.0,
             "thumbnails": [{"url": "s.jpg"}, {"url": "b.jpg"}]},
            {"ie_key": "Youtube", "id": "bbb", "url": "bbb", "title": "[Private video]"},
            {"ie_key": "Youtube", "id": "ccc", "url": "ccc", "title": "Three"}
        ]});
        let p = parse_playlist(&v);
        assert_eq!(p.title, "My list");
        assert_eq!(p.entries.len(), 2);
        assert_eq!(p.entries[0].thumbnail.as_deref(), Some("b.jpg"));
        assert_eq!(p.entries[0].key, "youtube:aaa");
        assert_eq!(p.entries[1].url, "https://www.youtube.com/watch?v=ccc");
        assert!(preset_selector("720").starts_with("bv*[height<=720]"));
    }

    #[test]
    fn parse_info_unwraps_playlist_entry() {
        let v = json!({"_type": "playlist", "entries": [youtube()]});
        let info = parse_info(&v);
        assert_eq!(info.title, "Test 4K");
        assert_eq!(info.platform, "YouTube");
        assert_eq!(info.qualities.len(), 4);
    }
}
