// The ไลฟ์ tab's settings: what to capture, the canvas, the sound, and the destinations. Kept in
// %APPDATA%\BossKung Downloader\live.json; stream keys are stored only encrypted with DPAPI (readable by
// this Windows user on this computer) and never leave the process as plain text except to ffmpeg.
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Encoder {
    Nvenc,
    X264,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Canvas {
    /// 720 | 1080 | 1440 | 2160 (16:9)
    pub height: u32,
    /// 30 | 60
    pub fps: u32,
    pub encoder: Encoder,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Source {
    Screen { monitor: u32 },
    Window { title: String },
}

/// The webcam over the picture; x, y, w are shares (0..1) of the canvas, the height follows the camera.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Camera {
    pub device: Option<String>,
    pub x: f32,
    pub y: f32,
    pub w: f32,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Youtube,
    Facebook,
    Tiktok,
    Custom,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Destination {
    pub id: String,
    pub platform: Platform,
    pub name: String,
    pub url: String,
    /// plain text in memory only; on disk it is DPAPI-encrypted (see `save_to`)
    pub key: String,
    pub enabled: bool,
    /// 9:16 (centre crop of the canvas)
    pub vertical: bool,
    pub height: u32,
    pub fps: u32,
    pub kbps: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct LiveConfig {
    pub source: Source,
    pub camera: Camera,
    pub canvas: Canvas,
    pub mic: Option<String>,
    pub mic_volume: f32,
    pub desktop_volume: f32,
    pub destinations: Vec<Destination>,
}

impl Default for LiveConfig {
    fn default() -> Self {
        LiveConfig {
            source: Source::Screen { monitor: 0 },
            camera: Camera { device: None, x: 0.72, y: 0.68, w: 0.25 },
            canvas: Canvas { height: 1080, fps: 60, encoder: Encoder::Nvenc },
            mic: None,
            mic_volume: 1.0,
            desktop_volume: 1.0,
            destinations: Vec::new(),
        }
    }
}

pub fn default_url(p: Platform) -> &'static str {
    match p {
        Platform::Youtube => "rtmp://a.rtmp.youtube.com/live2",
        Platform::Facebook => "rtmps://live-api-s.facebook.com:443/rtmp/",
        // TikTok gives each eligible account its own server URL; Custom is whatever the user pastes
        Platform::Tiktok | Platform::Custom => "",
    }
}

fn platform_name(p: Platform) -> &'static str {
    match p {
        Platform::Youtube => "YouTube",
        Platform::Facebook => "Facebook",
        Platform::Tiktok => "TikTok",
        Platform::Custom => "RTMP",
    }
}

/// (largest picture height, kbps) the platform takes; None = no limit.
fn caps(p: Platform, vertical: bool) -> Option<(u32, u32)> {
    match p {
        Platform::Youtube => Some((2160, 51000)),
        Platform::Facebook => Some((1080, 9000)),
        Platform::Tiktok => Some((if vertical { 1920 } else { 1080 }, 6000)),
        Platform::Custom => None,
    }
}

/// kbps the platform guides recommend for this size.
pub fn default_kbps(height: u32, fps: u32, vertical: bool) -> u32 {
    if vertical {
        return 6000;
    }
    let hi = fps > 30;
    match height {
        h if h >= 2160 => if hi { 35000 } else { 25000 },
        h if h >= 1440 => if hi { 18000 } else { 13000 },
        h if h >= 1080 => if hi { 9000 } else { 6000 },
        _ => if hi { 6000 } else { 4000 },
    }
}

/// Thai sentences for what will not work as set (the settings are kept as they are).
pub fn warnings(c: &LiveConfig, has_nvenc: bool) -> Vec<String> {
    let mut w = Vec::new();
    if !has_nvenc && c.canvas.height > 1080 {
        w.push(format!("ไม่พบการ์ดจอ NVIDIA: ภาพหลักทำได้สูงสุด 1080p (ตอนนี้ตั้ง {}p)", c.canvas.height));
    }
    for d in c.destinations.iter().filter(|d| d.enabled) {
        let who = format!("{} · {}", d.name, platform_name(d.platform));
        if let Some((h, kbps)) = caps(d.platform, d.vertical) {
            if d.height > h || d.kbps > kbps {
                w.push(format!(
                    "{who}: รับสูงสุด {h}p และ {} Mbps (ตั้งไว้ {}p, {} Mbps)",
                    kbps / 1000, d.height, d.kbps as f32 / 1000.0
                ));
            }
        }
        if !d.vertical && d.height > c.canvas.height {
            w.push(format!("{who}: {}p ใหญ่กว่าภาพหลัก {}p ภาพจะไม่คมขึ้น", d.height, c.canvas.height));
        }
        if d.url.trim().is_empty() {
            w.push(format!("{who}: ยังไม่ได้ใส่ server URL"));
        }
        if d.key.trim().is_empty() {
            w.push(format!("{who}: ยังไม่ได้ใส่ stream key"));
        }
    }
    w
}

/// "••••" + the last 4 characters, for showing a key.
pub fn masked(key: &str) -> String {
    if key.is_empty() {
        return String::new();
    }
    let tail: String = key.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    format!("••••{tail}")
}

/// The config for the page: every key masked.
pub fn masked_copy(c: &LiveConfig) -> LiveConfig {
    let mut m = c.clone();
    for d in &mut m.destinations {
        d.key = masked(&d.key);
    }
    m
}

/// The page sends keys back masked when the user did not change them: take those from `stored`
/// (same destination id). A key the user typed is kept as typed.
pub fn with_keys(mut c: LiveConfig, stored: &LiveConfig) -> LiveConfig {
    for d in &mut c.destinations {
        if d.key.starts_with("••••") {
            d.key = stored.destinations.iter().find(|s| s.id == d.id && masked(&s.key) == d.key).map(|s| s.key.clone()).unwrap_or_default();
        }
    }
    c
}

fn file() -> PathBuf {
    let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
    PathBuf::from(base).join("BossKung Downloader").join("live.json")
}

pub fn load() -> LiveConfig {
    load_from(&file())
}

pub fn save(c: &LiveConfig) -> Result<(), String> {
    save_to(&file(), c)
}

const SEALED: &str = "dpapi:";

pub fn load_from(path: &Path) -> LiveConfig {
    let mut c: LiveConfig = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    for d in &mut c.destinations {
        // a key that cannot be opened (another Windows user, another PC) is dropped, not shown
        d.key = d.key.strip_prefix(SEALED).and_then(unprotect).unwrap_or_default();
    }
    c
}

pub fn save_to(path: &Path, c: &LiveConfig) -> Result<(), String> {
    let mut disk = c.clone();
    for d in &mut disk.destinations {
        d.key = if d.key.is_empty() { String::new() } else { format!("{SEALED}{}", protect(&d.key)?) };
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, serde_json::to_string_pretty(&disk).unwrap()).map_err(|e| e.to_string())
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// DPAPI (this Windows user), as hex.
fn protect(plain: &str) -> Result<String, String> {
    dpapi(plain.as_bytes(), true).map(|b| hex(&b)).ok_or_else(|| "เข้ารหัส stream key ไม่ได้".to_string())
}

fn unprotect(sealed: &str) -> Option<String> {
    dpapi(&unhex(sealed)?, false).and_then(|b| String::from_utf8(b).ok())
}

fn dpapi(data: &[u8], seal: bool) -> Option<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN};
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    // SAFETY: input points at `data` for the call; out is filled by Windows and freed with LocalFree below.
    let ok = unsafe {
        if seal {
            CryptProtectData(&input, std::ptr::null(), std::ptr::null(), std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        }
    };
    if ok == 0 || out.pbData.is_null() {
        return None;
    }
    // SAFETY: Windows returned cbData bytes at pbData.
    let bytes = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
    unsafe { LocalFree(out.pbData as _) };
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dest(platform: Platform, height: u32, vertical: bool) -> Destination {
        Destination {
            id: "d1".into(),
            platform,
            name: "test".into(),
            url: "rtmp://example.invalid/app".into(),
            key: "abcd-efgh-1234".into(),
            enabled: true,
            vertical,
            height,
            fps: 60,
            kbps: default_kbps(height, 60, vertical),
        }
    }

    #[test]
    fn default_bitrates() {
        assert_eq!(default_kbps(2160, 60, false), 35000);
        assert_eq!(default_kbps(2160, 30, false), 25000);
        assert_eq!(default_kbps(1440, 60, false), 18000);
        assert_eq!(default_kbps(1080, 60, false), 9000);
        assert_eq!(default_kbps(1080, 30, false), 6000);
        assert_eq!(default_kbps(720, 30, false), 4000);
        assert_eq!(default_kbps(1080, 60, true), 6000);
    }

    #[test]
    fn platform_urls() {
        assert_eq!(default_url(Platform::Youtube), "rtmp://a.rtmp.youtube.com/live2");
        assert_eq!(default_url(Platform::Facebook), "rtmps://live-api-s.facebook.com:443/rtmp/");
        assert_eq!(default_url(Platform::Tiktok), "");
    }

    #[test]
    fn caps_warn_but_keep() {
        let mut c = LiveConfig::default();
        c.canvas.height = 2160;
        c.destinations.push(dest(Platform::Facebook, 2160, false));
        let before = c.clone();
        let w = warnings(&c, true);
        assert_eq!(w.iter().filter(|s| s.contains("Facebook")).count(), 1, "{w:?}");
        assert_eq!(c, before);
    }

    #[test]
    fn no_nvenc_4k_warns() {
        let mut c = LiveConfig::default();
        c.canvas.height = 2160;
        let w = warnings(&c, false);
        assert!(w.iter().any(|s| s.contains("1080p")), "{w:?}");
        assert!(warnings(&LiveConfig::default(), false).is_empty());
    }

    #[test]
    fn destination_taller_than_canvas_and_missing_key_warn() {
        let mut c = LiveConfig::default(); // canvas 1080
        let mut d = dest(Platform::Youtube, 2160, false);
        d.key.clear();
        c.destinations.push(d);
        let w = warnings(&c, true);
        assert!(w.iter().any(|s| s.contains("ใหญ่กว่า")), "{w:?}");
        assert!(w.iter().any(|s| s.contains("key")), "{w:?}");
    }

    #[test]
    fn keys_round_trip_encrypted() {
        let path = std::env::temp_dir().join(format!("bk-live-{}.json", std::process::id()));
        let mut c = LiveConfig::default();
        c.destinations.push(dest(Platform::Youtube, 1080, false));
        save_to(&path, &c).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("abcd-efgh-1234"), "key on disk in plain text");
        assert_eq!(load_from(&path), c);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn page_sees_masked_keys_and_unchanged_keys_survive() {
        let mut stored = LiveConfig::default();
        stored.destinations.push(dest(Platform::Youtube, 1080, false));
        let page = masked_copy(&stored);
        assert_eq!(page.destinations[0].key, "••••1234");
        assert_eq!(with_keys(page.clone(), &stored).destinations[0].key, "abcd-efgh-1234", "masked = unchanged");
        let mut typed = page;
        typed.destinations[0].key = "new-key-9999".into();
        assert_eq!(with_keys(typed.clone(), &stored).destinations[0].key, "new-key-9999");
        typed.destinations[0].id = "other".into();
        typed.destinations[0].key = "••••1234".into();
        assert_eq!(with_keys(typed, &stored).destinations[0].key, "", "a masked key for an unknown id is not a key");
    }

    #[test]
    fn masked_shows_last_four() {
        assert_eq!(masked("abcd-efgh-1234"), "••••1234");
        assert_eq!(masked("ab"), "••••ab");
        assert_eq!(masked(""), "");
    }
}
