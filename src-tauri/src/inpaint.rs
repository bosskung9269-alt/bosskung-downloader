// "ลบสิ่งของ": the user paints over what should go (a person, a watermark, text) and LaMa
// (big-lama, Apache-2.0) fills it in from what is around it, in ONNX Runtime — the graphics card
// through DirectML when it works, else the processor. LaMa works on 512×512, so each painted
// spot is cut out with room around it, filled, and only the painted part goes back with a soft
// edge: the rest of the picture is never touched and stays as sharp as it was.
use crate::bgremove::open_image;
use crate::stems::engine::{session, Device};
use crate::stems::{ensure_files, missing_files, runtime, safe_file_name, unique_file, PackFile};
use image::{imageops::FilterType, DynamicImage, GrayImage, RgbImage};
use ort::session::Session;
use ort::value::Tensor;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// big-lama (advimman/lama), the Carve/LaMa-ONNX export with its 2-D × 5-D MatMuls rewritten so
/// DirectML runs them (tools/stem-models/lama_dml.py); float32 — float16 overflows.
const MODEL: PackFile = ("lama-inpaint.onnx", 208_056_461, "0022c4ba4128830661930ba45e74c20a1a5c01df7d7e81d6cc11a7589eb86495");
/// The model's fixed input size.
const SIDE: usize = 512;
/// Smallest piece of picture cut out around a spot (less context fills worse).
const MIN_CROP: u32 = 256;

fn files() -> Vec<PackFile> {
    let mut v = runtime();
    v.push(MODEL);
    v
}

/// Bytes still to download before the first erase (0 = ready).
pub fn missing_bytes() -> u64 {
    missing_files(&files())
}

/// Where each erase result waits until "บันทึก"; emptied on every start.
pub fn work_root() -> PathBuf {
    std::env::temp_dir().join("BossKung Downloader - ลบสิ่งของ")
}

#[derive(Clone, Debug, Serialize)]
pub struct Done {
    pub out: String,
    pub device: Device,
    /// spots filled
    pub spots: usize,
}

pub struct Eraser {
    model: Mutex<Option<(Session, Device)>>,
    next: AtomicU64,
}

impl Eraser {
    pub fn new() -> Self {
        let root = work_root();
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::create_dir_all(&root);
        Eraser { model: Mutex::new(None), next: AtomicU64::new(1) }
    }

    /// Fills what `mask_png` (white = remove, any size: it is stretched to the picture) covers in
    /// the picture at `src`, and writes the result as a new PNG in the work folder.
    pub fn erase(&self, src: &str, mask_png: &[u8], pack_progress: &dyn Fn(f64)) -> Result<Done, String> {
        let pack = ensure_files(files(), pack_progress)?;
        let img = open_image(Path::new(src))?;
        let (w, h) = (img.width(), img.height());
        let mut mask = image::load_from_memory(mask_png).map_err(|e| format!("อ่านส่วนที่ระบายไม่ได้: {e}"))?.to_luma8();
        if (mask.width(), mask.height()) != (w, h) {
            mask = image::imageops::resize(&mask, w, h, FilterType::Triangle);
        }
        if !mask.pixels().any(|p| p[0] > 127) {
            return Err("ยังไม่ได้ระบายตรงที่จะลบ".into());
        }
        let mut guard = self.model.lock().unwrap();
        if guard.is_none() {
            *guard = Some(match open_model(&pack, Device::Gpu) {
                Ok(s) => (s, Device::Gpu),
                Err(_) => (open_model(&pack, Device::Cpu)?, Device::Cpu),
            });
        }
        let m = guard.as_mut().unwrap();
        let mut first = true;
        let device = std::cell::Cell::new(m.1);
        let (filled, spots) = fill(&img.to_rgb8(), &mask, &mut |i, k| {
            let mut y = infer(&mut m.0, i, k)?;
            // a graphics card that runs the model wrong: use the processor from now on
            if first && device.get() == Device::Gpu && y.iter().any(|v| !v.is_finite()) {
                m.0 = open_model(&pack, Device::Cpu)?;
                device.set(Device::Cpu);
                y = infer(&mut m.0, i, k)?;
            }
            first = false;
            Ok(y)
        })?;
        m.1 = device.get();
        let out_img = keep_alpha(&img, filled);
        std::fs::create_dir_all(work_root()).map_err(|e| e.to_string())?;
        let n = self.next.fetch_add(1, Ordering::SeqCst);
        let out = work_root().join(format!("{n}.png"));
        out_img.save(&out).map_err(|e| format!("บันทึกรูปไม่ได้: {e}"))?;
        Ok(Done { out: out.to_string_lossy().into_owned(), device: m.1, spots })
    }
}

