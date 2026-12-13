// "ขยายรูป": enlarges a picture 2× or 4× with Real-ESRGAN (compact models, BSD-3-Clause) in
// ONNX Runtime — the graphics card through DirectML when it works, else the processor. The
// picture goes through in fixed-size tiles that overlap, so any size fits a 4 GB card and the
// seams never show. Transparent pictures stay transparent. Everything stays on this computer.
use crate::bgremove::open_image;
use crate::stems::engine::{session, Device};
use crate::stems::{ensure_files, missing_files, runtime, safe_file_name, unique_file, PackFile};
use image::{imageops::FilterType, DynamicImage, GrayImage, RgbImage, RgbaImage};
use ort::session::Session;
use ort::value::Tensor;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager};

/// realesr-general-x4v3 (photos) and realesr-animevideov3 (cartoons), xinntao/Real-ESRGAN
/// v0.2.5.0, exported with tools/stem-models/esrgan.py and converted to float16.
const PHOTO: PackFile = ("esrgan-general-x4.onnx", 2_444_914, "e70106c2fee88ea7c22b4379c1f22a9ae8427d282e59b76aeefe031b59defe82");
const ANIME: PackFile = ("esrgan-anime-x4.onnx", 1_253_073, "734463e453d3d11336bc7339c255941b7b54ab39c0f258869f45c01e5121a9a6");
/// The part of each tile that is kept, and the overlap around it the model also sees.
const TILE: usize = 256;
const PAD: usize = 16;
const BLOCK: usize = TILE + 2 * PAD;
/// The models enlarge 4×; 2× is the 4× result made smaller.
const MODEL_SCALE: usize = 4;
/// Longest side of a finished picture.
pub const MAX_SIDE: u32 = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Photo,
    Anime,
}

impl Kind {
    fn model(self) -> PackFile {
        match self {
            Kind::Photo => PHOTO,
            Kind::Anime => ANIME,
        }
    }
}

fn files(kind: Kind) -> Vec<PackFile> {
    let mut v = runtime();
    v.push(kind.model());
    v
}

/// Bytes still to download before a picture can be enlarged (0 = ready).
pub fn missing_bytes(kind: Kind) -> u64 {
    missing_files(&files(kind))
}

