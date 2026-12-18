//! The voice library: one folder per imported voice in %APPDATA%\BossKung Downloader\voices
//! holding the runnable model (see voice.rs), meta.json, an optional picture and a short
//! sample of the last cover made with it.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Meta {
    pub id: String,
    pub name: String,
    /// file name of the picture inside the voice folder ("" = none)
    pub image: String,
    /// file name of the sample inside the voice folder ("" = none yet)
    pub sample: String,
    /// seconds since 1970
    pub created: u64,
    pub uses: u64,
    pub fav: bool,
    /// song key change and singer's range last used with this voice
    pub key: f32,
    /// semitones the vocals moved from the original singer (−12..12)
    pub range: i32,
    /// "v2-40k" …
    pub kind: String,
}

/// What the page gets: the meta plus full paths it can show / play.
#[derive(Serialize, Clone, Debug)]
pub struct Card {
    #[serde(flatten)]
    pub meta: Meta,
    pub image_path: Option<String>,
    pub sample_path: Option<String>,
}

pub fn root() -> PathBuf {
    #[cfg(test)]
    if let Ok(p) = std::env::var("BK_VOICES") {
        return PathBuf::from(p);
    }
    let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
    PathBuf::from(base).join("BossKung Downloader").join("voices")
}

pub const IMAGE_TYPES: [&str; 4] = ["png", "jpg", "jpeg", "webp"];

/// A voice's folder; None for an id that could leave the library (".." etc.).
pub fn dir(root: &Path, id: &str) -> Option<PathBuf> {
    let ok = !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    ok.then(|| root.join(id))
}

/// A display name from the user, or the .pth file name when empty.
pub fn clean_name(name: &str, pth_file: &Path) -> String {
    let n: String = name.chars().filter(|c| !c.is_control()).collect::<String>().trim().chars().take(60).collect();
    if !n.is_empty() {
        return n;
    }
    pth_file.file_stem().map(|s| s.to_string_lossy().chars().take(60).collect()).unwrap_or_else(|| "เสียงใหม่".into())
}