fn open_model(pack: &Path, device: Device) -> Result<Session, String> {
    session(pack, &pack.join(MODEL.0), device)
}

/// image: 3×512×512 in 0..1 with the hole blanked; mask: 512×512, 1 = fill. Out: 0..255.
fn infer(s: &mut Session, image: &[f32], mask: &[f32]) -> Result<Vec<f32>, String> {
    let i = Tensor::from_array(([1usize, 3, SIDE, SIDE], image.to_vec())).map_err(|e| e.to_string())?;
    let k = Tensor::from_array(([1usize, 1, SIDE, SIDE], mask.to_vec())).map_err(|e| e.to_string())?;
    let out = s.run(ort::inputs!["image" => i, "mask" => k]).map_err(|e| format!("ลบไม่สำเร็จ: {e}"))?;
    let (_, y) = out["output"].try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
    Ok(y.to_vec())
}

/// A rectangle x0..x1, y0..y1 (end exclusive).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
}

impl Rect {
    fn touches(&self, o: &Rect) -> bool {
        self.x0 < o.x1 && o.x0 < self.x1 && self.y0 < o.y1 && o.y0 < self.y1
    }
    fn join(&self, o: &Rect) -> Rect {
        Rect { x0: self.x0.min(o.x0), y0: self.y0.min(o.y0), x1: self.x1.max(o.x1), y1: self.y1.max(o.y1) }
    }
}

/// The mask made a little bigger: edges of what is removed (shadows, soft outlines) go too.
fn grow(mask: &GrayImage, r: u32) -> Vec<bool> {
    let (w, h) = (mask.width() as usize, mask.height() as usize);
    let src: Vec<bool> = mask.pixels().map(|p| p[0] > 127).collect();
    let r = r as usize;
    // a square grown in two passes (rows, then columns)
    let mut rows = vec![false; w * h];
    for y in 0..h {
        let mut last: Option<usize> = None; // last set pixel to the left
        let mut next = vec![usize::MAX; w]; // nearest set pixel at or to the right
        let mut n = usize::MAX;
        for x in (0..w).rev() {
            if src[y * w + x] {
                n = x;
            }
            next[x] = n;
        }
        for x in 0..w {
            if src[y * w + x] {
                last = Some(x);
            }
            let left = last.is_some_and(|l| x - l <= r);
            let right = next[x] != usize::MAX && next[x] - x <= r;
            rows[y * w + x] = left || right;
        }
    }
    let mut out = vec![false; w * h];
    for x in 0..w {
        let mut last: Option<usize> = None;
        let mut next = vec![usize::MAX; h];
        let mut n = usize::MAX;
        for y in (0..h).rev() {
            if rows[y * w + x] {
                n = y;
            }
            next[y] = n;
        }
        for y in 0..h {
            if rows[y * w + x] {
                last = Some(y);
            }
            out[y * w + x] = last.is_some_and(|l| y - l <= r) || (next[y] != usize::MAX && next[y] - y <= r);
        }
    }
    out
}

