// "ตัดพื้นหลัง": cuts the background out of a picture with ISNet (general-use, Apache-2.0)
// running in ONNX Runtime — on the graphics card through DirectML when it works, else the
// processor. The model is downloaded on first use into the app's `models` folder, next to
// the runtime the แยกเสียง feature uses. Everything stays on this computer.
use crate::stems::engine::{session, Device};
use crate::stems::{ensure_files, missing_files, runtime, safe_file_name, unique_file, PackFile};
use image::{imageops::FilterType, DynamicImage, GrayImage, ImageDecoder, ImageReader, RgbaImage};
use ort::session::Session;
use ort::value::Tensor;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager};

/// ISNet general-use (xuebinqin/DIS, Apache-2.0), the ONNX export rembg publishes.
const MODEL: PackFile = ("isnet-general-use.onnx", 178_648_008, "60920e99c45464f2ba57bee2ad08c919a52bbf852739e96947fbb4358c0d964a");
/// The model looks at the picture at this size; the mask is scaled back to the real size.
const SIDE: u32 = 1024;
/// Pictures the app opens.
pub const EXTENSIONS: [&str; 6] = ["png", "jpg", "jpeg", "webp", "bmp", "jfif"];

fn files() -> Vec<PackFile> {
    let mut v = runtime();
    v.push(MODEL);
    v
}

/// Bytes still to download before a picture can be cut (0 = ready).
pub fn missing_bytes() -> u64 {
    missing_files(&files())
}

