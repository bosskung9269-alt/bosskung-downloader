//! Turns a user's RVC `.pth` into a voice folder ONNX Runtime can run:
//! `model.onnx` (a weightless graph built into the app, one per RVC architecture),
//! `voice.bin` (the voice's weights, fp32, at the offsets the graph names) and
//! `template.json` (chunk length, sample rate…).

use super::pth::{self, Tensor, Value};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// (name, graph, manifest) for every RVC architecture with pitch (the kind people share).
const TEMPLATES: [(&str, &[u8], &str); 6] = [
    ("v1-32k", include_bytes!("../../assets/rvc/rvc-v1-32k.onnx"), include_str!("../../assets/rvc/rvc-v1-32k.json")),
    ("v1-40k", include_bytes!("../../assets/rvc/rvc-v1-40k.onnx"), include_str!("../../assets/rvc/rvc-v1-40k.json")),
    ("v1-48k", include_bytes!("../../assets/rvc/rvc-v1-48k.onnx"), include_str!("../../assets/rvc/rvc-v1-48k.json")),
    ("v2-32k", include_bytes!("../../assets/rvc/rvc-v2-32k.onnx"), include_str!("../../assets/rvc/rvc-v2-32k.json")),
    ("v2-40k", include_bytes!("../../assets/rvc/rvc-v2-40k.onnx"), include_str!("../../assets/rvc/rvc-v2-40k.json")),
    ("v2-48k", include_bytes!("../../assets/rvc/rvc-v2-48k.onnx"), include_str!("../../assets/rvc/rvc-v2-48k.json")),
];

#[derive(Deserialize, Debug)]
pub struct Manifest {
    #[serde(flatten)]
    pub t: Template,
    pub size: usize,
    pub tensors: Vec<Entry>,
}

/// What running a voice needs to know about its graph.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Template {
    pub version: String,
    pub sr: usize,
    pub chunk: usize,
    pub upp: usize,
    pub dim: usize,
    pub upsample_rates: Vec<usize>,
}

impl Template {
    pub fn read(dir: &Path) -> Result<Template, String> {
        let b = std::fs::read(dir.join("template.json")).map_err(|_| "โฟลเดอร์เสียงนี้ไม่สมบูรณ์".to_string())?;
        serde_json::from_slice(&b).map_err(|e| e.to_string())
    }
}

#[derive(Deserialize, Debug)]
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
        _ => return Err("ไฟล์นี้ไม่ใช่โมเดลเสียงสำหรับใช้งาน (อาจเป็นไฟล์ระหว่างเทรน เช่น G_xxxx.pth / D_xxxx.pth)".into()),
    }
    pth::fold_weight_norm(&mut w)?;
    Ok(w)
}

fn ints(v: Option<&Value>) -> Vec<usize> {
    match v {
        Some(Value::List(xs)) | Some(Value::Tuple(xs)) => xs.iter().filter_map(|x| if let Value::Int(i) = x { Some(*i as usize) } else { None }).collect(),
        _ => vec![],
    }
}

/// Which built-in graph fits this model: v1/v2 from the content width, the rate and the
/// upsampling from its saved config.
pub fn pick(model: &Value, w: &BTreeMap<String, Tensor>) -> Result<(&'static str, Manifest, &'static [u8]), String> {
    if matches!(model.get("f0"), Some(Value::Int(0))) {
        return Err("โมเดลนี้เทรนแบบไม่มีระดับเสียง (f0 = 0) ใช้ร้องเพลงไม่ได้".into());
    }
    let dim = w.get("enc_p.emb_phone.weight").and_then(|t| t.shape.get(1).copied()).ok_or("ไฟล์นี้ไม่ใช่โมเดลเสียง RVC")?;
    let version = match dim {
        768 => "v2",
        256 => "v1",
        _ => return Err(format!("ไม่รองรับโมเดลแบบนี้ (ช่องเนื้อเสียง {dim})")),
    };
    let config = match model.get("config") {
        Some(Value::List(c)) | Some(Value::Tuple(c)) => c.clone(),
        _ => return Err("ไฟล์นี้ไม่มีค่าตั้งของโมเดล".into()),
    };
    let ups = ints(config.get(12));
    let sr = match config.last() {
        Some(Value::Int(sr)) => *sr as usize,
        Some(Value::Str(s)) => s.trim_end_matches('k').parse::<usize>().map(|k| k * 1000).unwrap_or(0),
        _ => 0,
    };
    for (name, graph, json) in TEMPLATES {
        let m: Manifest = serde_json::from_str(json).map_err(|e| e.to_string())?;
        if m.t.version == version && m.t.sr == sr && m.t.upsample_rates == ups {
            return Ok((name, m, graph));
        }
    }
    Err(format!("ยังไม่รองรับโมเดลแบบนี้ ({version}, {sr} Hz, ขยาย {ups:?})"))
}