/// Bounding boxes of the separate painted spots.
fn spots(mask: &[bool], w: usize, h: usize) -> Vec<Rect> {
    let mut seen = vec![false; w * h];
    let mut out = vec![];
    let mut stack = vec![];
    for start in 0..w * h {
        if !mask[start] || seen[start] {
            continue;
        }
        let mut r = Rect { x0: u32::MAX, y0: u32::MAX, x1: 0, y1: 0 };
        seen[start] = true;
        stack.push(start);
        while let Some(i) = stack.pop() {
            let (x, y) = (i % w, i / w);
            r = Rect { x0: r.x0.min(x as u32), y0: r.y0.min(y as u32), x1: r.x1.max(x as u32 + 1), y1: r.y1.max(y as u32 + 1) };
            let mut push = |j: usize| {
                if mask[j] && !seen[j] {
                    seen[j] = true;
                    stack.push(j);
                }
            };
            if x > 0 { push(i - 1); }
            if x + 1 < w { push(i + 1); }
            if y > 0 { push(i - w); }
            if y + 1 < h { push(i + w); }
        }
        out.push(r);
    }
    out
}

/// The piece cut out around a spot: about twice its size (room to learn from), square where
/// the picture allows, inside the picture.
fn crop_around(s: &Rect, w: u32, h: u32) -> Rect {
    let side = ((s.x1 - s.x0).max(s.y1 - s.y0) * 2).max(MIN_CROP);
    let place = |a0: u32, a1: u32, len: u32| -> (u32, u32) {
        let side = side.min(len);
        let mid = (a0 + a1) / 2;
        let start = mid.saturating_sub(side / 2).min(len - side);
        (start, start + side)
    };
    let (x0, x1) = place(s.x0, s.x1, w);
    let (y0, y1) = place(s.y0, s.y1, h);
    Rect { x0, y0, x1, y1 }
}

/// Spots whose pieces overlap are done together, so no fill paints over another.
fn pieces(spots: &[Rect], w: u32, h: u32) -> Vec<Rect> {
    let mut boxes: Vec<Rect> = spots.to_vec();
    loop {
        let crops: Vec<Rect> = boxes.iter().map(|b| crop_around(b, w, h)).collect();
        let mut merged = false;
        'outer: for i in 0..boxes.len() {
            for j in i + 1..boxes.len() {
                if crops[i].touches(&crops[j]) {
                    boxes[i] = boxes[i].join(&boxes[j]);
                    boxes.remove(j);
                    merged = true;
                    break 'outer;
                }
            }
        }
        if !merged {
            return boxes.iter().map(|b| crop_around(b, w, h)).collect();
        }
    }
}

