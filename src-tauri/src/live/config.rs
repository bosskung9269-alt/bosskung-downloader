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

/// What a layer shows.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum LayerKind {
    Screen { monitor: u32 },
    Window { title: String },
    Camera { device: String },
    Image { path: String },
    Video { path: String },
    /// size: % of the canvas height; colours "#rrggbb"; border: % of the font size
    Text { text: String, font: String, size: f32, color: String, outline: String, border: f32 },
    Color { color: String },
    /// ซับสด: the words heard from the microphone. size: % of the canvas height
    #[serde(rename = "livesub", rename_all = "camelCase")]
    LiveSub { font: String, size: f32, color: String, outline: String, border: f32, box_color: String, box_opacity: f32, lines: u32 },
}

/// Edges cut off the source, as shares (0..1) of its width / height.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default)]
pub struct Crop {
    pub l: f32,
    pub t: f32,
    pub r: f32,
    pub b: f32,
}

/// One layer of a scene; x, y, w, h are shares (0..1) of the canvas.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Layer {
    pub id: String,
    pub name: String,
    #[serde(flatten)]
    pub kind: LayerKind,
    pub visible: bool,
    pub locked: bool,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    #[serde(default)]
    pub crop: Crop,
    pub opacity: f32,
}

impl Layer {
    pub fn new(id: &str, name: &str, kind: LayerKind, x: f32, y: f32, w: f32, h: f32) -> Layer {
        Layer { id: id.into(), name: name.into(), kind, visible: true, locked: false, x, y, w, h, crop: Crop::default(), opacity: 1.0 }
    }
}

/// Layers bottom to top.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Scene {
    pub id: String,
    pub name: String,
    pub layers: Vec<Layer>,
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
    /// old settings (before scenes): read once and moved into the first scene by `migrate`
    #[serde(skip_serializing)]
    pub source: Source,
    #[serde(skip_serializing)]
    pub camera: Camera,
    pub scenes: Vec<Scene>,
    pub active_scene: String,
    pub canvas: Canvas,
    pub mic: Option<String>,
    pub mic_volume: f32,
    /// ซับสด on (a live-subtitle layer in a scene is needed too)
    #[serde(default = "yes")]
    pub live_sub_on: bool,
    /// names and words to spell right (the same as the ซับอัตโนมัติ tab)
    #[serde(default)]
    pub live_sub_words: String,
    pub desktop_volume: f32,
    pub destinations: Vec<Destination>,
}

impl Default for LiveConfig {
    fn default() -> Self {
        LiveConfig {
            source: Source::Screen { monitor: 0 },
            camera: Camera { device: None, x: 0.72, y: 0.68, w: 0.25 },
            scenes: Vec::new(),
            active_scene: String::new(),
            canvas: Canvas { height: 1080, fps: 60, encoder: Encoder::Nvenc },
            mic: None,
            mic_volume: 1.0,
            live_sub_on: true,
            live_sub_words: String::new(),
            desktop_volume: 1.0,
            destinations: Vec::new(),
        }
    }
}

fn yes() -> bool {
    true
}

/// Whether any scene has a live-subtitle layer (the transcriber is only started then).
pub fn has_live_sub(c: &LiveConfig) -> bool {
    c.scenes.iter().flat_map(|s| &s.layers).any(|l| matches!(l.kind, LayerKind::LiveSub { .. }))
}

/// A new scene: the whole first screen.
pub fn default_scene() -> Scene {
    Scene {
        id: "scene-1".into(),
        name: "ฉากหลัก".into(),
        layers: vec![Layer::new("layer-1", "จอ 1", LayerKind::Screen { monitor: 0 }, 0.0, 0.0, 1.0, 1.0)],
    }
}

/// Settings from before scenes: their source (and camera) become the first scene.
pub fn migrate(c: &mut LiveConfig) {
    if c.scenes.is_empty() {
        let mut s = default_scene();
        let (name, kind) = match &c.source {
            Source::Screen { monitor } => (format!("จอ {}", monitor + 1), LayerKind::Screen { monitor: *monitor }),
            Source::Window { title } => (title.clone(), LayerKind::Window { title: title.clone() }),
        };
        s.layers[0].name = name;
        s.layers[0].kind = kind;
        if let Some(dev) = &c.camera.device {
            let cam = &c.camera;
            s.layers.push(Layer::new("layer-2", "กล้อง", LayerKind::Camera { device: dev.clone() }, cam.x, cam.y, cam.w, cam.w));
        }
        c.scenes.push(s);
    }
    if !c.scenes.iter().any(|s| s.id == c.active_scene) {
        c.active_scene = c.scenes[0].id.clone();
    }
}

