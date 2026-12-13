// "ตัดพื้นหลัง": cuts the background out of a picture with BiRefNet (general, lite; MIT)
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

/// BiRefNet general, Swin-tiny backbone (ZhengPeng7/BiRefNet, MIT): the official ONNX export
/// converted to float16 (inputs / outputs stay float32), so it fits a 4 GB graphics card.
const MODEL: PackFile = ("birefnet-lite-fp16.onnx", 114_538_787, "311cfd8088ee71224ba0687b00dfad1ed28fc05aae0ce64e87965cc3d4b29d6a");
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

const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const STD: [f32; 3] = [0.229, 0.224, 0.225];

/// BiRefNet input: RGB squashed to 1024×1024, ImageNet mean / std, NCHW.
fn to_input(img: &DynamicImage) -> Vec<f32> {
    let small = img.resize_exact(SIDE, SIDE, FilterType::Triangle).to_rgb8();
    let n = (SIDE * SIDE) as usize;
    let mut v = vec![0f32; 3 * n];
    for (i, px) in small.pixels().enumerate() {
        for c in 0..3 {
            v[c * n + i] = (px[c] as f32 / 255.0 - MEAN[c]) / STD[c];
        }
    }
    v
}

fn predict(s: &mut Session, input: Vec<f32>) -> Result<Vec<f32>, String> {
    let t = Tensor::from_array(([1usize, 3, SIDE as usize, SIDE as usize], input)).map_err(|e| e.to_string())?;
    let out = s.run(ort::inputs!["input_image" => t]).map_err(|e| format!("ตัดพื้นหลังไม่สำเร็จ: {e}"))?;
    let (_, m) = out["output_image"].try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
    // the model gives logits
    Ok(m.iter().map(|&x| 1.0 / (1.0 + (-x).exp())).collect())
}

/// Drops bits of mask that are not part of the subject: specks and corner watermarks, i.e.
/// every connected piece (of mask > 5%) smaller than 2% of the biggest one.
fn drop_specks(mask: &mut [f32]) {
    let side = SIDE as usize;
    let mut label = vec![0u32; mask.len()];
    let mut sizes = vec![0usize]; // sizes[label]
    let mut stack = Vec::new();
    for start in 0..mask.len() {
        if mask[start] <= 0.05 || label[start] != 0 {
            continue;
        }
        let id = sizes.len() as u32;
        let mut size = 0;
        label[start] = id;
        stack.push(start);
        while let Some(i) = stack.pop() {
            size += 1;
            let (x, y) = (i % side, i / side);
            let mut visit = |j: usize| {
                if mask[j] > 0.05 && label[j] == 0 {
                    label[j] = id;
                    stack.push(j);
                }
            };
            if x > 0 { visit(i - 1); }
            if x + 1 < side { visit(i + 1); }
            if y > 0 { visit(i - side); }
            if y + 1 < side { visit(i + side); }
        }
        sizes.push(size);
    }
    let biggest = sizes.iter().copied().max().unwrap_or(0);
    for (m, &l) in mask.iter_mut().zip(&label) {
        if l != 0 && sizes[l as usize] * 50 < biggest {
            *m = 0.0;
        }
    }
}

/// Box blur of a w×h plane (radius r) through a summed-area table.
fn box_blur(src: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let mut sat = vec![0f64; (w + 1) * (h + 1)];
    for y in 0..h {
        let mut row = 0f64;
        for x in 0..w {
            row += src[y * w + x] as f64;
            sat[(y + 1) * (w + 1) + x + 1] = sat[y * (w + 1) + x + 1] + row;
        }
    }
    let mut out = vec![0f32; w * h];
    for y in 0..h {
        let (y0, y1) = (y.saturating_sub(r), (y + r + 1).min(h));
        for x in 0..w {
            let (x0, x1) = (x.saturating_sub(r), (x + r + 1).min(w));
            let s = sat[y1 * (w + 1) + x1] - sat[y0 * (w + 1) + x1] - sat[y1 * (w + 1) + x0] + sat[y0 * (w + 1) + x0];
            out[y * w + x] = (s / ((y1 - y0) * (x1 - x0)) as f64) as f32;
        }
    }
    out
}