/// Fills the painted parts of `rgb`. `model(image, mask)` gets one 512×512 piece (planar RGB in
/// 0..1, hole blanked; mask 1 = fill) and returns it filled, planar RGB in 0..255.
/// Returns the picture and how many pieces were filled.
pub fn fill(
    rgb: &RgbImage,
    mask: &GrayImage,
    model: &mut dyn FnMut(&[f32], &[f32]) -> Result<Vec<f32>, String>,
) -> Result<(RgbImage, usize), String> {
    let (w, h) = (rgb.width(), rgb.height());
    let long = w.max(h);
    let grow_r = 3 + long / 500;
    let feather = 2 + long / 800;
    let hole = grow(mask, grow_r);
    let crops = pieces(&spots(&hole, w as usize, h as usize), w, h);
    let mut out = rgb.clone();
    let n = SIDE * SIDE;
    for c in &crops {
        let (cw, ch) = (c.x1 - c.x0, c.y1 - c.y0);
        let piece = image::imageops::crop_imm(rgb, c.x0, c.y0, cw, ch).to_image();
        let small = image::imageops::resize(&piece, SIDE as u32, SIDE as u32, FilterType::CatmullRom);
        let mut m = vec![0f32; n];
        for (k, v) in m.iter_mut().enumerate() {
            let (x, y) = (k % SIDE, k / SIDE);
            // a model pixel is a hole if any picture pixel under it is
            let (sx0, sy0) = (c.x0 as usize + x * cw as usize / SIDE, c.y0 as usize + y * ch as usize / SIDE);
            let (sx1, sy1) = (c.x0 as usize + ((x + 1) * cw as usize).div_ceil(SIDE), c.y0 as usize + ((y + 1) * ch as usize).div_ceil(SIDE));
            'any: for sy in sy0..sy1.max(sy0 + 1).min(h as usize) {
                for sx in sx0..sx1.max(sx0 + 1).min(w as usize) {
                    if hole[sy * w as usize + sx] {
                        *v = 1.0;
                        break 'any;
                    }
                }
            }
        }
        let mut input = vec![0f32; 3 * n];
        for (k, p) in small.pixels().enumerate() {
            for ch_ in 0..3 {
                input[ch_ * n + k] = p[ch_] as f32 / 255.0 * (1.0 - m[k]);
            }
        }
        let y = model(&input, &m)?;
        if y.len() != 3 * n {
            return Err("ผลจากโมเดลขนาดไม่ถูกต้อง".into());
        }
        let filled = RgbImage::from_fn(SIDE as u32, SIDE as u32, |x, yy| {
            let k = yy as usize * SIDE + x as usize;
            let v = |c: usize| (y[c * n + k].clamp(0.0, 255.0) + 0.5) as u8;
            image::Rgb([v(0), v(1), v(2)])
        });
        let back = image::imageops::resize(&filled, cw, ch, FilterType::CatmullRom);
        // soft edge: the hole, blurred a little; inside the painted part the fill is used fully
        let local: Vec<f32> = (0..ch).flat_map(|y| (0..cw).map(move |x| (x, y))).map(|(x, y)| hole[((c.y0 + y) * w + c.x0 + x) as usize] as u8 as f32).collect();
        let soft = blur(&local, cw as usize, ch as usize, feather as usize);
        for yy in 0..ch {
            for xx in 0..cw {
                let k = (yy * cw + xx) as usize;
                // what the user painted is replaced completely; the grown ring fades out
                let a = if mask.get_pixel(c.x0 + xx, c.y0 + yy)[0] > 127 {
                    1.0
                } else if local[k] > 0.5 {
                    (soft[k] * 2.0 - 1.0).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                if a <= 0.0 {
                    continue;
                }
                let (o, f) = (*rgb.get_pixel(c.x0 + xx, c.y0 + yy), back.get_pixel(xx, yy));
                let mix = |i: usize| (o[i] as f32 * (1.0 - a) + f[i] as f32 * a + 0.5) as u8;
                out.put_pixel(c.x0 + xx, c.y0 + yy, image::Rgb([mix(0), mix(1), mix(2)]));
            }
        }
    }
    Ok((out, crops.len()))
}

fn blur(src: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    if r == 0 {
        return src.to_vec();
    }
    let pass = |src: &[f32], horiz: bool| -> Vec<f32> {
        let mut out = vec![0f32; w * h];
        let (len, lines) = if horiz { (w, h) } else { (h, w) };
        for l in 0..lines {
            let at = |i: usize| if horiz { l * w + i } else { i * w + l };
            for i in 0..len {
                let (a, b) = (i.saturating_sub(r), (i + r).min(len - 1));
                let s: f32 = (a..=b).map(|j| src[at(j)]).sum();
                out[at(i)] = s / (b - a + 1) as f32;
            }
        }
        out
    };
    pass(&pass(src, true), false)
}

/// See-through pictures keep their transparency.
fn keep_alpha(src: &DynamicImage, rgb: RgbImage) -> DynamicImage {
    if !src.color().has_alpha() {
        return DynamicImage::ImageRgb8(rgb);
    }
    let mut rgba = src.to_rgba8();
    for (p, q) in rgba.pixels_mut().zip(rgb.pixels()) {
        p[0] = q[0];
        p[1] = q[1];
        p[2] = q[2];
    }
    DynamicImage::ImageRgba8(rgba)
}

