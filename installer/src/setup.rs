// Install / uninstall logic. The program files travel at the end of this exe (see packer/).
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use winreg::enums::HKEY_CURRENT_USER;
use winreg::RegKey;

#[cfg(windows)]
use std::os::windows::process::CommandExt;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const APP_NAME: &str = "BossKung Downloader";
pub const APP_EXE: &str = "bosskung-downloader.exe";
pub const UNINSTALL_EXE: &str = "uninstall.exe";
pub const MANIFEST: &str = "install.json";
pub const PUBLISHER: &str = "BossKung";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\BossKung Downloader";
const MAGIC: &[u8; 8] = b"BKPAYLD1";

// ---------- payload ----------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Footer {
    pub total: u64,
    pub offset: u64,
}

pub fn parse_footer(tail: &[u8]) -> Option<Footer> {
    if tail.len() != 24 || &tail[16..24] != MAGIC {
        return None;
    }
    let total = u64::from_le_bytes(tail[0..8].try_into().ok()?);
    let offset = u64::from_le_bytes(tail[8..16].try_into().ok()?);
    Some(Footer { total, offset })
}

pub fn read_footer(exe: &Path) -> Option<Footer> {
    let mut f = File::open(exe).ok()?;
    let len = f.metadata().ok()?.len();
    if len < 24 {
        return None;
    }
    f.seek(SeekFrom::End(-24)).ok()?;
    let mut tail = [0u8; 24];
    f.read_exact(&mut tail).ok()?;
    parse_footer(&tail).filter(|ft| ft.offset < len - 24)
}

struct Counting<R> {
    inner: R,
    n: Arc<AtomicU64>,
}
impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let k = self.inner.read(buf)?;
        self.n.fetch_add(k as u64, Ordering::Relaxed);
        Ok(k)
    }
}

// ---------- state on this computer ----------

#[derive(Serialize, Clone, Debug)]
pub struct Installed {
    pub version: Option<String>,
    pub dir: String,
}

fn hkcu() -> RegKey {
    RegKey::predef(HKEY_CURRENT_USER)
}

pub fn default_dir() -> PathBuf {
    dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(".")).join(APP_NAME)
}

pub fn installed() -> Option<Installed> {
    if let Ok(k) = hkcu().open_subkey(UNINSTALL_KEY) {
        let dir: Option<String> = k.get_value("InstallLocation").ok().filter(|d: &String| !d.is_empty());
        let dir = dir.or_else(|| {
            let d = default_dir();
            d.join(APP_EXE).is_file().then(|| d.to_string_lossy().into_owned())
        })?;
        return Some(Installed { version: k.get_value("DisplayVersion").ok(), dir: dir.trim_matches('"').to_string() });
    }
    let d = default_dir();
    d.join(APP_EXE).is_file().then(|| Installed { version: None, dir: d.to_string_lossy().into_owned() })
}

/// A folder the user picked that is not ours yet gets "BossKung Downloader" added,
/// so files never land loose in e.g. Downloads (and uninstall never touches the rest of it).
pub fn normalize_dir(picked: &Path) -> PathBuf {
    let ends_with_app = picked
        .file_name()
        .map(|n| n.to_string_lossy().eq_ignore_ascii_case(APP_NAME))
        .unwrap_or(false);
    if ends_with_app || picked.join(APP_EXE).is_file() {
        picked.to_path_buf()
    } else {
        picked.join(APP_NAME)
    }
}

fn hidden(cmd: &str) -> Command {
    let mut c = Command::new(cmd);
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    c.creation_flags(CREATE_NO_WINDOW);
    c
}