/// One pass of "blur fusion" foreground estimation (Forte & Pitié 2021): the subject's own
/// colour at semi-transparent edge pixels, without the background showing through.
fn fuse(img: &[Vec<f32>; 3], fg: &[Vec<f32>; 3], bg: &[Vec<f32>; 3], a: &[f32], w: usize, h: usize, r: usize) -> ([Vec<f32>; 3], [Vec<f32>; 3]) {
    let inv: Vec<f32> = a.iter().map(|v| 1.0 - v).collect();
    let (ba, bi) = (box_blur(a, w, h, r), box_blur(&inv, w, h, r));
    let mut f_out: [Vec<f32>; 3] = Default::default();
    let mut b_out: [Vec<f32>; 3] = Default::default();
    for c in 0..3 {
        let fa: Vec<f32> = fg[c].iter().zip(a).map(|(f, a)| f * a).collect();
        let bb: Vec<f32> = bg[c].iter().zip(&inv).map(|(b, i)| b * i).collect();
        let (bf, bb) = (box_blur(&fa, w, h, r), box_blur(&bb, w, h, r));
        let bf: Vec<f32> = bf.iter().zip(&ba).map(|(f, s)| f / (s + 1e-5)).collect();
        let bb: Vec<f32> = bb.iter().zip(&bi).map(|(b, s)| b / (s + 1e-5)).collect();
        f_out[c] = (0..w * h).map(|i| (bf[i] + a[i] * (img[c][i] - a[i] * bf[i] - (1.0 - a[i]) * bb[i])).clamp(0.0, 1.0)).collect();
        b_out[c] = bb;
    }
    (f_out, b_out)
}