/// Favourites first, then the most used, then the newest.
pub fn sort(cards: &mut [Meta]) {
    cards.sort_by(|a, b| b.fav.cmp(&a.fav).then(b.uses.cmp(&a.uses)).then(b.created.cmp(&a.created)).then(a.name.cmp(&b.name)));
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn read_meta(root: &Path, id: &str) -> Result<Meta, String> {
    let d = dir(root, id).ok_or("ไม่พบเสียงนี้")?;
    let b = std::fs::read(d.join("meta.json")).map_err(|_| "ไม่พบเสียงนี้".to_string())?;
    serde_json::from_slice(&b).map_err(|e| e.to_string())
}

pub fn write_meta(root: &Path, m: &Meta) -> Result<(), String> {
    let d = dir(root, &m.id).ok_or("ไม่พบเสียงนี้")?;
    let tmp = d.join("meta.json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(m).unwrap()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, d.join("meta.json")).map_err(|e| e.to_string())
}

fn card(root: &Path, m: Meta) -> Card {
    let d = root.join(&m.id);
    let path = |f: &str| (!f.is_empty() && d.join(f).is_file()).then(|| d.join(f).to_string_lossy().into_owned());
    Card { image_path: path(&m.image), sample_path: path(&m.sample), meta: m }
}

/// Every complete voice in the library, in display order.
pub fn list(root: &Path) -> Vec<Card> {
    let mut metas: Vec<Meta> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(String::from))
        .filter_map(|id| read_meta(root, &id).ok())
        .filter(|m| dir(root, &m.id).map(|d| d.join("voice.bin").is_file() && d.join("model.onnx").is_file()).unwrap_or(false))
        .collect();
    sort(&mut metas);
    metas.into_iter().map(|m| card(root, m)).collect()
}

/// Copies a picture into the voice folder (replacing the old one); returns its file name.
pub fn set_image(root: &Path, m: &mut Meta, picture: &Path) -> Result<(), String> {
    let ext = picture.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if !IMAGE_TYPES.contains(&ext.as_str()) {
        return Err("รูปต้องเป็นไฟล์ PNG, JPG หรือ WEBP".into());
    }
    let d = dir(root, &m.id).ok_or("ไม่พบเสียงนี้")?;
    // a new name each time so the page doesn't show the old picture from its cache
    let name = format!("image-{}.{ext}", now());
    std::fs::copy(picture, d.join(&name)).map_err(|e| format!("คัดลอกรูปไม่ได้: {e}"))?;
    if !m.image.is_empty() && m.image != name {
        let _ = std::fs::remove_file(d.join(&m.image));
    }
    m.image = name;
    Ok(())
}

/// Imports a .pth as a new voice.
pub fn import(root: &Path, pth_file: &Path, name: &str, picture: Option<&Path>) -> Result<Card, String> {
    // a new folder every time, even for two imports in the same second
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    let mut id = format!("v{}-{:08x}", now(), nanos ^ std::process::id());
    while root.join(&id).exists() {
        id.push('x');
    }
    let d = dir(root, &id).ok_or("ชื่อโฟลเดอร์เสียงยาวเกินไป")?;
    let r = (|| {
        let t = super::voice::import(pth_file, &d)?;
        let mut m = Meta {
            id: id.clone(),
            name: clean_name(name, pth_file),
            created: now(),
            kind: format!("{}-{}k", t.version, t.sr / 1000),
            ..Default::default()
        };
        if let Some(p) = picture {
            set_image(root, &mut m, p)?;
        }
        write_meta(root, &m)?;
        Ok(card(root, m))
    })();
    if r.is_err() {
        let _ = std::fs::remove_dir_all(&d);
    }
    r
}

pub fn update(root: &Path, id: &str, name: Option<String>, fav: Option<bool>, picture: Option<&Path>) -> Result<Card, String> {
    let mut m = read_meta(root, id)?;
    if let Some(n) = name {
        let n = clean_name(&n, Path::new(""));
        if n != "เสียงใหม่" {
            m.name = n;
        }
    }
    if let Some(f) = fav {
        m.fav = f;
    }
    if let Some(p) = picture {
        set_image(root, &mut m, p)?;
    }
    write_meta(root, &m)?;
    Ok(card(root, m))
}

/// Removes a voice folder; only ever a folder directly inside the library.
pub fn delete(root: &Path, id: &str) -> Result<(), String> {
    let d = dir(root, id).ok_or("ไม่พบเสียงนี้")?;
    if !d.join("meta.json").is_file() {
        return Err("ไม่พบเสียงนี้".into());
    }
    std::fs::remove_dir_all(&d).map_err(|e| format!("ลบไม่ได้: {e}"))
}

/// After a cover: count the use, remember the key, keep a sample.
pub fn used(root: &Path, id: &str, key: f32, range: i32, sample: Option<&Path>) {
    if let Ok(mut m) = read_meta(root, id) {
        m.uses += 1;
        m.key = key;
        m.range = range;
        if let (Some(s), Some(d)) = (sample, dir(root, id)) {
            let name = format!("sample-{}.mp3", now());
            if std::fs::copy(s, d.join(&name)).is_ok() {
                if !m.sample.is_empty() && m.sample != name {
                    let _ = std::fs::remove_file(d.join(&m.sample));
                }
                m.sample = name;
            }
        }
        let _ = write_meta(root, &m);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bk-voices-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn fake_voice(root: &Path, id: &str, m: Meta) {
        let d = root.join(id);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("voice.bin"), b"x").unwrap();
        std::fs::write(d.join("model.onnx"), b"x").unwrap();
        write_meta(root, &Meta { id: id.into(), ..m }).unwrap();
    }

    #[test]
    fn ids_cannot_leave_the_library() {
        let r = Path::new("C:/lib");
        assert!(dir(r, "v123-ab12").is_some());
        for bad in ["", "..", "../x", "a/b", "a\\b", "C:", "x.y"] {
            assert!(dir(r, bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn names_fall_back_to_the_file_name() {
        assert_eq!(clean_name("  นักร้อง A\n ", Path::new("x.pth")), "นักร้อง A");
        assert_eq!(clean_name("", Path::new("C:/m/MyVoice_e200.pth")), "MyVoice_e200");
        assert_eq!(clean_name(&"ก".repeat(100), Path::new("x.pth")).chars().count(), 60);
    }

    #[test]
    fn favourites_then_most_used_then_newest() {
        let m = |id: &str, fav, uses, created| Meta { id: id.into(), fav, uses, created, ..Default::default() };
        let mut v = vec![m("a", false, 5, 1), m("b", true, 0, 1), m("c", false, 5, 9), m("d", false, 9, 1)];
        sort(&mut v);
        assert_eq!(v.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["b", "d", "c", "a"]);
    }

    #[test]
    fn lists_only_complete_voices_and_keeps_changes() {
        let root = temp("list");
        fake_voice(&root, "v1-a", Meta { name: "หนึ่ง".into(), created: 1, ..Default::default() });
        fake_voice(&root, "v2-b", Meta { name: "สอง".into(), created: 2, ..Default::default() });
        std::fs::create_dir_all(root.join("v3-broken")).unwrap(); // half-imported: no files
        std::fs::write(root.join("v3-broken").join("meta.json"), b"{}").unwrap();
        let names: Vec<_> = list(&root).into_iter().map(|c| c.meta.name).collect();
        assert_eq!(names, ["สอง", "หนึ่ง"]);

        update(&root, "v1-a", Some("หนึ่งใหม่".into()), Some(true), None).unwrap();
        used(&root, "v1-a", -3.0, 10, None);
        let first = &list(&root)[0].meta;
        assert_eq!((first.name.as_str(), first.fav, first.uses, first.key, first.range), ("หนึ่งใหม่", true, 1, -3.0, 10));

        // pictures: only image files, copied in, old one replaced
        let pic = root.join("p.png");
        std::fs::write(&pic, b"png").unwrap();
        assert!(update(&root, "v1-a", None, None, Some(&root.join("evil.exe"))).is_err());
        let c = update(&root, "v1-a", None, None, Some(&pic)).unwrap();
        assert!(c.image_path.unwrap().starts_with(root.join("v1-a").to_string_lossy().as_ref()));

        delete(&root, "v2-b").unwrap();
        assert!(!root.join("v2-b").exists());
        assert!(delete(&root, "..").is_err());
        assert!(root.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_failed_import_leaves_nothing_behind() {
        let root = temp("bad");
        let bad = root.join("song.pth");
        std::fs::write(&bad, b"not a model").unwrap();
        assert!(import(&root, &bad, "x", None).is_err());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1); // only song.pth
        let _ = std::fs::remove_dir_all(&root);
    }
}
