// Reads yt-dlp's output lines and turns its errors into Thai messages.
use serde_json::Value;

pub const PROGRESS_TAG: &str = "BKP ";
pub const FILE_TAG: &str = "BKFILE ";

#[derive(Debug, PartialEq)]
pub enum Line {
    Progress {
        finished: bool,
        downloaded: u64,
        total: Option<u64>,
        speed: Option<f64>,
        eta: Option<u64>,
        filename: Option<String>,
        tmpfilename: Option<String>,
    },
    File(String),
    Error(String),
    Other,
}

pub fn parse_line(line: &str) -> Line {
    let line = line.trim_end();
    if let Some(rest) = line.strip_prefix(PROGRESS_TAG) {
        let Ok(v) = serde_json::from_str::<Value>(rest) else { return Line::Other };
        let num = |k: &str| v.get(k).and_then(Value::as_f64);
        let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        return Line::Progress {
            finished: v.get("status").and_then(Value::as_str) == Some("finished"),
            downloaded: num("downloaded_bytes").unwrap_or(0.0) as u64,
            total: num("total_bytes").or_else(|| num("total_bytes_estimate")).map(|x| x as u64),
            speed: num("speed"),
            eta: num("eta").map(|x| x as u64),
            filename: text("filename"),
            tmpfilename: text("tmpfilename"),
        };
    }
    if let Some(rest) = line.strip_prefix(FILE_TAG) {
        return Line::File(rest.to_string());
    }
    if let Some(rest) = line.strip_prefix("ERROR: ") {
        return Line::Error(rest.to_string());
    }
    Line::Other
}

/// yt-dlp's English error -> a Thai message the user can act on.
pub fn friendly_error(msg: &str) -> String {
    let m = msg.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| m.contains(w));
    if has(&["unsupported url", "is not a valid url"]) {
        return "ไม่รองรับลิงก์นี้ — ตรวจสอบว่าเป็นลิงก์ของคลิปโดยตรง".into();
    }
    if has(&["private", "login", "log in", "sign in", "cookies", "registered users", "confirm your age", "age-restricted"]) {
        return "คลิปนี้เป็นแบบส่วนตัว จำกัดอายุ หรือต้องล็อกอินก่อน จึงโหลดไม่ได้".into();
    }
    if has(&["http error 403", "forbidden"]) {
        return "เว็บไซต์ปฏิเสธการโหลดชั่วคราว (403) ลองกดโหลดใหม่อีกครั้ง หรือกด \"อัปเดตตัวโหลด\"".into();
    }
    if has(&["video unavailable", "has been removed", "not available", "does not exist", "http error 404"]) {
        return "ไม่พบคลิปนี้ — อาจถูกลบหรือถูกจำกัดในประเทศนี้".into();
    }
    if has(&["getaddrinfo", "timed out", "connection", "network is unreachable", "unable to download webpage", "ssl"]) {
        return "เชื่อมต่ออินเทอร์เน็ตหรือเว็บไซต์ไม่ได้ ลองใหม่อีกครั้ง".into();
    }
    if has(&["requested format is not available"]) {
        return "คุณภาพที่เลือกไม่มีแล้ว ลองกดดึงข้อมูลใหม่".into();
    }
    if has(&["ffmpeg"]) {
        return "รวมไฟล์ภาพกับเสียงไม่สำเร็จ (ffmpeg)".into();
    }
    if has(&["no space left", "disk full"]) {
        return "พื้นที่ดิสก์เต็ม".into();
    }
    if has(&["unable to extract", "no video formats"]) {
        return "อ่านคลิปจากลิงก์นี้ไม่ได้ ลองกด \"อัปเดตตัวโหลด\" แล้วลองใหม่".into();
    }
    format!("โหลดไม่สำเร็จ: {msg}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_progress_json() {
        let l = parse_line(r#"BKP {"status": "downloading", "downloaded_bytes": 1024, "total_bytes": null, "total_bytes_estimate": 4096.5, "speed": 2048.0, "eta": 3, "filename": "a.mp4", "tmpfilename": "a.mp4.part"}"#);
        assert_eq!(
            l,
            Line::Progress {
                finished: false,
                downloaded: 1024,
                total: Some(4096),
                speed: Some(2048.0),
                eta: Some(3),
                filename: Some("a.mp4".into()),
                tmpfilename: Some("a.mp4.part".into()),
            }
        );
    }

    #[test]
    fn parses_finished_with_nulls() {
        match parse_line(r#"BKP {"status": "finished", "downloaded_bytes": 10, "speed": null, "eta": null}"#) {
            Line::Progress { finished, speed, eta, total, .. } => {
                assert!(finished);
                assert_eq!((speed, eta, total), (None, None, None));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn parses_file_error_and_other() {
        assert_eq!(parse_line("BKFILE C:\\x\\คลิป [1080p60].mp4\r"), Line::File("C:\\x\\คลิป [1080p60].mp4".into()));
        assert_eq!(parse_line("ERROR: [youtube] x: Video unavailable"), Line::Error("[youtube] x: Video unavailable".into()));
        assert_eq!(parse_line("BKP not json"), Line::Other);
        assert_eq!(parse_line("[youtube] Extracting URL"), Line::Other);
    }

    #[test]
    fn thai_errors() {
        assert!(friendly_error("[youtube] x: Private video. Sign in if you've been granted access").contains("ส่วนตัว"));
        assert!(friendly_error("Unsupported URL: https://example.com").contains("ไม่รองรับ"));
        assert!(friendly_error("[youtube] x: Video unavailable").contains("ไม่พบคลิป"));
        assert!(friendly_error("Unable to download webpage: <urlopen error [Errno 11001] getaddrinfo failed>").contains("อินเทอร์เน็ต"));
        assert!(friendly_error("something odd").starts_with("โหลดไม่สำเร็จ"));
    }
}