/// Cleans the mask, scales it to the picture as its alpha, and recolours the soft edge pixels
/// so the old background does not show through hair and outlines.
fn cut(img: &DynamicImage, mask: &[f32]) -> RgbaImage {
    let mut mask = mask.to_vec();
    drop_specks(&mut mask);
    let bytes: Vec<u8> = mask.iter().map(|v| (v * 255.0).round().clamp(0.0, 255.0) as u8).collect();
    let small = GrayImage::from_raw(SIDE, SIDE, bytes).expect("mask is SIDE×SIDE");
    let alpha = image::imageops::resize(&small, img.width(), img.height(), FilterType::Triangle);
    let mut out = img.to_rgba8();
    let (w, h) = (out.width() as usize, out.height() as usize);
    let a: Vec<f32> = alpha.as_raw().iter().map(|&v| v as f32 / 255.0).collect();
    if a.iter().any(|&v| v > 0.0 && v < 1.0) {
        let raw = out.as_raw();
        let img_c: [Vec<f32>; 3] = std::array::from_fn(|c| (0..w * h).map(|i| raw[i * 4 + c] as f32 / 255.0).collect());
        // coarse then fine, as in the paper
        let (f, b) = fuse(&img_c, &img_c, &img_c, &a, w, h, 90);
        let (f, _) = fuse(&img_c, &f, &b, &a, w, h, 6);
        for (i, px) in out.pixels_mut().enumerate() {
            if a[i] > 0.0 && a[i] < 1.0 {
                for c in 0..3 {
                    px[c] = (f[c][i] * 255.0).round() as u8;
                }
            }
        }
    }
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

/// A picture's bytes for the background editor's canvas (pictures only, at most 200 MB).
pub fn read_picture(path: &str) -> Result<Vec<u8>, String> {
    let p = Path::new(path);
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if !EXTENSIONS.contains(&ext.as_str()) {
        return Err("ไม่ใช่ไฟล์รูปภาพ".into());
    }
    let len = std::fs::metadata(p).map_err(|e| format!("เปิดรูปไม่ได้: {e}"))?.len();
    if len > 200 << 20 {
        return Err("รูปใหญ่เกินไป".into());
    }
    std::fs::read(p).map_err(|e| format!("เปิดรูปไม่ได้: {e}"))
}

/// Saves the edited picture as "<name> (แต่งพื้นหลัง).<ext>" in `dir` (never over a file).
pub fn save_edited(data: &[u8], dir: &str, name: &str, ext: &str) -> Result<String, String> {
    let ext = if ext == "jpg" { "jpg" } else { "png" };
    let dir = Path::new(dir);
    std::fs::create_dir_all(dir).map_err(|e| format!("สร้างโฟลเดอร์ไม่ได้: {e}"))?;
    let to = unique_file(dir, &format!("{} (แต่งพื้นหลัง)", safe_file_name(name)), ext);
    std::fs::write(&to, data).map_err(|e| format!("บันทึกรูปไม่ได้: {e}"))?;
    Ok(to.to_string_lossy().into_owned())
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
        // top-left is red, top-right is blue (ImageNet-normalized)
        let hi = |c: usize| (1.0 - MEAN[c]) / STD[c];
        let lo = |c: usize| -MEAN[c] / STD[c];
        assert!((v[0] - hi(0)).abs() < 1e-3 && (v[2 * n] - lo(2)).abs() < 1e-3);
        let r = SIDE as usize - 1;
        assert!((v[r] - lo(0)).abs() < 1e-3 && (v[2 * n + r] - hi(2)).abs() < 1e-3);
    }

    #[test]
    fn mask_becomes_alpha_at_full_size() {
        let img = DynamicImage::ImageRgba8(RgbaImage::from_pixel(300, 200, Rgba([10, 20, 30, 255])));
        // left half background, right half subject
        let mask: Vec<f32> = (0..SIDE * SIDE).map(|i| if i % SIDE < SIDE / 2 { 0.0 } else { 1.0 }).collect();
        let out = cut(&img, &mask);
        assert_eq!(out.dimensions(), (300, 200));
        assert_eq!(out.get_pixel(5, 100)[3], 0);
        assert_eq!(out.get_pixel(295, 100)[3], 255);
        assert_eq!(&out.get_pixel(295, 100).0[..3], &[10, 20, 30]);
    }

    #[test]
    fn specks_and_watermarks_are_dropped() {
        let s = SIDE as usize;
        let mut mask = vec![0f32; s * s];
        for y in 100..900 { for x in 300..700 { mask[y * s + x] = 1.0; } } // the subject
        for y in 950..980 { for x in 10..40 { mask[y * s + x] = 0.8; } } // a corner logo
        for y in 500..520 { for x in 690..720 { mask[y * s + x] = 0.6; } } // touching the subject
        drop_specks(&mut mask);
        assert_eq!(mask[960 * s + 20], 0.0);
        assert_eq!(mask[500 * s + 500], 1.0);
        assert_eq!(mask[510 * s + 715], 0.6);
    }

    #[test]
    fn edge_colour_drops_the_background() {
        // a red subject on a white background, with a soft edge column
        let (w, h) = (40usize, 10usize);
        let a: Vec<f32> = (0..w * h).map(|i| match i % w { x if x < 18 => 1.0, 18..=21 => 0.5, _ => 0.0 }).collect();
        let img: [Vec<f32>; 3] = std::array::from_fn(|c| (0..w * h).map(|i| {
            let fg = if c == 0 { 1.0 } else { 0.0 };
            a[i] * fg + (1.0 - a[i]) * 1.0
        }).collect());
        let (f, b) = fuse(&img, &img, &img, &a, w, h, 8);
        let (f, _) = fuse(&img, &f, &b, &a, w, h, 2);
        let i = 5 * w + 19; // a half-transparent pixel: pink in the photo, red underneath
        assert!(img[1][i] > 0.4);
        assert!(f[0][i] > 0.9 && f[1][i] < 0.2 && f[2][i] < 0.2, "{} {} {}", f[0][i], f[1][i], f[2][i]);
    }

    #[test]
    fn editor_reads_only_pictures_and_saves_beside() {
        let d = std::env::temp_dir().join(format!("bk-bg-ed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("secret.txt"), b"x").unwrap();
        assert!(read_picture(d.join("secret.txt").to_str().unwrap()).is_err());
        let a = save_edited(b"png", d.to_str().unwrap(), "รูป", "png").unwrap();
        let b = save_edited(b"jpg", d.to_str().unwrap(), "รูป", "jpg").unwrap();
        let c = save_edited(b"png", d.to_str().unwrap(), "รูป", "exe").unwrap();
        assert!(a.ends_with("รูป (แต่งพื้นหลัง).png") && b.ends_with("รูป (แต่งพื้นหลัง).jpg"), "{a} {b}");
        assert!(c.ends_with("รูป (แต่งพื้นหลัง) (2).png"), "{c}");
        assert_eq!(read_picture(&a).unwrap(), b"png");
        let _ = std::fs::remove_dir_all(&d);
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

    /// Real model: BK_PACK = models folder (with the runtime + BiRefNet), BK_IMG = a photo.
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
        let mean = masks[0].iter().zip(&masks[1]).map(|(a, b)| (a - b).abs()).sum::<f32>() / masks[0].len() as f32;
        println!("GPU/CPU difference max {diff}, mean {mean}");
        assert!(diff < 0.3 && mean < 1e-3, "fp16 on the card vs the processor");
        let t = std::time::Instant::now();
        let out = cut(&img, &masks[0]);
        println!("clean-up + alpha: {:?}", t.elapsed());
        let fg = out.pixels().filter(|p| p[3] > 128).count() as f64 / out.pixels().len() as f64;
        println!("subject {:.1}% of the picture", fg * 100.0);
        assert!(fg > 0.05 && fg < 0.95);
        let p = std::env::temp_dir().join("bk-bg-live.png");
        out.save(&p).unwrap();
        println!("saved {}", p.display());
    }
}