pub fn app_running() -> bool {
    hidden("tasklist")
        .args(["/FI", &format!("IMAGENAME eq {APP_EXE}"), "/NH"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_ascii_lowercase().contains(APP_EXE))
        .unwrap_or(false)
}

pub fn close_app() {
    let _ = hidden("taskkill").args(["/IM", APP_EXE, "/T", "/F"]).status();
    std::thread::sleep(std::time::Duration::from_millis(800));
}

/// File::create, retried for up to 10 s while Windows still holds the old file
/// (the closed app's processes letting go, or a virus scan of it).
fn create_retrying(path: &Path) -> io::Result<File> {
    let start = std::time::Instant::now();
    loop {
        match File::create(path) {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(32) => {
                if start.elapsed() > std::time::Duration::from_secs(10) {
                    return Err(e);
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            r => return r,
        }
    }
}

fn shortcut_paths() -> (Option<PathBuf>, Option<PathBuf>) {
    let lnk = format!("{APP_NAME}.lnk");
    let desktop = dirs::desktop_dir().map(|d| d.join(&lnk));
    let start = dirs::data_dir().map(|d| d.join(r"Microsoft\Windows\Start Menu\Programs").join(&lnk));
    (desktop, start)
}

fn make_shortcut(target: &Path, lnk: &Path) -> Result<(), String> {
    if let Some(p) = lnk.parent() {
        fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let mut sl = mslnk::ShellLink::new(target).map_err(|e| e.to_string())?;
    sl.set_working_dir(target.parent().map(|p| p.to_string_lossy().into_owned()));
    sl.set_icon_location(Some(target.to_string_lossy().into_owned()));
    sl.create_lnk(lnk).map_err(|e| e.to_string())
}

fn thai_io(e: &io::Error, what: &str) -> String {
    match e.kind() {
        io::ErrorKind::PermissionDenied => format!("ไม่มีสิทธิ์เขียนไฟล์ ({what}) — ลองเลือกโฟลเดอร์อื่น หรือปิดโปรแกรมที่ใช้ไฟล์นี้อยู่"),
        _ if e.raw_os_error() == Some(112) => "พื้นที่ดิสก์ไม่พอ".into(),
        _ if e.raw_os_error() == Some(32) => format!("ไฟล์ถูกใช้งานอยู่ ({what}) — ปิด BossKung Downloader แล้วลองใหม่"),
        _ => format!("{what}: {e}"),
    }
}

#[derive(Serialize, Deserialize, Default)]
struct Manifest {
    version: String,
    files: Vec<String>,
}

// ---------- install ----------

#[derive(Deserialize, Debug)]
pub struct InstallOptions {
    pub dir: String,
    pub desktop: bool,
    pub start_menu: bool,
}

/// progress(percent 0..100, current file)
pub fn install(opts: &InstallOptions, progress: &dyn Fn(f64, &str)) -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let footer = read_footer(&exe).ok_or("ตัวติดตั้งนี้ไม่มีไฟล์โปรแกรมอยู่ข้างใน (ไฟล์อาจเสียหาย ลองดาวน์โหลดใหม่)")?;
    let dir = PathBuf::from(&opts.dir);
    fs::create_dir_all(&dir).map_err(|e| thai_io(&e, "สร้างโฟลเดอร์"))?;

    // 1. program files
    let mut f = File::open(&exe).map_err(|e| e.to_string())?;
    let payload_len = f.metadata().map_err(|e| e.to_string())?.len() - 24 - footer.offset;
    f.seek(SeekFrom::Start(footer.offset)).map_err(|e| e.to_string())?;
    let limited = f.take(payload_len);
    let count = Arc::new(AtomicU64::new(0));
    let dec = zstd::stream::read::Decoder::new(limited).map_err(|e| e.to_string())?;
    let mut archive = tar::Archive::new(Counting { inner: dec, n: count.clone() });
    let mut files = vec![];
    let mut last = std::time::Instant::now();
    for entry in archive.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| format!("อ่านไฟล์ในตัวติดตั้งไม่ได้: {e}"))?;
        let rel = entry.path().map_err(|e| e.to_string())?.to_string_lossy().replace('/', "\\");
        progress(count.load(Ordering::Relaxed) as f64 / footer.total as f64 * 92.0, &rel);
        // unpack via a counting copy so the bar moves inside big files too
        let target = dir.join(&rel);
        if let Some(p) = target.parent() {
            fs::create_dir_all(p).map_err(|e| thai_io(&e, &rel))?;
        }
        let mut out = create_retrying(&target).map_err(|e| thai_io(&e, &rel))?;
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let k = entry.read(&mut buf).map_err(|e| format!("แตกไฟล์ไม่สำเร็จ: {e}"))?;
            if k == 0 {
                break;
            }
            io::Write::write_all(&mut out, &buf[..k]).map_err(|e| thai_io(&e, &rel))?;
            if last.elapsed().as_millis() > 80 {
                last = std::time::Instant::now();
                progress((count.load(Ordering::Relaxed) as f64 / footer.total as f64 * 92.0).min(92.0), &rel);
            }
        }
        files.push(rel);
    }

    // 2. the uninstaller = this exe without the payload
    progress(94.0, UNINSTALL_EXE);
    {
        let mut src = File::open(&exe).map_err(|e| e.to_string())?.take(footer.offset);
        let mut dst = create_retrying(&dir.join(UNINSTALL_EXE)).map_err(|e| thai_io(&e, UNINSTALL_EXE))?;
        io::copy(&mut src, &mut dst).map_err(|e| thai_io(&e, UNINSTALL_EXE))?;
    }
    files.push(UNINSTALL_EXE.into());
    files.push(MANIFEST.into());
    let manifest = Manifest { version: VERSION.into(), files };
    fs::write(dir.join(MANIFEST), serde_json::to_string_pretty(&manifest).unwrap()).map_err(|e| thai_io(&e, MANIFEST))?;

    // 3. shortcuts
    progress(96.0, "ทางลัด");
    let app = dir.join(APP_EXE);
    let (desktop, start) = shortcut_paths();
    for (want, lnk) in [(opts.desktop, desktop), (opts.start_menu, start)] {
        if let Some(lnk) = lnk {
            if want {
                make_shortcut(&app, &lnk).map_err(|e| format!("สร้างทางลัดไม่ได้: {e}"))?;
            } else {
                let _ = fs::remove_file(&lnk);
            }
        }
    }

    // 4. Apps & features entry
    progress(98.0, "ลงทะเบียนโปรแกรม");
    let size_kb = (footer.total / 1024) as u32;
    let (k, _) = hkcu().create_subkey(UNINSTALL_KEY).map_err(|e| e.to_string())?;
    let un = dir.join(UNINSTALL_EXE).to_string_lossy().into_owned();
    let set = |n: &str, v: &str| k.set_value(n, &v.to_string()).map_err(|e| e.to_string());
    set("DisplayName", APP_NAME)?;
    set("DisplayVersion", VERSION)?;
    set("Publisher", PUBLISHER)?;
    set("DisplayIcon", &app.to_string_lossy())?;
    set("InstallLocation", &dir.to_string_lossy())?;
    set("UninstallString", &format!("\"{un}\" --uninstall"))?;
    set("QuietUninstallString", &format!("\"{un}\" --uninstall"))?;
    k.set_value("EstimatedSize", &size_kb).map_err(|e| e.to_string())?;
    k.set_value("NoModify", &1u32).map_err(|e| e.to_string())?;
    k.set_value("NoRepair", &1u32).map_err(|e| e.to_string())?;
    // leftovers of the earlier NSIS installer
    let _ = hkcu().delete_subkey_all(r"Software\BossKung\BossKung Downloader");

    progress(100.0, "");
    Ok(app)
}

