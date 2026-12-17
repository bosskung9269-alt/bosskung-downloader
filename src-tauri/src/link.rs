//! `bosskung://download?url=…&mode=video|audio` links, opened by the YT Custom UI
//! browser extension. Only YouTube links may start a download by themselves; any
//! other page could open such a link, so those only fill the link box.

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Link {
    pub url: String,
    pub audio: bool,
    /// true: start downloading right away; false: just put the link in the box
    pub auto: bool,
}

pub fn parse(raw: &str) -> Option<Link> {
    let rest = raw.get(..11).filter(|s| s.eq_ignore_ascii_case("bosskung://")).map(|_| &raw[11..])?;
    let (path, query) = rest.split_once('?')?;
    if path.trim_end_matches('/') != "download" {
        return None;
    }
    let (mut url, mut audio) = (None, false);
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        match k {
            "url" => url = Some(decode(v)?),
            "mode" => audio = v == "audio",
            _ => {}
        }
    }
    let url = url.filter(|u| !u.is_empty() && !u.chars().any(char::is_control))?;
    let lower = url.to_ascii_lowercase();
    let after = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://"))?;
    let host = after.split(['/', '?', '#']).next().unwrap_or("");
    let auto = !host.contains('@') && {
        let host = host.split(':').next().unwrap_or("");
        host == "youtu.be" || host == "youtube.com" || host.ends_with(".youtube.com")
    };
    Some(Link { url, audio, auto })
}

/// Percent-decoding (`+` is a space); None for a broken escape or bytes that aren't UTF-8.
fn decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(url: &str, audio: bool, auto: bool) -> Option<Link> {
        Some(Link { url: url.into(), audio, auto })
    }

    #[test]
    fn a_youtube_video_link_starts_a_download() {
        let w = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        assert_eq!(parse("bosskung://download?url=https%3A%2F%2Fwww.youtube.com%2Fwatch%3Fv%3DdQw4w9WgXcQ&mode=video"), link(w, false, true));
        assert_eq!(parse("bosskung://download/?mode=audio&url=https%3A%2F%2Fwww.youtube.com%2Fwatch%3Fv%3DdQw4w9WgXcQ"), link(w, true, true));
        // no mode = video
        assert_eq!(parse("BOSSKUNG://download?url=https%3A%2F%2Fyoutu.be%2FdQw4w9WgXcQ"), link("https://youtu.be/dQw4w9WgXcQ", false, true));
        assert_eq!(parse("bosskung://download?url=https%3A%2F%2Fm.youtube.com%2Fshorts%2Fabc"), link("https://m.youtube.com/shorts/abc", false, true));
        assert_eq!(parse("bosskung://download?url=https%3A%2F%2Fmusic.youtube.com%2Fwatch%3Fv%3Dx"), link("https://music.youtube.com/watch?v=x", false, true));
    }

    #[test]
    fn links_from_other_sites_only_fill_the_box() {
        assert_eq!(parse("bosskung://download?url=https%3A%2F%2Fwww.tiktok.com%2F%40a%2Fvideo%2F1"), link("https://www.tiktok.com/@a/video/1", false, false));
        // look-alike hosts are not YouTube
        assert_eq!(parse("bosskung://download?url=https%3A%2F%2Fyoutube.com.evil.example%2Fwatch"), link("https://youtube.com.evil.example/watch", false, false));
        assert_eq!(parse("bosskung://download?url=https%3A%2F%2Fnotyoutube.com%2Fwatch"), link("https://notyoutube.com/watch", false, false));
        assert_eq!(parse("bosskung://download?url=https%3A%2F%2Fwww.youtube.com%40evil.example%2Fwatch"), link("https://www.youtube.com@evil.example/watch", false, false));
    }

    #[test]
    fn broken_or_foreign_links_are_refused() {
        assert_eq!(parse("bosskung://download"), None);
        assert_eq!(parse("bosskung://download?url="), None);
        assert_eq!(parse("bosskung://delete?url=https%3A%2F%2Fyoutu.be%2Fx"), None);
        assert_eq!(parse("https://www.youtube.com/watch?v=x"), None);
        assert_eq!(parse("bosskung://download?url=file%3A%2F%2F%2FC%3A%2Fx"), None);
        assert_eq!(parse("bosskung://download?url=javascript%3Aalert(1)"), None);
        assert_eq!(parse("bosskung://download?url=https%3A%2F%2Fyoutu.be%2Fx%0A--exec"), None);
        assert_eq!(parse("bosskung://download?url=%ZZ"), None);
    }

    #[test]
    fn plus_and_utf8_are_decoded() {
        assert_eq!(parse("bosskung://download?url=https%3A%2F%2Fwww.youtube.com%2Fresults%3Fq%3D%E0%B8%81+x"), link("https://www.youtube.com/results?q=ก x", false, true));
    }
}
