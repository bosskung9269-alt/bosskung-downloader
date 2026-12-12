// Checks GitHub Releases for a newer BossKung Downloader, downloads its Setup.exe and runs it.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{Read, Write};
use std::path::PathBuf;

/// "owner/repo" on GitHub. Each release must carry an asset named *Setup.exe
/// and a tag like v1.2.0 (see README).
pub const REPO: &str = "bosskung9269-alt/bosskung-downloader";
const USER_AGENT: &str = "BossKung-Downloader-Updater";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AppUpdate {
    pub version: String,
    pub notes: String,
    /// the "มีอะไรใหม่" bullet points of the release notes, as plain text
    #[serde(default)]
    pub changes: Vec<String>,
    pub url: String,
    pub size: u64,
    /// release date, "2026-12-12" (empty when GitHub gives none)
    #[serde(default)]
    pub published: String,
}

pub fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    let s = s.trim().trim_start_matches(['v', 'V']);
    let core = s.split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u32>());
    let major = it.next()?.ok()?;
    let minor = it.next().unwrap_or(Ok(0)).ok()?;
    let patch = it.next().unwrap_or(Ok(0)).ok()?;
    Some((major, minor, patch))
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

/// Reads a GitHub "latest release" response; None when it is not newer or has no setup file.
pub fn from_release(release: &Value, current: &str) -> Option<AppUpdate> {
    if release.get("draft").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let tag = release.get("tag_name")?.as_str()?;
    if !is_newer(tag, current) {
        return None;
    }
    let asset = release.get("assets")?.as_array()?.iter().find(|a| {
        a.get("name")
            .and_then(Value::as_str)
            .map(|n| n.to_ascii_lowercase().ends_with("setup.exe"))
            .unwrap_or(false)
    })?;
    let notes = release.get("body").and_then(Value::as_str).unwrap_or("").trim().to_string();
    Some(AppUpdate {
        version: tag.trim_start_matches(['v', 'V']).to_string(),
        changes: changes(&notes),
        notes,
        url: asset.get("browser_download_url")?.as_str()?.to_string(),
        size: asset.get("size").and_then(Value::as_u64).unwrap_or(0),
        published: release.get("published_at").and_then(Value::as_str).unwrap_or("").chars().take(10).collect(),
    })
}

/// Removes **bold**, `code` and [text](link) markup from one line of release notes.
fn plain(s: &str) -> String {
    let mut out = s.replace("**", "").replace('`', "");
    // [text](url) -> text
    while let (Some(a), Some(m)) = (out.find('['), out.find("](")) {
        let Some(end) = out[m..].find(')').map(|e| m + e) else { break };
        if a > m {
            break;
        }
        let text = out[a + 1..m].to_string();
        out.replace_range(a..=end, &text);
    }
    out.trim().to_string()
}

/// The bullet points under a "มีอะไรใหม่" / "What's new" heading; when there is no such
/// heading, every bullet point in the notes. At most 12.
pub fn changes(notes: &str) -> Vec<String> {
    let bullet = |l: &str| {
        let t = l.trim_start();
        t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")).map(plain)
    };
    let heading = |l: &str| {
        let low = l.to_lowercase();
        low.contains("มีอะไรใหม่") || low.contains("what's new") || low.contains("changelog")
    };
    let lines: Vec<&str> = notes.lines().collect();
    let mut picked = vec![];
    if let Some(start) = lines.iter().position(|l| heading(l)) {
        for l in &lines[start + 1..] {
            let t = l.trim();
            if let Some(b) = bullet(l) {
                picked.push(b);
            } else if !t.is_empty() && !picked.is_empty() {
                break; // the next paragraph or heading ends the list
            }
        }
    }
    if picked.is_empty() {
        picked = lines.iter().filter_map(|l| bullet(l)).collect();
    }
    picked.retain(|s| !s.is_empty());
    picked.truncate(12);
    picked
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(10))
        .timeout_read(std::time::Duration::from_secs(30))
        .build()
}

/// Ok(None) = up to date (or no release published yet).
pub fn check(current: &str) -> Result<Option<AppUpdate>, String> {
    if REPO.starts_with("OWNER/") {
        return Err("ยังไม่ได้ตั้งที่อยู่สำหรับตรวจอัปเดต (GitHub repo)".into());
    }
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    match agent()
        .get(&url)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "application/vnd.github+json")
        .call()
    {
        Ok(resp) => {
            let v: Value = resp.into_json().map_err(|e| format!("อ่านข้อมูลอัปเดตไม่ได้: {e}"))?;
            Ok(from_release(&v, current))
        }
        Err(ureq::Error::Status(404, _)) => Ok(None),
        Err(ureq::Error::Status(code, _)) => Err(format!("เซิร์ฟเวอร์อัปเดตตอบกลับ {code}")),
        Err(_) => Err("เชื่อมต่อเซิร์ฟเวอร์อัปเดตไม่ได้ — ตรวจสอบอินเทอร์เน็ต".into()),
    }
}