// ---------- uninstall ----------

pub fn uninstall(dir: &Path, remove_settings: bool) -> Result<(), String> {
    if app_running() {
        close_app();
    }
    let manifest: Manifest = fs::read_to_string(dir.join(MANIFEST))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| Manifest {
            // installed by the old NSIS setup: its known files
            files: vec![APP_EXE.into(), r"bin\yt-dlp.exe".into(), r"bin\ffmpeg.exe".into(), r"bin\ffprobe.exe".into(), UNINSTALL_EXE.into()],
            ..Default::default()
        });
    let me = std::env::current_exe().ok().and_then(|p| p.canonicalize().ok());
    for rel in &manifest.files {
        let p = dir.join(rel);
        if p.canonicalize().ok() == me {
            continue; // this running exe goes after we exit
        }
        if p.exists() {
            fs::remove_file(&p).map_err(|e| thai_io(&e, rel))?;
        }
    }
    // the AI models the app downloads on first use (models\: แยกเสียง, ตัดพื้นหลัง), only its known files
    for f in ["onnxruntime.dll", "DirectML.dll", "htdemucs.onnx", "htdemucs_6s.onnx", "isnet-general-use.onnx", "birefnet-lite-fp16.onnx", "esrgan-general-x4.onnx", "esrgan-anime-x4.onnx", "lama-inpaint.onnx", "whisper-cli-vk.exe", "whisper-server-vk.exe", "ggml-th-large-v3-q5_0.bin", "contentvec.onnx", "rmvpe.onnx"] {
        let p = dir.join("models").join(f);
        let _ = fs::remove_file(&p);
        let _ = fs::remove_file(p.with_file_name(format!("{f}.part")));
    }
    // folders we created, only when empty
    let _ = fs::remove_dir(dir.join("bin"));
    let _ = fs::remove_dir(dir.join("models"));

    let (desktop, start) = shortcut_paths();
    for lnk in [desktop, start].into_iter().flatten() {
        let _ = fs::remove_file(lnk);
    }
    let _ = hkcu().delete_subkey_all(UNINSTALL_KEY);
    let _ = hkcu().delete_subkey_all(r"Software\BossKung\BossKung Downloader");
    // notification name/icon the app registers on start
    let _ = hkcu().delete_subkey_all(r"Software\Classes\AppUserModelId\com.bosskung.downloader");
    // bosskung:// links (the YT Custom UI extension), registered by the app on start
    let _ = hkcu().delete_subkey_all(r"Software\Classes\bosskung");

    if remove_settings {
        if let Some(d) = dirs::config_dir() {
            let _ = fs::remove_dir_all(d.join(APP_NAME));
        }
        if let Some(d) = dirs::data_local_dir() {
            let _ = fs::remove_dir_all(d.join("com.bosskung.downloader"));
        }
    }
    Ok(())
}

