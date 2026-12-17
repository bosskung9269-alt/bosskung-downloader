//! Turns a user's RVC `.pth` into a voice folder ONNX Runtime can run:
//! `model.onnx` (a weightless graph shipped with the app, one per RVC architecture)
//! and `voice.bin` (the voice's weights, fp32, at the offsets the graph names).

use super::pth::{self, Tensor, Value};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Deserialize)]
pub struct Manifest {
    pub size: usize,
    pub tensors: Vec<Entry>,
}

#[derive(Deserialize)]
pub struct Entry {
    pub name: String,
    pub shape: Vec<usize>,
    pub offset: usize,
}

/// The weights of a voice model, weight norm already folded.
pub fn weights(model: &Value) -> Result<BTreeMap<String, Tensor>, String> {
    let mut w = BTreeMap::new();
    match model.get("weight") {
        Some(Value::Dict(items)) => {
            for (k, v) in items {
                if let (Value::Str(k), Value::Tensor(t)) = (k, v) {
                    w.insert(k.clone(), t.clone());
                }
            }
        }
        _ => return Err("ไฟล์นี้ไม่มีน้ำหนักของโมเดลเสียง (อาจเป็นไฟล์ตอนเทรน ไม่ใช่โมเดลสำหรับใช้งาน)".into()),
    }
    pth::fold_weight_norm(&mut w)?;
    Ok(w)
}

/// voice.bin bytes laid out as the template's manifest says.
pub fn pack(w: &BTreeMap<String, Tensor>, man: &Manifest) -> Result<Vec<u8>, String> {
    let mut buf = vec![0u8; man.size];
    for e in &man.tensors {
        let t = w.get(&e.name).ok_or_else(|| format!("โมเดลนี้ไม่มี {}", e.name))?;
        if t.data.len() != e.shape.iter().product::<usize>() {
            return Err(format!("{}: ขนาด {:?} ไม่ตรงกับแบบ {:?}", e.name, t.shape, e.shape));
        }
        let out = buf.get_mut(e.offset..e.offset + t.data.len() * 4).ok_or("manifest offset")?;
        for (i, x) in t.data.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&x.to_le_bytes());
        }
    }
    Ok(buf)
}

pub fn import(pth_file: &Path, template_onnx: &Path, template_json: &Path, dir: &Path) -> Result<(), String> {
    let model = pth::read(pth_file)?;
    let w = weights(&model)?;
    let man: Manifest = serde_json::from_slice(&std::fs::read(template_json).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let bin = pack(&w, &man)?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("voice.bin"), bin).map_err(|e| e.to_string())?;
    std::fs::copy(template_onnx, dir.join("model.onnx")).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Spike check: BK_RVC = folder with test_40k.pth + template_40k.{onnx,json}.
    /// Writes voice_rust_40k/ there; compare with `python check.py out 40k out/voice_rust_40k/model.onnx`.
    #[test]
    #[ignore]
    fn import_a_real_voice() {
        let d = std::path::PathBuf::from(std::env::var("BK_RVC").expect("BK_RVC"));
        let t0 = std::time::Instant::now();
        import(&d.join("test_40k.pth"), &d.join("template_40k.onnx"), &d.join("template_40k.json"), &d.join("voice_rust_40k")).unwrap();
        eprintln!("imported in {:?}", t0.elapsed());
    }
}