/// Saves the result as "<name> (ลบสิ่งของ).png|jpg" in `dir` (JPG: transparent parts white).
pub fn save(path: &str, dir: &str, name: &str, ext: &str) -> Result<String, String> {
    let img = open_image(Path::new(path))?;
    let dir = Path::new(dir);
    std::fs::create_dir_all(dir).map_err(|e| format!("สร้างโฟลเดอร์ไม่ได้: {e}"))?;
    let ext = if ext == "jpg" { "jpg" } else { "png" };
    let to = unique_file(dir, &format!("{} (ลบสิ่งของ)", safe_file_name(name)), ext);
    let res = if ext == "jpg" {
        let rgba = img.to_rgba8();
        let flat = RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
            let p = rgba.get_pixel(x, y);
            let a = p[3] as f32 / 255.0;
            let v = |i: usize| (p[i] as f32 * a + 255.0 * (1.0 - a) + 0.5) as u8;
            image::Rgb([v(0), v(1), v(2)])
        });
        let mut f = std::io::BufWriter::new(std::fs::File::create(&to).map_err(|e| format!("บันทึกรูปไม่ได้: {e}"))?);
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut f, 95).encode_image(&flat).map_err(|e| e.to_string())
    } else {
        img.save(&to).map_err(|e| e.to_string())
    };
    res.map_err(|e| format!("บันทึกรูปไม่ได้: {e}"))?;
    Ok(to.to_string_lossy().into_owned())
}

