// Download history: %APPDATA%\BossKung Downloader\history.json, newest first, kept across restarts.
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const MAX_ENTRIES: usize = 1000;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Entry {
    /// "youtube:abc123"; may be empty for sites without an id
    pub key: String,
    pub url: String,
    pub title: String,
    pub platform: String,
    pub thumbnail: Option<String>,
    pub file: String,
    /// "1080p60 · MP4", "เสียง · MP3", plus the cut range when there was one
    pub what: String,
    /// unix seconds
    pub date: u64,
}

/// An entry plus whether its file is still on disk (for the history window).
#[derive(Serialize, Clone, Debug)]
pub struct Listed {
    #[serde(flatten)]
    pub entry: Entry,
    pub exists: bool,
}

static LOCK: Mutex<()> = Mutex::new(());

fn default_file() -> PathBuf {
    let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
    PathBuf::from(base).join("BossKung Downloader").join("history.json")
}

fn read(path: &Path) -> Vec<Entry> {
    std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn write(path: &Path, list: &[Entry]) -> Result<(), String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string(list).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn add_at(path: &Path, e: Entry) -> Result<(), String> {
    let _g = LOCK.lock().unwrap();
    let mut list = read(path);
    // the same file downloaded again replaces its old line
    list.retain(|x| x.file != e.file);
    list.insert(0, e);
    list.truncate(MAX_ENTRIES);
    write(path, &list)
}

pub fn list_at(path: &Path) -> Vec<Listed> {
    let _g = LOCK.lock().unwrap();
    read(path).into_iter().map(|e| Listed { exists: Path::new(&e.file).is_file(), entry: e }).collect()
}

/// Removes the line for `file` (the file itself is not touched).
pub fn remove_at(path: &Path, file: &str) -> Result<(), String> {
    let _g = LOCK.lock().unwrap();
    let mut list = read(path);
    list.retain(|x| x.file != file);
    write(path, &list)
}

pub fn clear_at(path: &Path) -> Result<(), String> {
    let _g = LOCK.lock().unwrap();
    write(path, &[])
}

/// The newest download of this clip whose file still exists.
pub fn find_at(path: &Path, key: &str, url: &str) -> Option<Entry> {
    if key.is_empty() && url.is_empty() {
        return None;
    }
    let _g = LOCK.lock().unwrap();
    read(path)
        .into_iter()
        .find(|e| ((!key.is_empty() && e.key == key) || (key.is_empty() && e.url == url)) && Path::new(&e.file).is_file())
}

pub fn add(e: Entry) -> Result<(), String> {
    add_at(&default_file(), e)
}
pub fn list() -> Vec<Listed> {
    list_at(&default_file())
}
pub fn remove(file: &str) -> Result<(), String> {
    remove_at(&default_file(), file)
}
pub fn clear() -> Result<(), String> {
    clear_at(&default_file())
}
pub fn find(key: &str, url: &str) -> Option<Entry> {
    find_at(&default_file(), key, url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_find_remove() {
        let dir = std::env::temp_dir().join(format!("bk-history-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("history.json");
        let file = dir.join("clip.mp4");
        std::fs::write(&file, b"x").unwrap();
        let e = Entry { key: "youtube:abc".into(), url: "u".into(), title: "T".into(), file: file.to_string_lossy().into(), date: now(), ..Default::default() };
        add_at(&path, e.clone()).unwrap();
        add_at(&path, e.clone()).unwrap(); // same file twice -> one line
        assert_eq!(list_at(&path).len(), 1);
        assert!(list_at(&path)[0].exists);
        assert_eq!(find_at(&path, "youtube:abc", "").map(|x| x.title), Some("T".into()));
        assert!(find_at(&path, "youtube:zzz", "").is_none());
        std::fs::remove_file(&file).unwrap();
        assert!(find_at(&path, "youtube:abc", "").is_none(), "a deleted file is not a repeat");
        assert!(!list_at(&path)[0].exists);
        remove_at(&path, &e.file).unwrap();
        assert!(list_at(&path).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
