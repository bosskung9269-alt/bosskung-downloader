// "ส่วนประกอบที่จำเป็น": checks the programs the app runs (yt-dlp, FFmpeg, Deno, WebView2)
// and downloads missing or broken ones from their official sources, checksum-verified.
use crate::downloader::{self, Tools};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

const YTDLP_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe";
const YTDLP_SUMS: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/SHA2-256SUMS";
const FFMPEG_URL: &str = "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip";
const FFMPEG_SUM: &str = "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip.sha256";
const DENO_URL: &str = "https://github.com/denoland/deno/releases/latest/download/deno-x86_64-pc-windows-msvc.zip";
const DENO_SUM: &str = "https://github.com/denoland/deno/releases/latest/download/deno-x86_64-pc-windows-msvc.zip.sha256sum";
/// Chromaprint has no checksum file; GitHub's API lists each asset's SHA-256 ("digest").
const CHROMAPRINT_API: &str = "https://api.github.com/repos/acoustid/chromaprint/releases/latest";

#[derive(Serialize, Clone, Debug)]
pub struct Component {
    pub id: &'static str,
    pub name: &'static str,
    pub desc: &'static str,
    pub ok: bool,
    pub version: Option<String>,
    /// can be downloaded from inside the app (WebView2 cannot: the app needs it to start at all)
    pub fixable: bool,
    /// download size in bytes, roughly, for the button
    pub size: u64,
}

/// Runs `exe arg` and returns the first line of its output, or None when it does not run.
fn first_line(exe: &Path, arg: &str) -> Option<String> {
    if !exe.is_file() {
        return None;
    }
    let mut c = Command::new(exe);
    c.arg(arg).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    c.creation_flags(0x0800_0000);
    let out = c.output().ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout).lines().next().map(|l| l.trim().to_string())
}

/// "ffmpeg version 9.1-essentials_build-www.gyan.dev Copyright…" -> "9.1"
fn ffmpeg_version(line: &str) -> String {
    let v = line.split_whitespace().nth(2).unwrap_or("");
    match v.split_once("-git") {
        Some((date, _)) => date.to_string(), // git builds are named by date: 2026-06-01-git-…
        None => v.split(['-', '_']).next().unwrap_or(v).to_string(),
    }
}

pub fn status(tools: &Tools) -> Vec<Component> {
    let ytdlp = downloader::version(tools);
    let ffmpeg = tools.ffmpeg_dir.as_ref().and_then(|d| {
        let a = first_line(&d.join("ffmpeg.exe"), "-version")?;
        first_line(&d.join("ffprobe.exe"), "-version")?;
        Some(ffmpeg_version(&a))
    });
    let deno = tools
        .deno
        .as_ref()
        .and_then(|d| first_line(d, "--version"))
        .map(|l| l.split_whitespace().nth(1).unwrap_or("").to_string());
    let fpcalc = tools
        .fpcalc
        .as_ref()
        .and_then(|p| first_line(p, "-version"))
        .map(|l| l.split_whitespace().last().unwrap_or("").to_string());
    let webview = tauri::webview_version().ok();
    vec![
        Component { id: "ytdlp", name: "yt-dlp", desc: "ตัวโหลดวิดีโอจากเว็บต่าง ๆ", ok: ytdlp.is_some(), version: ytdlp, fixable: true, size: 18 << 20 },
        Component { id: "ffmpeg", name: "FFmpeg", desc: "รวมภาพกับเสียง แปลงเป็น MP3/WAV", ok: ffmpeg.is_some(), version: ffmpeg, fixable: true, size: 114 << 20 },
        Component { id: "deno", name: "Deno", desc: "จำเป็นสำหรับโหลดจาก YouTube", ok: deno.is_some(), version: deno, fixable: true, size: 43 << 20 },
        Component { id: "fpcalc", name: "Chromaprint (fpcalc)", desc: "ลายนิ้วมือเสียง สำหรับค้นหาเพลง", ok: fpcalc.is_some(), version: fpcalc, fixable: true, size: 2 << 20 },
        Component { id: "webview2", name: "WebView2", desc: "ใช้แสดงหน้าจอโปรแกรม (มากับ Windows)", ok: webview.is_some(), version: webview, fixable: false, size: 0 },
    ]
}

/// Folder the app reads its programs from: `bin` next to the exe.
pub fn bin_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Ok(exe.parent().ok_or("ไม่พบโฟลเดอร์โปรแกรม")?.join("bin"))
}

// ---------- checksums ----------

/// The first 64-character hex run in `text` (works for "HASH", "HASH  file" and "Hash : HASH").
pub fn find_sha256(text: &str) -> Option<String> {
    text.split(|c: char| !c.is_ascii_hexdigit())
        .find(|w| w.len() == 64)
        .map(|w| w.to_ascii_lowercase())
}

/// The hash for `file` in a SHA2-256SUMS listing ("<hash>  <file>" per line).
pub fn sha256_for(sums: &str, file: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let mut it = l.split_whitespace();
        let (h, f) = (it.next()?, it.next()?);
        (f.trim_start_matches('*') == file).then(|| h.to_ascii_lowercase()).filter(|h| h.len() == 64)
    })
}