/// Downloads the setup into %TEMP%; progress(downloaded, total).
pub fn download(update: &AppUpdate, progress: &dyn Fn(u64, u64)) -> Result<PathBuf, String> {
    if !update.url.starts_with("https://github.com/") && !update.url.starts_with("https://objects.githubusercontent.com/") {
        return Err("ลิงก์อัปเดตไม่ถูกต้อง".into());
    }
    let resp = agent()
        .get(&update.url)
        .set("User-Agent", USER_AGENT)
        .call()
        .map_err(|e| format!("ดาวน์โหลดอัปเดตไม่สำเร็จ: {e}"))?;
    let total = resp
        .header("Content-Length")
        .and_then(|s| s.parse().ok())
        .unwrap_or(update.size);
    let dir = std::env::temp_dir().join("bosskung-update");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("BossKung-Downloader-Setup-v{}.exe", update.version));
    let mut out = std::fs::File::create(&path).map_err(|e| e.to_string())?;
    let mut reader = resp.into_reader();
    let mut buf = vec![0u8; 256 * 1024];
    let mut done: u64 = 0;
    let mut last = std::time::Instant::now();
    loop {
        let k = reader.read(&mut buf).map_err(|e| format!("ดาวน์โหลดอัปเดตขาดหาย: {e}"))?;
        if k == 0 {
            break;
        }
        out.write_all(&buf[..k]).map_err(|e| e.to_string())?;
        done += k as u64;
        if last.elapsed().as_millis() > 100 {
            last = std::time::Instant::now();
            progress(done, total);
        }
    }
    if total > 0 && done < total {
        return Err("ดาวน์โหลดอัปเดตไม่ครบ ลองใหม่อีกครั้ง".into());
    }
    progress(done, total.max(done));
    Ok(path)
}

/// Starts the setup in silent mode; it closes this app, installs, and opens the new version.
pub fn run_setup(path: &PathBuf) -> Result<(), String> {
    std::process::Command::new(path)
        .args(["--silent", "--relaunch"])
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("เปิดตัวติดตั้งอัปเดตไม่ได้: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// cargo test live_github -- --ignored : asks the real repo
    #[test]
    #[ignore]
    fn live_github() {
        assert_eq!(check(env!("CARGO_PKG_VERSION")).unwrap(), None);
        let up = check("0.9.0").unwrap().expect("release v1.0.0 should be newer than 0.9.0");
        println!("{up:?}");
        assert!(up.url.ends_with("Setup.exe"));
    }

    #[test]
    fn reads_whats_new_list() {
        let notes = "## BossKung Downloader v1.1.0\n\n**มีอะไรใหม่**\n- ย้ายปุ่มเข้าเมนู **Hamburger** (☰)\n- ปุ่ม `Check Update`\n\n**อัปเดต:** เปิดโปรแกรม\n- ไม่ใช่รายการนี้\n";
        assert_eq!(changes(notes), vec!["ย้ายปุ่มเข้าเมนู Hamburger (☰)", "ปุ่ม Check Update"]);
        let no_heading = "Fixes\n- one [link](https://x.y/z) here\n* two\nplain";
        assert_eq!(changes(no_heading), vec!["one link here", "two"]);
        assert!(changes("just text").is_empty());
    }

    #[test]
    fn versions() {
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("1.10"), Some((1, 10, 0)));
        assert_eq!(parse_version("v2.0.0-beta.1"), Some((2, 0, 0)));
        assert_eq!(parse_version("latest"), None);
        assert!(is_newer("v1.0.1", "1.0.0"));
        assert!(is_newer("1.10.0", "1.9.9"));
        assert!(!is_newer("v1.0.0", "1.0.0"));
        assert!(!is_newer("v0.9.0", "1.0.0"));
        assert!(!is_newer("nightly", "1.0.0"));
    }

    fn release(tag: &str) -> Value {
        json!({
            "tag_name": tag, "draft": false, "body": "แก้บั๊ก MP3\n", "published_at": "2026-12-12T08:30:00Z",
            "assets": [
                {"name": "notes.txt", "browser_download_url": "https://github.com/x/y/releases/download/v1/notes.txt", "size": 10},
                {"name": "BossKung-Downloader-Setup.exe", "browser_download_url": "https://github.com/x/y/releases/download/v1.1.0/BossKung-Downloader-Setup.exe", "size": 65000000}
            ]
        })
    }

    #[test]
    fn picks_setup_asset_of_newer_release() {
        let u = from_release(&release("v1.1.0"), "1.0.0").unwrap();
        assert_eq!(u.version, "1.1.0");
        assert!(u.url.ends_with("BossKung-Downloader-Setup.exe"));
        assert_eq!(u.size, 65_000_000);
        assert_eq!(u.notes, "แก้บั๊ก MP3");
        assert_eq!(u.published, "2026-12-12");
    }

    #[test]
    fn ignores_same_version_drafts_and_missing_setup() {
        assert_eq!(from_release(&release("v1.0.0"), "1.0.0"), None);
        let mut d = release("v2.0.0");
        d["draft"] = json!(true);
        assert_eq!(from_release(&d, "1.0.0"), None);
        let mut n = release("v2.0.0");
        n["assets"] = json!([]);
        assert_eq!(from_release(&n, "1.0.0"), None);
    }
}
