// Remembers the save folder, file types, file-name pattern, parallel downloads and notifications in %APPDATA%\BossKung Downloader\settings.json.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    pub save_dir: String,
    /// video: "mp4" | "mkv"
    pub container: String,
    /// audio only: "mp3" | "m4a" | "wav"
    pub audio_format: String,
    /// how many downloads run at the same time (1-4)
    pub concurrency: u8,
    /// file name pattern: "title_quality" | "title" | "uploader_title" | "date_title"
    pub name_template: String,
    /// Windows notification when a download finishes while the window is in the background
    pub notify: bool,
    /// Discord Rich Presence on/off
    pub discord: bool,
    /// Discord shows "กำลังโหลด 2 ไฟล์" instead of the clip's title
    pub discord_hide_title: bool,
}

impl Default for Settings {
    fn default() -> Self {
        let home = std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into());
        Settings {
            save_dir: PathBuf::from(home).join("Downloads").join("BossKung Downloader").to_string_lossy().into_owned(),
            container: "mp4".into(),
            audio_format: "mp3".into(),
            concurrency: 2,
            name_template: "title_quality".into(),
            notify: true,
            discord: true,
            discord_hide_title: false,
        }
    }
}

fn file() -> PathBuf {
    let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
    PathBuf::from(base).join("BossKung Downloader").join("settings.json")
}

pub fn load() -> Settings {
    std::fs::read_to_string(file())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn save(s: &Settings) -> Result<(), String> {
    let f = file();
    if let Some(d) = f.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    std::fs::write(f, serde_json::to_string_pretty(s).unwrap()).map_err(|e| e.to_string())
}