// ---------- download / install ----------

#[derive(Serialize, Clone)]
pub struct Progress {
    pub id: String,
    /// "download" | "verify" | "install"
    pub stage: &'static str,
    pub done: u64,
    pub total: u64,
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(15))
        .timeout_read(std::time::Duration::from_secs(60))
        .user_agent("BossKung-Downloader")
        .build()
}

fn get_text(url: &str) -> Result<String, String> {
    agent()
        .get(url)
        .call()
        .map_err(|e| format!("ดาวน์โหลดไม่สำเร็จ: {e}"))?
        .into_string()
        .map_err(|e| e.to_string())
}

/// Downloads `url` to `dest` and returns its SHA-256 (hex).
pub fn download(url: &str, dest: &Path, report: &dyn Fn(u64, u64)) -> Result<String, String> {
    let resp = agent().get(url).call().map_err(|e| match e {
        ureq::Error::Status(code, _) => format!("เซิร์ฟเวอร์ตอบกลับ {code}"),
        _ => "เชื่อมต่อไม่ได้ — ตรวจสอบอินเทอร์เน็ต".into(),
    })?;
    let total: u64 = resp.header("Content-Length").and_then(|s| s.parse().ok()).unwrap_or(0);
    let mut reader = resp.into_reader();
    let mut out = std::fs::File::create(dest).map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let (mut done, mut last) = (0u64, std::time::Instant::now());
    loop {
        let k = reader.read(&mut buf).map_err(|e| format!("ดาวน์โหลดขาดหาย: {e}"))?;
        if k == 0 {
            break;
        }
        out.write_all(&buf[..k]).map_err(|e| e.to_string())?;
        hash.update(&buf[..k]);
        done += k as u64;
        if last.elapsed().as_millis() > 120 {
            last = std::time::Instant::now();
            report(done, total);
        }
    }
    if total > 0 && done < total {
        return Err("ดาวน์โหลดไม่ครบ ลองใหม่อีกครั้ง".into());
    }
    report(done, total.max(done));
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Copies `src` over `dest` via a temporary file, so a failed copy never leaves a half file.
fn put(src: &mut dyn Read, dest: &Path) -> Result<(), String> {
    let tmp = dest.with_extension("exe.new");
    let mut f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
    std::io::copy(src, &mut f).map_err(|e| e.to_string())?;
    drop(f);
    std::fs::rename(&tmp, dest).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("แทนที่ {} ไม่ได้ (ไฟล์อาจกำลังถูกใช้งาน): {e}", dest.file_name().unwrap_or_default().to_string_lossy())
    })
}

/// Extracts the zip entries whose name ends with one of `wanted` (e.g. "/bin/ffmpeg.exe") into `bin`.
fn extract(zip_path: &Path, wanted: &[(&str, &str)], bin: &Path) -> Result<(), String> {
    let file = std::fs::File::open(zip_path).map_err(|e| e.to_string())?;
    let mut z = zip::ZipArchive::new(file).map_err(|e| format!("ไฟล์ zip เสีย: {e}"))?;
    for (suffix, out_name) in wanted {
        let idx = (0..z.len())
            .find(|&i| z.name_for_index(i).map(|n| n == &suffix[1..] || n.ends_with(suffix)).unwrap_or(false))
            .ok_or_else(|| format!("ไม่พบ {out_name} ในไฟล์ที่โหลดมา"))?;
        let mut entry = z.by_index(idx).map_err(|e| e.to_string())?;
        put(&mut entry, &bin.join(out_name))?;
    }
    Ok(())
}

/// The Windows fpcalc zip of Chromaprint's latest release and its SHA-256, from GitHub's API.
pub fn chromaprint_asset(release: &serde_json::Value) -> Option<(String, String)> {
    release.get("assets")?.as_array()?.iter().find_map(|a| {
        let name = a.get("name")?.as_str()?;
        if !(name.starts_with("chromaprint-fpcalc-") && name.ends_with("-windows-x86_64.zip")) {
            return None;
        }
        let url = a.get("browser_download_url")?.as_str()?.to_string();
        let hash = find_sha256(a.get("digest")?.as_str()?)?;
        Some((url, hash))
    })
}