/// Where enlarged pictures wait until "ดาวน์โหลด"; emptied on every start.
pub fn work_root() -> PathBuf {
    std::env::temp_dir().join("BossKung Downloader - ขยายรูป")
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub out: Option<String>,
    /// size before / after
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<[u32; 4]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn emit(app: &AppHandle, p: Progress) {
    let _ = app.emit("up-job", p);
}

struct Job {
    id: u64,
    path: String,
    scale: u32,
    kind: Kind,
}

pub struct UpQueue {
    tx: Mutex<Sender<Job>>,
    next: AtomicU64,
    cancelled: Arc<Mutex<HashSet<u64>>>,
    app: AppHandle,
}

type Model = Option<(Kind, Session, Device)>;

impl UpQueue {
    /// One worker, pictures one at a time; the last model used stays loaded.
    pub fn new(app: AppHandle) -> Self {
        let (tx, rx) = channel::<Job>();
        let cancelled = Arc::new(Mutex::new(HashSet::new()));
        let (c2, app2) = (cancelled.clone(), app.clone());
        let root = work_root();
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::create_dir_all(&root);
        let _ = app.asset_protocol_scope().allow_directory(&root, false);
        std::thread::spawn(move || {
            let mut model: Model = None;
            for job in rx {
                let id = job.id;
                if c2.lock().unwrap().contains(&id) {
                    continue;
                }
                let report = |mut p: Progress| {
                    p.id = id;
                    emit(&app2, p)
                };
                let stop = || c2.lock().unwrap().contains(&id);
                let mut done = run(&job, &mut model, &report, &stop).unwrap_or_else(|e| Progress { state: "error".into(), error: Some(e), ..Default::default() });
                if stop() {
                    if let Some(out) = done.out.take() {
                        let _ = std::fs::remove_file(out);
                    }
                    done = Progress { state: "cancelled".into(), ..Default::default() };
                }
                done.id = id;
                emit(&app2, done);
            }
        });
        UpQueue { tx: Mutex::new(tx), next: AtomicU64::new(1), cancelled, app }
    }

    pub fn start(&self, path: String, scale: u32, kind: Kind) -> u64 {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let _ = self.app.asset_protocol_scope().allow_file(&path);
        emit(&self.app, Progress { id, state: "queued".into(), ..Default::default() });
        let _ = self.tx.lock().unwrap().send(Job { id, path, scale: if scale == 2 { 2 } else { 4 }, kind });
        id
    }

    pub fn cancel(&self, id: u64) {
        self.cancelled.lock().unwrap().insert(id);
    }
}

/// The finished size, or why the picture is too big for it.
pub fn out_size(w: u32, h: u32, scale: u32) -> Result<(u32, u32), String> {
    let (ow, oh) = (w * scale, h * scale);
    if ow.max(oh) > MAX_SIDE {
        let most = MAX_SIDE / scale;
        let hint = if scale == 4 { " ลองเลือก 2×" } else { "" };
        return Err(format!("รูปใหญ่เกินไปสำหรับขยาย {scale}× (ด้านยาวได้ไม่เกิน {most} px รูปนี้ {} px){hint}", w.max(h)));
    }
    Ok((ow, oh))
}

fn open_model(kind: Kind, pack: &Path, device: Device) -> Result<Session, String> {
    session(pack, &pack.join(kind.model().0), device)
}

fn infer(s: &mut Session, block: &[f32]) -> Result<Vec<f32>, String> {
    let t = Tensor::from_array(([1usize, 3, BLOCK, BLOCK], block.to_vec())).map_err(|e| e.to_string())?;
    let out = s.run(ort::inputs!["input" => t]).map_err(|e| format!("ขยายรูปไม่สำเร็จ: {e}"))?;
    let (_, y) = out["output"].try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
    Ok(y.to_vec())
}

fn run(job: &Job, model: &mut Model, report: &dyn Fn(Progress), stop: &dyn Fn() -> bool) -> Result<Progress, String> {
    let pack = ensure_files(files(job.kind), &|pct| report(Progress { state: "pack".into(), pct: Some(pct), ..Default::default() }))?;
    let img = open_image(Path::new(&job.path))?;
    let (w, h) = (img.width(), img.height());
    let (ow, oh) = out_size(w, h, job.scale)?;
    report(Progress { state: "working".into(), pct: Some(0.0), size: Some([w, h, ow, oh]), ..Default::default() });
    if model.as_ref().map(|m| m.0) != Some(job.kind) {
        *model = None;
        *model = Some(match open_model(job.kind, &pack, Device::Gpu) {
            Ok(s) => (job.kind, s, Device::Gpu),
            Err(_) => (job.kind, open_model(job.kind, &pack, Device::Cpu)?, Device::Cpu),
        });
    }
    let rgb = img.to_rgb8();
    let mut first = true;
    let enlarged = {
        let m = model.as_mut().unwrap();
        let device = std::cell::Cell::new(m.2);
        let res = enlarge(
            &rgb,
            job.scale as usize,
            &mut |block| {
                let mut y = infer(&mut m.1, block)?;
                // a graphics card that runs the model wrong: use the processor from now on
                if first && device.get() == Device::Gpu && y.iter().any(|v| !v.is_finite()) {
                    m.1 = open_model(job.kind, &pack, Device::Cpu)?;
                    device.set(Device::Cpu);
                    y = infer(&mut m.1, block)?;
                }
                first = false;
                Ok(y)
            },
            &|pct| report(Progress { state: "working".into(), pct: Some(pct), device: Some(device.get()), size: Some([w, h, ow, oh]), ..Default::default() }),
            stop,
        );
        m.2 = device.get();
        res?
    };
    if stop() {
        return Ok(Progress::default());
    }
    let out_img = with_alpha(&img, enlarged);
    let stem = Path::new(&job.path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    std::fs::create_dir_all(work_root()).map_err(|e| e.to_string())?;
    let out = work_root().join(format!("{}-{}.png", job.id, safe_file_name(&stem)));
    out_img.save(&out).map_err(|e| format!("บันทึกรูปไม่ได้: {e}"))?;
    Ok(Progress {
        state: "done".into(),
        pct: Some(100.0),
        device: Some(model.as_ref().unwrap().2),
        out: Some(out.to_string_lossy().into_owned()),
        size: Some([w, h, ow, oh]),
        ..Default::default()
    })
}

/// Runs `model` (a BLOCK×BLOCK RGB tile in 0..1, planar -> the same 4× larger) over the whole
/// picture tile by tile and puts the kept middles together; 2× makes each 4× tile smaller first.
pub fn enlarge(
    rgb: &RgbImage,
    scale: usize,
    model: &mut dyn FnMut(&[f32]) -> Result<Vec<f32>, String>,
    progress: &dyn Fn(f64),
    stop: &dyn Fn() -> bool,
) -> Result<RgbImage, String> {
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    let (ow, oh) = (w * scale, h * scale);
    let mut out = RgbImage::new(ow as u32, oh as u32);
    let (tx, ty) = (w.div_ceil(TILE), h.div_ceil(TILE));
    let n = BLOCK * BLOCK;
    let big = BLOCK * MODEL_SCALE;
    let mut block = vec![0f32; 3 * n];
    for j in 0..ty {
        for i in 0..tx {
            if stop() {
                return Ok(out);
            }
            let (x0, y0) = (i * TILE, j * TILE);
            // the tile with its overlap; outside the picture the edge pixels repeat
            for by in 0..BLOCK {
                let sy = (y0 + by).saturating_sub(PAD).min(h - 1);
                for bx in 0..BLOCK {
                    let sx = (x0 + bx).saturating_sub(PAD).min(w - 1);
                    let px = rgb.get_pixel(sx as u32, sy as u32);
                    for c in 0..3 {
                        block[c * n + by * BLOCK + bx] = px[c] as f32 / 255.0;
                    }
                }
            }
            let y = model(&block)?;
            if y.len() != 3 * big * big {
                return Err("ผลจากโมเดลขนาดไม่ถูกต้อง".into());
            }
            let mut tile = RgbImage::from_fn(big as u32, big as u32, |x, yy| {
                let k = yy as usize * big + x as usize;
                let v = |c: usize| (y[c * big * big + k].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                image::Rgb([v(0), v(1), v(2)])
            });
            if scale != MODEL_SCALE {
                let side = (BLOCK * scale) as u32;
                tile = image::imageops::resize(&tile, side, side, FilterType::Lanczos3);
            }
            // keep the middle (the overlap is only there so the edges come out right)
            let (cw, ch) = ((w - x0).min(TILE), (h - y0).min(TILE));
            let off = PAD * scale;
            for yy in 0..ch * scale {
                for xx in 0..cw * scale {
                    let p = *tile.get_pixel((off + xx) as u32, (off + yy) as u32);
                    out.put_pixel((x0 * scale + xx) as u32, (y0 * scale + yy) as u32, p);
                }
            }
            progress(((j * tx + i + 1) as f64 / (tx * ty) as f64 * 100.0).min(99.5));
        }
    }
    Ok(out)
}

/// A picture with see-through parts gets its transparency back, enlarged smoothly.
pub fn with_alpha(src: &DynamicImage, rgb: RgbImage) -> DynamicImage {
    if !src.color().has_alpha() {
        return DynamicImage::ImageRgb8(rgb);
    }
    let rgba = src.to_rgba8();
    if rgba.pixels().all(|p| p[3] == 255) {
        return DynamicImage::ImageRgb8(rgb);
    }
    let alpha = GrayImage::from_fn(rgba.width(), rgba.height(), |x, y| image::Luma([rgba.get_pixel(x, y)[3]]));
    let alpha = image::imageops::resize(&alpha, rgb.width(), rgb.height(), FilterType::Lanczos3);
    let out = RgbaImage::from_fn(rgb.width(), rgb.height(), |x, y| {
        let c = rgb.get_pixel(x, y);
        image::Rgba([c[0], c[1], c[2], alpha.get_pixel(x, y)[0]])
    });
    DynamicImage::ImageRgba8(out)
}

#[derive(Debug, Deserialize)]
pub struct ExportItem {
    /// the enlarged PNG in the work folder
    pub path: String,
    /// the original picture's name, without extension
    pub name: String,
    pub scale: u32,
}

/// Copies enlarged pictures to `dir` as "<name> (ขยาย 4x).png" (never over an existing file).
pub fn export(items: &[ExportItem], dir: &str) -> Result<Vec<String>, String> {
    let dir = Path::new(dir);
    std::fs::create_dir_all(dir).map_err(|e| format!("สร้างโฟลเดอร์ไม่ได้: {e}"))?;
    let mut saved = Vec::new();
    for it in items {
        let to = unique_file(dir, &format!("{} (ขยาย {}x)", safe_file_name(&it.name), it.scale), "png");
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

    /// stands in for the model: every pixel becomes a 4×4 block of itself
    fn nearest(block: &[f32]) -> Result<Vec<f32>, String> {
        let big = BLOCK * 4;
        let mut y = vec![0f32; 3 * big * big];
        for c in 0..3 {
            for yy in 0..big {
                for xx in 0..big {
                    y[c * big * big + yy * big + xx] = block[c * BLOCK * BLOCK + (yy / 4) * BLOCK + xx / 4];
                }
            }
        }
        Ok(y)
    }

    fn pattern(w: u32, h: u32) -> RgbImage {
        RgbImage::from_fn(w, h, |x, y| image::Rgb([(x * 7 % 256) as u8, (y * 13 % 256) as u8, ((x + y) * 3 % 256) as u8]))
    }

    #[test]
    fn tiles_join_back_exactly() {
        // odd sizes: several tiles, a partial last row and column
        let src = pattern(600, 333);
        let out = enlarge(&src, 4, &mut nearest, &|_| {}, &|| false).unwrap();
        assert_eq!((out.width(), out.height()), (2400, 1332));
        for (x, y) in [(0, 0), (1023, 1023), (1024, 1024), (2399, 1331), (1500, 700), (1023, 4), (4, 1027)] {
            assert_eq!(out.get_pixel(x, y), src.get_pixel(x / 4, y / 4), "at {x},{y}");
        }
    }

    #[test]
    fn small_pictures_and_2x() {
        let src = pattern(40, 25);
        let out = enlarge(&src, 2, &mut nearest, &|_| {}, &|| false).unwrap();
        assert_eq!((out.width(), out.height()), (80, 50));
        // a flat area stays its colour after the 4× -> 2× step
        let flat = RgbImage::from_pixel(300, 300, image::Rgb([200, 40, 90]));
        let o = enlarge(&flat, 2, &mut nearest, &|_| {}, &|| false).unwrap();
        assert!(o.pixels().all(|p| p.0.iter().zip([200u8, 40, 90]).all(|(a, b)| a.abs_diff(b) <= 1)));
    }

    #[test]
    fn progress_reaches_the_end_and_stop_stops() {
        let src = pattern(520, 300);
        let last = std::cell::Cell::new(0.0);
        enlarge(&src, 4, &mut nearest, &|p| last.set(p), &|| false).unwrap();
        assert!(last.get() > 99.0);
        let mut calls = 0;
        enlarge(&src, 4, &mut |b| { calls += 1; nearest(b) }, &|_| {}, &|| true).unwrap();
        assert_eq!(calls, 0);
    }

    #[test]
    fn transparency_is_kept() {
        let src = DynamicImage::ImageRgba8(RgbaImage::from_fn(10, 10, |x, _| image::Rgba([255, 0, 0, if x < 5 { 0 } else { 255 }])));
        let out = with_alpha(&src, RgbImage::from_pixel(40, 40, image::Rgb([255, 0, 0])));
        let o = out.as_rgba8().expect("keeps alpha");
        assert!(o.get_pixel(2, 20)[3] < 10 && o.get_pixel(37, 20)[3] > 245);
        let opaque = DynamicImage::ImageRgba8(RgbaImage::from_pixel(4, 4, image::Rgba([1, 2, 3, 255])));
        assert!(with_alpha(&opaque, RgbImage::new(16, 16)).as_rgb8().is_some());
    }

    #[test]
    fn size_limit() {
        assert_eq!(out_size(1000, 800, 4), Ok((4000, 3200)));
        assert!(out_size(3000, 2000, 4).unwrap_err().contains("ลองเลือก 2×"));
        assert_eq!(out_size(3000, 2000, 2), Ok((6000, 4000)));
        assert!(out_size(5000, 100, 2).is_err());
    }

    #[test]
    fn export_names() {
        let d = std::env::temp_dir().join(format!("bk-up-ex-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("a.png");
        std::fs::write(&f, b"x").unwrap();
        let it = |s| ExportItem { path: f.to_string_lossy().into(), name: "รูป".into(), scale: s };
        let saved = export(&[it(4), it(4), it(2)], d.to_str().unwrap()).unwrap();
        assert!(saved[0].ends_with("รูป (ขยาย 4x).png") && saved[1].ends_with("รูป (ขยาย 4x) (2).png") && saved[2].ends_with("รูป (ขยาย 2x).png"), "{saved:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Real models: `BK_PACK=<folder with onnxruntime.dll, DirectML.dll, esrgan-*.onnx> BK_IMG=<picture>
    /// cargo test --release live_upscale -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_upscale() {
        let pack = PathBuf::from(std::env::var("BK_PACK").expect("BK_PACK"));
        let img = open_image(Path::new(&std::env::var("BK_IMG").expect("BK_IMG"))).unwrap();
        let small = img.resize(600, 600, FilterType::Triangle).to_rgb8();
        for kind in [Kind::Photo, Kind::Anime] {
            let mut outs = vec![];
            for device in [Device::Gpu, Device::Cpu] {
                let mut s = open_model(kind, &pack, device).unwrap();
                let t = std::time::Instant::now();
                let out = enlarge(&small, 4, &mut |b| infer(&mut s, b), &|_| {}, &|| false).unwrap();
                println!("{kind:?} {device:?} {}x{} -> {}x{} in {:.2}s", small.width(), small.height(), out.width(), out.height(), t.elapsed().as_secs_f64());
                outs.push(out);
            }
            let (a, b) = (&outs[0], &outs[1]);
            let (mut max, mut sum) = (0u8, 0u64);
            for (p, q) in a.pixels().zip(b.pixels()) {
                for c in 0..3 {
                    let d = p[c].abs_diff(q[c]);
                    max = max.max(d);
                    sum += d as u64;
                }
            }
            let mean = sum as f64 / (a.width() as f64 * a.height() as f64 * 3.0);
            println!("  GPU vs CPU: max {max} mean {mean:.3}");
            assert!(max < 40 && mean < 1.0);
            let dir = std::env::temp_dir().join("bk-live-upscale");
            std::fs::create_dir_all(&dir).unwrap();
            a.save(dir.join(format!("{kind:?}.png"))).unwrap();
        }
    }
}