/// After the window closes: delete uninstall.exe and the folder (only if empty).
pub fn schedule_self_delete(dir: &Path) {
    let exe = dir.join(UNINSTALL_EXE);
    let script = format!(
        "ping -n 3 127.0.0.1 >NUL & del /F /Q \"{}\" & rmdir \"{}\"",
        exe.display(),
        dir.display()
    );
    let mut c = Command::new("cmd");
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        c.creation_flags(CREATE_NO_WINDOW);
        c.raw_arg(format!("/C {script}"));
    }
    let _ = c.spawn();
}

pub fn dir_size_needed() -> u64 {
    std::env::current_exe().ok().and_then(|e| read_footer(&e)).map(|f| f.total).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn install_waits_for_a_locked_file() {
        use std::os::windows::fs::OpenOptionsExt;
        let p = std::env::temp_dir().join(format!("bk-setup-lock-{}.exe", std::process::id()));
        fs::write(&p, b"old").unwrap();
        let held = fs::OpenOptions::new().read(true).share_mode(0).open(&p).unwrap();
        assert!(File::create(&p).is_err(), "the file should be locked");
        let t = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(600));
            drop(held);
        });
        let started = std::time::Instant::now();
        let mut f = create_retrying(&p).expect("waits until the file is free");
        assert!(started.elapsed().as_millis() >= 400);
        io::Write::write_all(&mut f, b"new").unwrap();
        drop(f);
        t.join().unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"new");
        let _ = fs::remove_file(&p);
    }

    use super::*;

    #[test]
    fn footer_roundtrip() {
        let mut t = vec![];
        t.extend_from_slice(&123_456u64.to_le_bytes());
        t.extend_from_slice(&7_000u64.to_le_bytes());
        t.extend_from_slice(MAGIC);
        assert_eq!(parse_footer(&t), Some(Footer { total: 123_456, offset: 7_000 }));
        t[23] = b'X';
        assert_eq!(parse_footer(&t), None);
        assert_eq!(parse_footer(&t[..10]), None);
    }

    #[test]
    fn picked_folder_gets_app_folder() {
        assert_eq!(normalize_dir(Path::new(r"D:\Apps")), PathBuf::from(r"D:\Apps\BossKung Downloader"));
        assert_eq!(normalize_dir(Path::new(r"D:\Apps\BossKung Downloader")), PathBuf::from(r"D:\Apps\BossKung Downloader"));
        assert_eq!(normalize_dir(Path::new(r"D:\Apps\bosskung downloader")), PathBuf::from(r"D:\Apps\bosskung downloader"));
    }
}