/// Removes a file from the work folder (never anything outside it).
pub fn discard(file: &str) {
    if let (Ok(r), Ok(f)) = (work_root().canonicalize(), Path::new(file).canonicalize()) {
        if f.starts_with(&r) {
            let _ = std::fs::remove_file(f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// stands in for the model: the hole becomes pure green, the rest stays as given
    fn green(image: &[f32], mask: &[f32]) -> Result<Vec<f32>, String> {
        let n = SIDE * SIDE;
        let mut y = vec![0f32; 3 * n];
        for k in 0..n {
            for c in 0..3 {
                y[c * n + k] = if mask[k] > 0.5 { [0.0, 255.0, 0.0][c] } else { image[c * n + k] * 255.0 };
            }
        }
        Ok(y)
    }

    fn picture(w: u32, h: u32) -> RgbImage {
        RgbImage::from_fn(w, h, |x, y| image::Rgb([(x * 7 % 256) as u8, (y * 5 % 256) as u8, 100]))
    }

    fn paint(w: u32, h: u32, boxes: &[(u32, u32, u32, u32)]) -> GrayImage {
        GrayImage::from_fn(w, h, |x, y| image::Luma([if boxes.iter().any(|&(a, b, c, d)| x >= a && x < c && y >= b && y < d) { 255 } else { 0 }]))
    }

    #[test]
    fn only_the_painted_part_changes() {
        let (w, h) = (1200, 800);
        let src = picture(w, h);
        let mask = paint(w, h, &[(500, 300, 560, 380)]);
        let (out, n) = fill(&src, &mask, &mut green).unwrap();
        assert_eq!(n, 1);
        // painted: filled completely
        for (x, y) in [(500, 300), (530, 340), (559, 379)] {
            assert_eq!(out.get_pixel(x, y).0, [0, 255, 0], "at {x},{y}");
        }
        // far away: untouched to the last bit
        let mut changed_far = 0;
        for y in 0..h {
            for x in 0..w {
                let near = x + 20 >= 500 && x < 560 + 20 && y + 20 >= 300 && y < 380 + 20;
                if !near && out.get_pixel(x, y) != src.get_pixel(x, y) {
                    changed_far += 1;
                }
            }
        }
        assert_eq!(changed_far, 0);
    }

    #[test]
    fn separate_spots_are_separate_pieces_and_close_ones_join() {
        let (w, h) = (3000, 2000);
        let mut calls = 0;
        let mask = paint(w, h, &[(100, 100, 140, 130), (2800, 1800, 2850, 1850)]);
        let (_, n) = fill(&picture(w, h), &mask, &mut |i, m| { calls += 1; green(i, m) }).unwrap();
        assert_eq!((n, calls), (2, 2));
        let mask = paint(w, h, &[(100, 100, 140, 130), (200, 100, 240, 130)]);
        let (out, n) = fill(&picture(w, h), &mask, &mut green).unwrap();
        assert_eq!(n, 1);
        assert_eq!(out.get_pixel(220, 115).0, [0, 255, 0]);
    }

    #[test]
    fn pieces_stay_inside_the_picture() {
        for (w, h) in [(300u32, 200u32), (100, 900), (5000, 300)] {
            for s in [Rect { x0: 0, y0: 0, x1: 10, y1: 10 }, Rect { x0: w - 50, y0: h - 20, x1: w, y1: h }, Rect { x0: 0, y0: 0, x1: w, y1: h }] {
                let c = crop_around(&s, w, h);
                assert!(c.x1 <= w && c.y1 <= h && c.x0 < c.x1 && c.y0 < c.y1, "{w}x{h} {s:?} -> {c:?}");
                assert!(c.x0 <= s.x0 && c.y0 <= s.y0 && c.x1 >= s.x1 && c.y1 >= s.y1, "covers the spot: {s:?} -> {c:?}");
            }
        }
        // small and tiny pictures work too
        let (out, _) = fill(&picture(60, 40), &paint(60, 40, &[(10, 10, 20, 20)]), &mut green).unwrap();
        assert_eq!(out.get_pixel(15, 15).0, [0, 255, 0]);
    }

    #[test]
    fn grow_makes_the_mask_bigger_by_r() {
        let mask = paint(50, 50, &[(20, 20, 21, 21)]);
        let g = grow(&mask, 3);
        assert!(g[20 * 50 + 23] && g[23 * 50 + 23] && g[17 * 50 + 17]);
        assert!(!g[20 * 50 + 24] && !g[16 * 50 + 20]);
    }

    #[test]
    fn transparency_and_save_names() {
        let src = DynamicImage::ImageRgba8(image::RgbaImage::from_fn(4, 4, |x, _| image::Rgba([9, 9, 9, if x < 2 { 0 } else { 255 }])));
        let out = keep_alpha(&src, RgbImage::from_pixel(4, 4, image::Rgb([1, 2, 3])));
        let o = out.as_rgba8().unwrap();
        assert_eq!((o.get_pixel(0, 0).0, o.get_pixel(3, 0).0), ([1, 2, 3, 0], [1, 2, 3, 255]));
        let d = std::env::temp_dir().join(format!("bk-ip-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("x.png");
        out.save(&f).unwrap();
        let a = save(f.to_str().unwrap(), d.to_str().unwrap(), "รูป", "png").unwrap();
        let b = save(f.to_str().unwrap(), d.to_str().unwrap(), "รูป", "jpg").unwrap();
        assert!(a.ends_with("รูป (ลบสิ่งของ).png") && b.ends_with("รูป (ลบสิ่งของ).jpg"), "{a} {b}");
        let j = image::open(&b).unwrap().to_rgb8();
        assert_eq!(j.get_pixel(0, 0).0.map(|v| v > 240), [true; 3], "transparent -> white in JPG");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Real model: `BK_PACK=<folder with onnxruntime.dll, DirectML.dll, lama-inpaint.onnx>
    /// BK_IMG=<picture> BK_MASK=<white = remove> cargo test --release live_inpaint -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_inpaint() {
        let pack = PathBuf::from(std::env::var("BK_PACK").expect("BK_PACK"));
        let img = open_image(Path::new(&std::env::var("BK_IMG").expect("BK_IMG"))).unwrap().to_rgb8();
        let mask = image::open(std::env::var("BK_MASK").expect("BK_MASK")).unwrap().to_luma8();
        let dir = std::env::temp_dir().join("bk-live-inpaint");
        std::fs::create_dir_all(&dir).unwrap();
        let mut outs = vec![];
        for device in [Device::Gpu, Device::Cpu] {
            let mut s = open_model(&pack, device).unwrap();
            let t = std::time::Instant::now();
            let (out, n) = fill(&img, &mask, &mut |i, m| infer(&mut s, i, m)).unwrap();
            println!("{device:?}: {n} piece(s) in {:.2}s", t.elapsed().as_secs_f64());
            out.save(dir.join(format!("{device:?}.png"))).unwrap();
            outs.push(out);
        }
        let max = outs[0].pixels().zip(outs[1].pixels()).flat_map(|(p, q)| (0..3).map(move |c| p[c].abs_diff(q[c]))).max().unwrap();
        println!("GPU vs CPU max {max}");
        assert!(max < 30);
    }
}