/// Downloads and installs one component into `bin`.
pub fn install(id: &str, bin: &Path, progress: &dyn Fn(Progress)) -> Result<(), String> {
    std::fs::create_dir_all(bin).map_err(|e| format!("สร้างโฟลเดอร์ bin ไม่ได้: {e}"))?;
    let tmp_dir = std::env::temp_dir().join("bosskung-deps");
    std::fs::create_dir_all(&tmp_dir).map_err(|e| e.to_string())?;
    let say = |stage, done, total| progress(Progress { id: id.to_string(), stage, done, total });
    let fp_asset;
    let (url, expected, file_name) = match id {
        "ytdlp" => (YTDLP_URL, sha256_for(&get_text(YTDLP_SUMS)?, "yt-dlp.exe"), "yt-dlp.exe"),
        "ffmpeg" => (FFMPEG_URL, find_sha256(&get_text(FFMPEG_SUM)?), "ffmpeg.zip"),
        "deno" => (DENO_URL, find_sha256(&get_text(DENO_SUM)?), "deno.zip"),
        "fpcalc" => {
            let rel: serde_json::Value = serde_json::from_str(&get_text(CHROMAPRINT_API)?).map_err(|e| e.to_string())?;
            fp_asset = chromaprint_asset(&rel).ok_or("ไม่พบไฟล์ fpcalc สำหรับ Windows ในรุ่นล่าสุด")?;
            (fp_asset.0.as_str(), Some(fp_asset.1.clone()), "fpcalc.zip")
        }
        _ => return Err(format!("ไม่รู้จักส่วนประกอบ {id}")),
    };
    let expected = expected.ok_or("อ่านค่า checksum จากเว็บทางการไม่ได้")?;
    let tmp = tmp_dir.join(file_name);
    let got = download(url, &tmp, &|d, t| say("download", d, t));
    let result = got.and_then(|hash| {
        say("verify", 0, 0);
        if hash != expected {
            return Err("ไฟล์ที่โหลดมาไม่ตรงกับ checksum ทางการ — ไม่ได้ติดตั้ง".into());
        }
        say("install", 0, 0);
        match id {
            "ytdlp" => put(&mut std::fs::File::open(&tmp).map_err(|e| e.to_string())?, &bin.join("yt-dlp.exe")),
            "ffmpeg" => extract(&tmp, &[("/bin/ffmpeg.exe", "ffmpeg.exe"), ("/bin/ffprobe.exe", "ffprobe.exe")], bin),
            "fpcalc" => extract(&tmp, &[("/fpcalc.exe", "fpcalc.exe")], bin),
            _ => extract(&tmp, &[("/deno.exe", "deno.exe")], bin),
        }
    });
    let _ = std::fs::remove_file(&tmp);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: &str = "ac8abef21e2c2a6a341cff7969b05497aad40390b22beb5ab1bd1cdcf8792df5";

    #[test]
    fn reads_checksum_formats() {
        assert_eq!(find_sha256(H).as_deref(), Some(H));
        let ps = "\nAlgorithm : SHA256\nHash      : EFDEB5D780FABA02B4AF2DDDAAAE6B360C188F97F0E43774DF56E0240B7AEADE\nPath      : C:\\a\\deno.zip\n";
        assert_eq!(find_sha256(ps).as_deref(), Some("efdeb5d780faba02b4af2dddaaae6b360c188f97f0e43774df56e0240b7aeade"));
        assert_eq!(find_sha256("no hash here"), None);
        let sums = format!("72dc239eb5d7706361f166198753981d5353ef2d44672d0a5034a57ce595b26d  yt-dlp\n{H}  yt-dlp.exe\n");
        assert_eq!(sha256_for(&sums, "yt-dlp.exe").as_deref(), Some(H));
        assert_eq!(sha256_for(&sums, "yt-dlp_x86.exe"), None);
    }

    #[test]
    fn picks_chromaprint_asset() {
        let rel = serde_json::json!({"assets": [
            {"name": "chromaprint-fpcalc-1.6.2-linux-x86_64.tar.gz", "browser_download_url": "https://x/linux", "digest": format!("sha256:{H}")},
            {"name": "chromaprint-fpcalc-1.6.2-windows-x86_64.zip", "browser_download_url": "https://x/win.zip", "digest": format!("sha256:{H}")}
        ]});
        assert_eq!(chromaprint_asset(&rel), Some(("https://x/win.zip".into(), H.into())));
    }

    #[test]
    fn ffmpeg_version_text() {
        assert_eq!(ffmpeg_version("ffmpeg version 9.1-essentials_build-www.gyan.dev Copyright (c) 2000-2026"), "9.1");
        assert_eq!(ffmpeg_version("ffmpeg version 2026-06-01-git-bf608f16fd-essentials_build-www.gyan.dev"), "2026-06-01");
    }

    /// cargo test live_deps -- --ignored : downloads Deno into a temp folder for real
    #[test]
    #[ignore]
    fn live_deps() {
        let bin = std::env::temp_dir().join("bk-deps-test");
        let _ = std::fs::remove_dir_all(&bin);
        for id in ["ytdlp", "ffmpeg", "deno", "fpcalc"] {
            install(id, &bin, &|_| {}).unwrap_or_else(|e| panic!("{id}: {e}"));
        }
        assert!(first_line(&bin.join("deno.exe"), "--version").unwrap().starts_with("deno "));
        let ff = first_line(&bin.join("ffmpeg.exe"), "-version").unwrap();
        println!("ffmpeg: {} / yt-dlp: {:?}", ffmpeg_version(&ff), first_line(&bin.join("yt-dlp.exe"), "--version"));
        assert!(first_line(&bin.join("ffprobe.exe"), "-version").is_some());
        let _ = std::fs::remove_dir_all(&bin);
    }
}