/// The scene on air (the first one if the saved id is gone).
pub fn active(c: &LiveConfig) -> &Scene {
    c.scenes.iter().find(|s| s.id == c.active_scene).or(c.scenes.first()).expect("migrate() always leaves a scene")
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
    if let Some(s) = c.scenes.iter().find(|s| s.id == c.active_scene).or(c.scenes.first()) {
        for l in s.layers.iter().filter(|l| l.visible) {
            if let LayerKind::Image { path } | LayerKind::Video { path } = &l.kind {
                if !Path::new(path).is_file() {
                    w.push(format!("เลเยอร์ {}: ไม่พบไฟล์ {path} — จะถูกข้าม", l.name));
                }
            }
        }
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
    migrate(&mut c);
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
        migrate(&mut c); // what the app saves always has its scenes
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
    fn old_settings_become_the_main_scene() {
        let path = std::env::temp_dir().join(format!("bk-live-old-{}.json", std::process::id()));
        let old = r#"{"source":{"kind":"window","title":"Minecraft"},"camera":{"device":"Cam","x":0.7,"y":0.6,"w":0.25},
            "canvas":{"height":1080,"fps":60,"encoder":"nvenc"},"mic":null,"micVolume":1.0,"desktopVolume":0.5,
            "destinations":[{"id":"y","platform":"youtube","name":"YouTube","url":"rtmp://a","key":"","enabled":true,"vertical":false,"height":1080,"fps":60,"kbps":9000}]}"#;
        std::fs::write(&path, old).unwrap();
        let c = load_from(&path);
        let _ = std::fs::remove_file(&path);
        assert_eq!(c.scenes.len(), 1);
        let s = active(&c);
        assert_eq!(s.name, "ฉากหลัก");
        assert_eq!(s.layers.len(), 2);
        assert_eq!(s.layers[0].kind, LayerKind::Window { title: "Minecraft".into() });
        assert_eq!((s.layers[0].x, s.layers[0].y, s.layers[0].w, s.layers[0].h), (0.0, 0.0, 1.0, 1.0));
        assert_eq!(s.layers[1].kind, LayerKind::Camera { device: "Cam".into() });
        assert_eq!((s.layers[1].x, s.layers[1].y, s.layers[1].w, s.layers[1].h), (0.7, 0.6, 0.25, 0.25));
        assert_eq!((c.destinations.len(), c.desktop_volume), (1, 0.5), "the rest is kept");
    }

    #[test]
    fn new_config_has_one_scene_with_the_screen() {
        let mut c = LiveConfig::default();
        migrate(&mut c);
        assert_eq!(c.scenes.len(), 1);
        assert_eq!(c.active_scene, c.scenes[0].id);
        assert_eq!(active(&c).layers.len(), 1);
        assert_eq!(active(&c).layers[0].kind, LayerKind::Screen { monitor: 0 });
        let again = c.clone();
        migrate(&mut c);
        assert_eq!(c, again, "migrating twice changes nothing");
        c.active_scene = "gone".into();
        assert_eq!(active(&c).id, c.scenes[0].id);
    }

    #[test]
    fn missing_layer_file_warns() {
        let mut c = LiveConfig::default();
        migrate(&mut c);
        c.scenes[0].layers.push(Layer::new("l9", "โลโก้", LayerKind::Image { path: "C:/no/such/logo.png".into() }, 0.0, 0.0, 0.2, 0.2));
        let w = warnings(&c, true);
        assert!(w.iter().any(|s| s.contains("โลโก้") && s.contains("ไม่พบไฟล์")), "{w:?}");
    }

    #[test]
    fn live_subtitle_layers_round_trip() {
        let json = r##"{"id":"l1","name":"ซับสด","kind":"livesub","font":"Kanit","size":6,"color":"#ffffff","outline":"#000000","border":9,"boxColor":"#000000","boxOpacity":0.5,"lines":2,"visible":true,"locked":false,"x":0.08,"y":0.78,"w":0.84,"h":0.16,"opacity":1}"##;
        let l: Layer = serde_json::from_str(json).unwrap();
        assert!(matches!(l.kind, LayerKind::LiveSub { lines: 2, .. }), "{:?}", l.kind);
        let mut c = LiveConfig::default();
        migrate(&mut c);
        assert!(!has_live_sub(&c));
        assert!(c.live_sub_on, "on by default");
        c.scenes.push(Scene { id: "s2".into(), name: "อื่น".into(), layers: vec![l] });
        assert!(has_live_sub(&c), "in any scene, not only the one on air");
    }

    #[test]
    fn masked_shows_last_four() {
        assert_eq!(masked("abcd-efgh-1234"), "••••1234");
        assert_eq!(masked("ab"), "••••ab");
        assert_eq!(masked(""), "");
    }
}