/// voice.bin bytes laid out as the graph's manifest says.
pub fn pack(w: &BTreeMap<String, Tensor>, man: &Manifest) -> Result<Vec<u8>, String> {
    let mut buf = vec![0u8; man.size];
    for e in &man.tensors {
        let t = w.get(&e.name).ok_or_else(|| format!("โมเดลนี้ไม่มี {}", e.name))?;
        let want: usize = e.shape.iter().product();
        let data: Vec<f32> = if t.data.len() == want {
            t.data.clone()
        } else if e.name == "emb_g.weight" && t.shape.len() == 2 && t.shape[1] == e.shape[1] {
            // speaker table: only speaker 0 is used; other counts are cut or padded
            let mut d = t.data.clone();
            d.resize(want, 0.0);
            d
        } else {
            return Err(format!("{}: ขนาด {:?} ไม่ตรงกับแบบ {:?}", e.name, t.shape, e.shape));
        };
        let out = buf.get_mut(e.offset..e.offset + want * 4).ok_or("manifest offset")?;
        for (i, x) in data.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&x.to_le_bytes());
        }
    }
    Ok(buf)
}

/// Reads `pth_file` and writes model.onnx + voice.bin + template.json into `dir`.
pub fn import(pth_file: &Path, dir: &Path) -> Result<Template, String> {
    let model = pth::read(pth_file)?;
    let w = weights(&model)?;
    let (_, man, graph) = pick(&model, &w)?;
    let bin = pack(&w, &man)?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("voice.bin"), bin).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("model.onnx"), graph).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("template.json"), serde_json::to_vec(&man.t).unwrap()).map_err(|e| e.to_string())?;
    Ok(man.t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(dim: usize, sr: Value, ups: &[i64], f0: i64) -> (Value, BTreeMap<String, Tensor>) {
        let ups = Value::List(ups.iter().map(|u| Value::Int(*u)).collect());
        let mut config = vec![Value::Int(0); 12];
        config.push(ups);
        config.extend([Value::Int(512), Value::Other, Value::Int(109), Value::Int(256), sr]);
        let v = Value::Dict(vec![(Value::Str("config".into()), Value::List(config)), (Value::Str("f0".into()), Value::Int(f0))]);
        let mut w = BTreeMap::new();
        w.insert("enc_p.emb_phone.weight".into(), Tensor { shape: vec![192, dim], data: vec![] });
        (v, w)
    }

    #[test]
    fn picks_the_graph_for_each_kind_of_model() {
        let cases = [
            (768, Value::Int(40000), vec![10, 10, 2, 2], "v2-40k"),
            (768, Value::Int(48000), vec![12, 10, 2, 2], "v2-48k"),
            (768, Value::Int(32000), vec![10, 8, 2, 2], "v2-32k"),
            (256, Value::Int(40000), vec![10, 10, 2, 2], "v1-40k"),
            (256, Value::Int(48000), vec![10, 6, 2, 2, 2], "v1-48k"),
            (256, Value::Str("32k".into()), vec![10, 4, 2, 2, 2], "v1-32k"),
        ];
        for (dim, sr, ups, want) in cases {
            let (v, w) = model(dim, sr, &ups, 1);
            assert_eq!(pick(&v, &w).map(|p| p.0).map_err(|e| e), Ok(want));
        }
    }

    #[test]
    fn refuses_models_it_cannot_sing_with() {
        let (v, w) = model(768, Value::Int(40000), &[10, 10, 2, 2], 0);
        assert!(pick(&v, &w).unwrap_err().contains("f0"));
        let (v, w) = model(768, Value::Int(44100), &[10, 10, 2, 2], 1);
        assert!(pick(&v, &w).is_err());
        let (v, w) = model(512, Value::Int(40000), &[10, 10, 2, 2], 1);
        assert!(pick(&v, &w).is_err());
    }

    #[test]
    fn templates_match_their_names() {
        for (name, graph, json) in TEMPLATES {
            let m: Manifest = serde_json::from_str(json).unwrap();
            assert_eq!(format!("{}-{}k", m.t.version, m.t.sr / 1000), name);
            assert_eq!(m.t.upp, m.t.upsample_rates.iter().product::<usize>());
            assert!(graph.len() > 100_000 && m.tensors.len() > 300);
        }
    }

    #[test]
    fn speaker_table_of_another_size_still_packs() {
        let m: Manifest = serde_json::from_str(TEMPLATES[4].2).unwrap();
        let mut w: BTreeMap<String, Tensor> = m
            .tensors
            .iter()
            .map(|e| (e.name.clone(), Tensor { shape: e.shape.clone(), data: vec![0.5; e.shape.iter().product()] }))
            .collect();
        w.insert("emb_g.weight".into(), Tensor { shape: vec![1, 256], data: vec![2.0; 256] });
        let bin = pack(&w, &m).unwrap();
        let e = m.tensors.iter().find(|e| e.name == "emb_g.weight").unwrap();
        let first = f32::from_le_bytes(bin[e.offset..e.offset + 4].try_into().unwrap());
        assert_eq!(first, 2.0);
        w.insert("dec.conv_pre.weight".into(), Tensor { shape: vec![3], data: vec![0.0; 3] });
        assert!(pack(&w, &m).is_err());
    }

    /// BK_RVC = folder with test_40k.pth; writes voice_rust_40k/ there.
    #[test]
    #[ignore]
    fn import_a_real_voice() {
        let d = std::path::PathBuf::from(std::env::var("BK_RVC").expect("BK_RVC"));
        let t0 = std::time::Instant::now();
        let t = import(&d.join("test_40k.pth"), &d.join("voice_rust_40k")).unwrap();
        eprintln!("imported {t:?} in {:?}", t0.elapsed());
    }
}