/// Where cut pictures (and pasted ones) wait until "ดาวน์โหลด"; emptied on every start.
pub fn work_root() -> PathBuf {
    std::env::temp_dir().join("BossKung Downloader - ตัดพื้นหลัง")
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Progress {
    pub id: u64,
    /// queued | pack | working | done | error | cancelled
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<Device>,
    /// the finished PNG (in the work folder)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub out: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn emit(app: &AppHandle, p: Progress) {
    let _ = app.emit("bg-job", p);
}

pub struct BgQueue {
    tx: Mutex<Sender<(u64, String)>>,
    next: AtomicU64,
    cancelled: Arc<Mutex<HashSet<u64>>>,
    app: AppHandle,
}

impl BgQueue {
    /// One worker, pictures one at a time; the model stays loaded between pictures.
    pub fn new(app: AppHandle) -> Self {
        let (tx, rx) = channel::<(u64, String)>();
        let cancelled = Arc::new(Mutex::new(HashSet::new()));
        let (c2, app2) = (cancelled.clone(), app.clone());
        let root = work_root();
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::create_dir_all(&root);
        let _ = app.asset_protocol_scope().allow_directory(&root, false);
        std::thread::spawn(move || {
            let mut model: Option<(Session, Device)> = None;
            for (id, path) in rx {
                if c2.lock().unwrap().contains(&id) {
                    continue;
                }
                let report = |mut p: Progress| {
                    p.id = id;
                    emit(&app2, p)
                };
                let mut done = match run(&path, id, &mut model, &report) {
                    Ok(p) => p,
                    Err(e) => Progress { state: "error".into(), error: Some(e), ..Default::default() },
                };
                if c2.lock().unwrap().contains(&id) {
                    if let Some(out) = done.out.take() {
                        let _ = std::fs::remove_file(out);
                    }
                    done = Progress { state: "cancelled".into(), ..Default::default() };
                }
                done.id = id;
                emit(&app2, done);
            }
        });
        BgQueue { tx: Mutex::new(tx), next: AtomicU64::new(1), cancelled, app }
    }

    pub fn start(&self, path: String) -> u64 {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        // the page shows the original picture from where it is
        let _ = self.app.asset_protocol_scope().allow_file(&path);
        emit(&self.app, Progress { id, state: "queued".into(), ..Default::default() });
        let _ = self.tx.lock().unwrap().send((id, path));
        id
    }

    pub fn cancel(&self, id: u64) {
        self.cancelled.lock().unwrap().insert(id);
    }
}

fn run(path: &str, id: u64, model: &mut Option<(Session, Device)>, report: &dyn Fn(Progress)) -> Result<Progress, String> {
    let pack = ensure_files(files(), &|pct| report(Progress { state: "pack".into(), pct: Some(pct), ..Default::default() }))?;
    let img = open_image(Path::new(path))?;
    report(Progress { state: "working".into(), ..Default::default() });
    let input = to_input(&img);
    if model.is_none() {
        *model = Some(match session(&pack, &pack.join(MODEL.0), Device::Gpu) {
            Ok(s) => (s, Device::Gpu),
            Err(_) => (session(&pack, &pack.join(MODEL.0), Device::Cpu)?, Device::Cpu),
        });
    }
    let mut mask = predict(&mut model.as_mut().unwrap().0, input.clone());
    // a graphics card that runs the model wrong: use the processor from now on
    if model.as_ref().unwrap().1 == Device::Gpu && mask.as_ref().map_or(true, |m| m.iter().any(|v| !v.is_finite())) {
        *model = Some((session(&pack, &pack.join(MODEL.0), Device::Cpu)?, Device::Cpu));
        mask = predict(&mut model.as_mut().unwrap().0, input);
    }
    let out_img = cut(&img, &mask?);
    let stem = Path::new(path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let out = work_root().join(format!("{id}-{}.png", safe_file_name(&stem)));
    std::fs::create_dir_all(work_root()).map_err(|e| e.to_string())?;
    out_img.save(&out).map_err(|e| format!("บันทึกรูปไม่ได้: {e}"))?;
    Ok(Progress {
        state: "done".into(),
        device: Some(model.as_ref().unwrap().1),
        out: Some(out.to_string_lossy().into_owned()),
        width: Some(img.width()),
        height: Some(img.height()),
        ..Default::default()
    })
}

/// Opens a picture the right way up (phone photos carry their rotation as EXIF).
pub fn open_image(p: &Path) -> Result<DynamicImage, String> {
    let bad = |e: &dyn std::fmt::Display| format!("เปิดรูปนี้ไม่ได้: {e}");
    let mut dec = ImageReader::open(p).map_err(|e| bad(&e))?.with_guessed_format().map_err(|e| bad(&e))?.into_decoder().map_err(|e| bad(&e))?;
    let orientation = dec.orientation().ok();
    let mut img = DynamicImage::from_decoder(dec).map_err(|e| bad(&e))?;
    if let Some(o) = orientation {
        img.apply_orientation(o);
    }
    Ok(img)
}

/// ISNet input: RGB squashed to 1024×1024, scaled by the brightest value, minus 0.5, NCHW.
fn to_input(img: &DynamicImage) -> Vec<f32> {
    let small = img.resize_exact(SIDE, SIDE, FilterType::Triangle).to_rgb8();
    let max = small.as_raw().iter().copied().max().unwrap_or(255).max(1) as f32;
    let n = (SIDE * SIDE) as usize;
    let mut v = vec![0f32; 3 * n];
    for (i, px) in small.pixels().enumerate() {
        for c in 0..3 {
            v[c * n + i] = px[c] as f32 / max - 0.5;
        }
    }
    v
}

fn predict(s: &mut Session, input: Vec<f32>) -> Result<Vec<f32>, String> {
    let t = Tensor::from_array(([1usize, 3, SIDE as usize, SIDE as usize], input)).map_err(|e| e.to_string())?;
    let out = s.run(ort::inputs!["input_image" => t]).map_err(|e| format!("ตัดพื้นหลังไม่สำเร็จ: {e}"))?;
    let (_, m) = out["output_image"].try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
    Ok(m.to_vec())
}

/// Stretches the mask to 0–255 (as rembg does), scales it to the picture and makes it the alpha.
fn cut(img: &DynamicImage, mask: &[f32]) -> RgbaImage {
    let (lo, hi) = mask.iter().fold((f32::MAX, f32::MIN), |(a, b), &v| (a.min(v), b.max(v)));
    let span = (hi - lo).max(1e-6);
    let bytes: Vec<u8> = mask.iter().map(|v| (((v - lo) / span) * 255.0).round().clamp(0.0, 255.0) as u8).collect();
    let small = GrayImage::from_raw(SIDE, SIDE, bytes).expect("mask is SIDE×SIDE");
    let alpha = image::imageops::resize(&small, img.width(), img.height(), FilterType::Triangle);
    let mut out = img.to_rgba8();
    for (px, a) in out.pixels_mut().zip(alpha.pixels()) {
        // keep any transparency the picture already had
        px[3] = ((px[3] as u16 * a[0] as u16 + 127) / 255) as u8;
    }
    out
}

/// A picture pasted into the page (Ctrl+V): kept in the work folder as PNG, so it can be cut.
pub fn save_pasted(data: &[u8], n: u64) -> Result<String, String> {
    let img = image::load_from_memory(data).map_err(|e| format!("รูปที่วางไม่ใช่รูปภาพที่เปิดได้: {e}"))?;
    std::fs::create_dir_all(work_root()).map_err(|e| e.to_string())?;
    let p = work_root().join(format!("รูปที่วาง {n}.png"));
    img.save(&p).map_err(|e| e.to_string())?;
    Ok(p.to_string_lossy().into_owned())
}

#[derive(Debug, Deserialize)]
pub struct ExportItem {
    /// the cut PNG in the work folder
    pub path: String,
    /// the original picture's name, without extension
    pub name: String,
}

/// Copies cut pictures to `dir` as "<name> (ตัดพื้นหลัง).png" (never over an existing file).
pub fn export(items: &[ExportItem], dir: &str) -> Result<Vec<String>, String> {
    let dir = Path::new(dir);
    std::fs::create_dir_all(dir).map_err(|e| format!("สร้างโฟลเดอร์ไม่ได้: {e}"))?;
    let mut saved = Vec::new();
    for it in items {
        let to = unique_file(dir, &format!("{} (ตัดพื้นหลัง)", safe_file_name(&it.name)), "png");
        std::fs::copy(&it.path, &to).map_err(|e| format!("บันทึก {} ไม่ได้: {e}", it.name))?;
        saved.push(to.to_string_lossy().into_owned());
    }
    Ok(saved)
}

/// Removes a file from the work folder (never anything outside it).
pub fn discard(file: &str) {
    if let (Ok(r), Ok(f)) = (work_root().canonicalize(), Path::new(file).canonicalize()) {
        if f.starts_with(&r) && f != r {
            let _ = std::fs::remove_file(f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn input_is_nchw_and_centred() {
        let img = DynamicImage::ImageRgb8(image::RgbImage::from_fn(10, 6, |x, _| if x < 5 { [255, 0, 0].into() } else { [0, 0, 255].into() }));
        let v = to_input(&img);
        let n = (SIDE * SIDE) as usize;
        assert_eq!(v.len(), 3 * n);
        // top-left is red, top-right is blue
        assert!((v[0] - 0.5).abs() < 1e-3 && (v[2 * n] + 0.5).abs() < 1e-3);
        let r = SIDE as usize - 1;
        assert!((v[r] + 0.5).abs() < 1e-3 && (v[2 * n + r] - 0.5).abs() < 1e-3);
    }

    #[test]
    fn mask_becomes_alpha_at_full_size() {
        let img = DynamicImage::ImageRgba8(RgbaImage::from_pixel(300, 200, Rgba([10, 20, 30, 255])));
        // left half background, right half subject; values outside 0..1 are stretched
        let mask: Vec<f32> = (0..SIDE * SIDE).map(|i| if i % SIDE < SIDE / 2 { 0.1 } else { 0.7 }).collect();
        let out = cut(&img, &mask);
        assert_eq!(out.dimensions(), (300, 200));
        assert_eq!(out.get_pixel(5, 100)[3], 0);
        assert_eq!(out.get_pixel(295, 100)[3], 255);
        assert_eq!(&out.get_pixel(295, 100).0[..3], &[10, 20, 30]);
    }

    #[test]
    fn export_never_overwrites() {
        let d = std::env::temp_dir().join(format!("bk-bg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let src = d.join("a.png");
        RgbaImage::new(2, 2).save(&src).unwrap();
        let it = || ExportItem { path: src.to_string_lossy().into(), name: "รูป:1".into() };
        let out = d.join("out");
        let a = export(&[it(), it()], out.to_str().unwrap()).unwrap();
        assert!(a[0].ends_with("รูป 1 (ตัดพื้นหลัง).png"), "{a:?}");
        assert!(a[1].ends_with("รูป 1 (ตัดพื้นหลัง) (2).png"), "{a:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Real model: BK_PACK = models folder (with the runtime + isnet), BK_IMG = a photo.
    #[test]
    #[ignore]
    fn live_bgremove() {
        let pack = crate::stems::pack_dir().unwrap();
        let img = open_image(Path::new(&std::env::var("BK_IMG").unwrap())).unwrap();
        let input = to_input(&img);
        let mut masks = vec![];
        for dev in [Device::Gpu, Device::Cpu] {
            let mut s = session(&pack, &pack.join(MODEL.0), dev).unwrap();
            predict(&mut s, input.clone()).unwrap();
            let t = std::time::Instant::now();
            let m = predict(&mut s, input.clone()).unwrap();
            println!("{dev:?}: {:?}", t.elapsed());
            masks.push(m);
        }
        let diff = masks[0].iter().zip(&masks[1]).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
        println!("max GPU/CPU difference {diff}");
        assert!(diff < 1e-3);
        let out = cut(&img, &masks[0]);
        let fg = out.pixels().filter(|p| p[3] > 128).count() as f64 / out.pixels().len() as f64;
        println!("subject {:.1}% of the picture", fg * 100.0);
        assert!(fg > 0.05 && fg < 0.95);
        let p = std::env::temp_dir().join("bk-bg-live.png");
        out.save(&p).unwrap();
        println!("saved {}", p.display());
    }
}
