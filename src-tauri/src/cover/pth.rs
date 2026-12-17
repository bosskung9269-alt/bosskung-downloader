//! Reads PyTorch `.pth` voice models (RVC) without Python. A `.pth` is a zip holding
//! `data.pkl` (a pickle describing the tensors) and one raw file per tensor storage.
//! The pickle is only interpreted as data: nothing named in it is ever called or run,
//! so a booby-trapped file can't execute code; unknown objects just become `Value::Other`.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

#[derive(Debug, Clone, PartialEq)]
pub struct Tensor {
    pub shape: Vec<usize>,
    pub data: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    None,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    List(Vec<Value>),
    Tuple(Vec<Value>),
    Dict(Vec<(Value, Value)>),
    Tensor(Tensor),
    /// anything else the pickle builds (left uninterpreted)
    Other,
}

impl Value {
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Dict(items) => items.iter().find(|(k, _)| matches!(k, Value::Str(s) if s == key)).map(|(_, v)| v),
            _ => None,
        }
    }
}

/// The whole file: its top-level value, with tensors already read into f32.
pub fn read(path: &Path) -> Result<Value, String> {
    let bad = || "ไฟล์นี้ไม่ใช่โมเดลเสียง RVC (.pth)".to_string();
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|_| bad())?;
    let pkl_name = (0..zip.len())
        .filter_map(|i| zip.by_index(i).ok().map(|f| f.name().to_string()))
        .find(|n| n.ends_with("data.pkl") && n.matches('/').count() == 1)
        .ok_or_else(bad)?;
    let prefix = pkl_name.trim_end_matches("data.pkl").to_string();
    let mut pkl = Vec::new();
    zip.by_name(&pkl_name).map_err(|_| bad())?.read_to_end(&mut pkl).map_err(|e| e.to_string())?;
    let raw = Unpickler::run(&pkl).map_err(|e| format!("{}: {e}", bad()))?;
    let mut storages: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    resolve(raw, &mut |key: &str| -> Result<Vec<u8>, String> {
        if let Some(b) = storages.get(key) {
            return Ok(b.clone());
        }
        let mut b = Vec::new();
        zip.by_name(&format!("{prefix}data/{key}")).map_err(|_| bad())?.read_to_end(&mut b).map_err(|e| e.to_string())?;
        storages.insert(key.to_string(), b.clone());
        Ok(b)
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum DType {
    F16,
    F32,
    BF16,
    F64,
}

/// What the pickle builds before tensors are read.
#[derive(Debug, Clone)]
enum Raw {
    V(Value),
    List(Vec<Raw>),
    Tuple(Vec<Raw>),
    Dict(Vec<(Raw, Raw)>),
    Global(String, String),
    Storage { key: String, dtype: DType },
    Tensor { key: String, dtype: DType, offset: usize, size: Vec<usize>, stride: Vec<usize> },
    Mark,
}

fn resolve(r: Raw, load: &mut dyn FnMut(&str) -> Result<Vec<u8>, String>) -> Result<Value, String> {
    Ok(match r {
        Raw::V(v) => v,
        Raw::List(xs) => Value::List(xs.into_iter().map(|x| resolve(x, load)).collect::<Result<_, _>>()?),
        Raw::Tuple(xs) => Value::Tuple(xs.into_iter().map(|x| resolve(x, load)).collect::<Result<_, _>>()?),
        Raw::Dict(kv) => Value::Dict(kv.into_iter().map(|(k, v)| Ok((resolve(k, load)?, resolve(v, load)?))).collect::<Result<_, String>>()?),
        Raw::Tensor { key, dtype, offset, size, stride } => {
            let bytes = load(&key)?;
            Value::Tensor(gather(&bytes, dtype, offset, &size, &stride)?)
        }
        Raw::Global(..) | Raw::Storage { .. } | Raw::Mark => Value::Other,
    })
}

fn element(b: &[u8], dtype: DType, i: usize) -> Option<f32> {
    Some(match dtype {
        DType::F16 => f16_to_f32(u16::from_le_bytes(b.get(i * 2..i * 2 + 2)?.try_into().ok()?)),
        DType::BF16 => f32::from_bits((u16::from_le_bytes(b.get(i * 2..i * 2 + 2)?.try_into().ok()?) as u32) << 16),
        DType::F32 => f32::from_le_bytes(b.get(i * 4..i * 4 + 4)?.try_into().ok()?),
        DType::F64 => f64::from_le_bytes(b.get(i * 8..i * 8 + 8)?.try_into().ok()?) as f32,
    })
}

fn gather(b: &[u8], dtype: DType, offset: usize, size: &[usize], stride: &[usize]) -> Result<Tensor, String> {
    if size.len() != stride.len() {
        return Err("tensor shape".into());
    }
    let n: usize = size.iter().product();
    let mut data = Vec::with_capacity(n);
    let mut idx = vec![0usize; size.len()];
    for _ in 0..n {
        let at = offset + idx.iter().zip(stride).map(|(i, s)| i * s).sum::<usize>();
        data.push(element(b, dtype, at).ok_or("tensor data is cut short")?);
        for d in (0..idx.len()).rev() {
            idx[d] += 1;
            if idx[d] < size[d] {
                break;
            }
            idx[d] = 0;
        }
    }
    Ok(Tensor { shape: size.to_vec(), data })
}

fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h >> 15) as u32) << 31;
    let exp = ((h >> 10) & 0x1f) as u32;
    let frac = (h & 0x3ff) as u32;
    let bits = match (exp, frac) {
        (0, 0) => sign,
        (0, f) => {
            // subnormal: normalize
            let mut e = 127 - 15 + 1;
            let mut f = f;
            while f & 0x400 == 0 {
                f <<= 1;
                e -= 1;
            }
            sign | ((e as u32) << 23) | ((f & 0x3ff) << 13)
        }
        (0x1f, f) => sign | 0x7f80_0000 | (f << 13),
        (e, f) => sign | ((e + 127 - 15) << 23) | (f << 13),
    };
    f32::from_bits(bits)
}

/// A pickle interpreter for the opcodes torch.save writes. Globals are names only.
struct Unpickler<'a> {
    b: &'a [u8],
    pos: usize,
    stack: Vec<Raw>,
    memo: BTreeMap<u32, Raw>,
}

impl<'a> Unpickler<'a> {
    fn run(b: &'a [u8]) -> Result<Raw, String> {
        let mut u = Unpickler { b, pos: 0, stack: Vec::new(), memo: BTreeMap::new() };
        u.go()
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let s = self.b.get(self.pos..self.pos + n).ok_or("pickle is cut short")?;
        self.pos += n;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn line(&mut self) -> Result<String, String> {
        let start = self.pos;
        while self.b.get(self.pos).ok_or("pickle is cut short")? != &b'\n' {
            self.pos += 1;
        }
        let s = String::from_utf8_lossy(&self.b[start..self.pos]).into_owned();
        self.pos += 1;
        Ok(s)
    }
    fn text(&mut self, n: usize) -> Result<Raw, String> {
        Ok(Raw::V(Value::Str(String::from_utf8_lossy(self.take(n)?).into_owned())))
    }
    fn pop(&mut self) -> Result<Raw, String> {
        self.stack.pop().ok_or_else(|| "pickle stack is empty".into())
    }
    fn top(&mut self) -> Result<&mut Raw, String> {
        self.stack.last_mut().ok_or_else(|| "pickle stack is empty".into())
    }
    fn to_mark(&mut self) -> Result<Vec<Raw>, String> {
        let at = self.stack.iter().rposition(|r| matches!(r, Raw::Mark)).ok_or("pickle mark missing")?;
        let items = self.stack.split_off(at + 1);
        self.stack.pop();
        Ok(items)
    }
    fn push(&mut self, r: Raw) {
        self.stack.push(r);
    }

    fn go(&mut self) -> Result<Raw, String> {
        loop {
            let op = self.u8()?;
            match op {
                0x80 => {
                    self.u8()?; // PROTO
                }
                0x95 => {
                    self.take(8)?; // FRAME
                }
                b'.' => return self.pop(), // STOP
                b'}' => self.push(Raw::Dict(Vec::new())),
                b']' => self.push(Raw::List(Vec::new())),
                b')' => self.push(Raw::Tuple(Vec::new())),
                b'(' => self.push(Raw::Mark),
                b'N' => self.push(Raw::V(Value::None)),
                0x88 => self.push(Raw::V(Value::Bool(true))),
                0x89 => self.push(Raw::V(Value::Bool(false))),
                b'K' => {
                    let v = self.u8()? as i64;
                    self.push(Raw::V(Value::Int(v)))
                }
                b'M' => {
                    let v = self.u16()? as i64;
                    self.push(Raw::V(Value::Int(v)))
                }
                b'J' => {
                    let v = self.u32()? as i32 as i64;
                    self.push(Raw::V(Value::Int(v)))
                }
                0x8a => {
                    // LONG1
                    let n = self.u8()? as usize;
                    let bytes = self.take(n)?;
                    let mut v: i64 = 0;
                    for (i, b) in bytes.iter().enumerate().take(8) {
                        v |= (*b as i64) << (8 * i);
                    }
                    if n > 0 && n < 8 && bytes[n - 1] & 0x80 != 0 {
                        v -= 1i64 << (8 * n);
                    }
                    self.push(Raw::V(Value::Int(v)))
                }
                b'G' => {
                    let v = f64::from_be_bytes(self.take(8)?.try_into().unwrap());
                    self.push(Raw::V(Value::Float(v)))
                }
                b'X' => {
                    let n = self.u32()? as usize;
                    let t = self.text(n)?;
                    self.push(t)
                }
                0x8c => {
                    let n = self.u8()? as usize;
                    let t = self.text(n)?;
                    self.push(t)
                }
                b'U' => {
                    // SHORT_BINSTRING
                    let n = self.u8()? as usize;
                    let t = self.text(n)?;
                    self.push(t)
                }
                b'T' => {
                    let n = self.u32()? as usize;
                    let t = self.text(n)?;
                    self.push(t)
                }
                b'C' => {
                    // SHORT_BINBYTES
                    let n = self.u8()? as usize;
                    self.take(n)?;
                    self.push(Raw::V(Value::Other))
                }
                b'B' => {
                    let n = self.u32()? as usize;
                    self.take(n)?;
                    self.push(Raw::V(Value::Other))
                }
                b'c' => {
                    let module = self.line()?;
                    let name = self.line()?;
                    self.push(Raw::Global(module, name))
                }
                0x93 => {
                    // STACK_GLOBAL
                    let name = self.pop()?;
                    let module = self.pop()?;
                    match (module, name) {
                        (Raw::V(Value::Str(m)), Raw::V(Value::Str(n))) => self.push(Raw::Global(m, n)),
                        _ => return Err("bad global".into()),
                    }
                }
                b'q' => {
                    let i = self.u8()? as u32;
                    let v = self.top()?.clone();
                    self.memo.insert(i, v);
                }
                b'r' => {
                    let i = self.u32()?;
                    let v = self.top()?.clone();
                    self.memo.insert(i, v);
                }
                0x94 => {
                    // MEMOIZE
                    let i = self.memo.len() as u32;
                    let v = self.top()?.clone();
                    self.memo.insert(i, v);
                }
                b'h' => {
                    let i = self.u8()? as u32;
                    let v = self.memo.get(&i).cloned().ok_or("pickle memo missing")?;
                    self.push(v)
                }
                b'j' => {
                    let i = self.u32()?;
                    let v = self.memo.get(&i).cloned().ok_or("pickle memo missing")?;
                    self.push(v)
                }
                b't' => {
                    let items = self.to_mark()?;
                    self.push(Raw::Tuple(items))
                }
                0x85 => {
                    let a = self.pop()?;
                    self.push(Raw::Tuple(vec![a]))
                }
                0x86 => {
                    let b = self.pop()?;
                    let a = self.pop()?;
                    self.push(Raw::Tuple(vec![a, b]))
                }
                0x87 => {
                    let c = self.pop()?;
                    let b = self.pop()?;
                    let a = self.pop()?;
                    self.push(Raw::Tuple(vec![a, b, c]))
                }
                b'a' => {
                    let v = self.pop()?;
                    if let Raw::List(l) = self.top()? {
                        l.push(v)
                    }
                }
                b'e' => {
                    let items = self.to_mark()?;
                    if let Raw::List(l) = self.top()? {
                        l.extend(items)
                    }
                }
                b's' => {
                    let v = self.pop()?;
                    let k = self.pop()?;
                    if let Raw::Dict(d) = self.top()? {
                        d.push((k, v))
                    }
                }
                b'u' => {
                    let items = self.to_mark()?;
                    if let Raw::Dict(d) = self.top()? {
                        let mut it = items.into_iter();
                        while let (Some(k), Some(v)) = (it.next(), it.next()) {
                            d.push((k, v));
                        }
                    }
                }
                b'b' => {
                    self.pop()?; // BUILD: state of an object we don't model
                }
                b'0' => {
                    self.pop()?;
                }
                b'1' => {
                    self.to_mark()?;
                }
                b'2' => {
                    let v = self.top()?.clone();
                    self.push(v)
                }
                b'Q' => {
                    // BINPERSID: ('storage', <storage class>, key, location, numel)
                    let pid = self.pop()?;
                    let r = match pid {
                        Raw::Tuple(t) if t.len() >= 3 => {
                            let dtype = match &t[1] {
                                Raw::Global(_, n) => storage_dtype(n),
                                _ => None,
                            };
                            match (dtype, &t[2]) {
                                (Some(dtype), Raw::V(Value::Str(key))) => Raw::Storage { key: key.clone(), dtype },
                                _ => return Err("tensor storage type not supported".into()),
                            }
                        }
                        _ => return Err("bad storage".into()),
                    };
                    self.push(r)
                }
                b'R' | 0x81 => {
                    // REDUCE / NEWOBJ: only two callables are understood, nothing is called
                    let args = self.pop()?;
                    let f = self.pop()?;
                    let r = match (f, args) {
                        (Raw::Global(m, n), Raw::Tuple(a)) if m == "torch._utils" && n == "_rebuild_tensor_v2" => rebuild(a)?,
                        (Raw::Global(m, n), _) if m == "collections" && n == "OrderedDict" => Raw::Dict(Vec::new()),
                        _ => Raw::V(Value::Other),
                    };
                    self.push(r)
                }
                other => return Err(format!("unsupported pickle opcode 0x{other:02x}")),
            }
        }
    }
}

fn storage_dtype(name: &str) -> Option<DType> {
    match name {
        "HalfStorage" => Some(DType::F16),
        "FloatStorage" => Some(DType::F32),
        "BFloat16Storage" => Some(DType::BF16),
        "DoubleStorage" => Some(DType::F64),
        _ => None,
    }
}

fn ints(r: &Raw) -> Result<Vec<usize>, String> {
    match r {
        Raw::Tuple(xs) => xs.iter().map(|x| match x {
            Raw::V(Value::Int(i)) if *i >= 0 => Ok(*i as usize),
            _ => Err("bad tensor size".to_string()),
        }).collect(),
        _ => Err("bad tensor size".into()),
    }
}

fn rebuild(a: Vec<Raw>) -> Result<Raw, String> {
    // _rebuild_tensor_v2(storage, storage_offset, size, stride, requires_grad, backward_hooks)
    match (a.first(), a.get(1)) {
        (Some(Raw::Storage { key, dtype }), Some(Raw::V(Value::Int(off)))) => Ok(Raw::Tensor {
            key: key.clone(),
            dtype: *dtype,
            offset: *off as usize,
            size: ints(a.get(2).ok_or("bad tensor")?)?,
            stride: ints(a.get(3).ok_or("bad tensor")?)?,
        }),
        _ => Err("bad tensor".into()),
    }
}

/// RVC trains some layers with weight norm: `x.weight_g` and `x.weight_v` become
/// `x.weight = g * v / |v|` (norm over everything but the first axis).
pub fn fold_weight_norm(w: &mut BTreeMap<String, Tensor>) -> Result<(), String> {
    let gs: Vec<String> = w.keys().filter(|k| k.ends_with(".weight_g")).cloned().collect();
    for gk in gs {
        let base = gk.trim_end_matches("_g").to_string();
        let g = w.remove(&gk).unwrap();
        let v = w.remove(&format!("{base}_v")).ok_or_else(|| format!("{base}_v หายไป"))?;
        let rows = *v.shape.first().ok_or("bad weight norm")?;
        if rows == 0 || g.data.len() != rows || v.data.len() % rows != 0 {
            return Err(format!("{base}: ขนาดไม่ตรงกัน"));
        }
        let per = v.data.len() / rows;
        let mut data = Vec::with_capacity(v.data.len());
        for r in 0..rows {
            let row = &v.data[r * per..(r + 1) * per];
            let norm = row.iter().map(|x| (*x as f64) * (*x as f64)).sum::<f64>().sqrt();
            let k = if norm > 0.0 { g.data[r] as f64 / norm } else { 0.0 };
            data.extend(row.iter().map(|x| (*x as f64 * k) as f32));
        }
        w.insert(base, Tensor { shape: v.shape, data });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Value {
        read(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tiny.pth")).unwrap()
    }

    fn weights(v: &Value) -> BTreeMap<String, Tensor> {
        match v.get("weight") {
            Some(Value::Dict(items)) => items
                .iter()
                .map(|(k, t)| match (k, t) {
                    (Value::Str(k), Value::Tensor(t)) => (k.clone(), t.clone()),
                    other => panic!("not a tensor: {other:?}"),
                })
                .collect(),
            other => panic!("no weight dict: {other:?}"),
        }
    }

    fn t(shape: &[usize], data: &[f32]) -> Tensor {
        Tensor { shape: shape.to_vec(), data: data.to_vec() }
    }

    #[test]
    fn reads_half_float_and_bfloat_tensors() {
        let w = weights(&fixture());
        assert_eq!(w["a.weight"], t(&[2, 3], &[1.0, -2.0, 0.5, 3.0, 4.0, -0.25]));
        assert_eq!(w["e.bf"], t(&[2], &[1.5, -0.75]));
    }

    #[test]
    fn follows_strides_and_storage_offsets() {
        let w = weights(&fixture());
        // arange(12).reshape(3,4).t()
        assert_eq!(w["c.t"], t(&[4, 3], &[0.0, 4.0, 8.0, 1.0, 5.0, 9.0, 2.0, 6.0, 10.0, 3.0, 7.0, 11.0]));
        assert_eq!(w["d.view"], t(&[3], &[4.0, 5.0, 6.0]));
    }

    #[test]
    fn reads_the_model_settings() {
        let v = fixture();
        assert_eq!(v.get("sr"), Some(&Value::Str("40k".into())));
        assert_eq!(v.get("f0"), Some(&Value::Int(1)));
        assert_eq!(v.get("version"), Some(&Value::Str("v2".into())));
        let ups = Value::List(vec![Value::Int(10), Value::Int(10), Value::Int(2), Value::Int(2)]);
        assert_eq!(
            v.get("config"),
            Some(&Value::List(vec![Value::Int(1025), Value::Int(32), Value::Int(192), ups, Value::Str("1".into()), Value::Float(0.0), Value::Int(40000)]))
        );
    }

    #[test]
    fn folds_weight_norm() {
        let mut w = weights(&fixture());
        fold_weight_norm(&mut w).unwrap();
        assert!(!w.contains_key("b.weight_g") && !w.contains_key("b.weight_v"));
        let b = &w["b.weight"];
        assert_eq!(b.shape, vec![2, 1, 2]);
        for (got, want) in b.data.iter().zip([1.2f32, 1.6, 0.0, 3.0]) {
            assert!((got - want).abs() < 1e-6, "{:?}", b.data);
        }
    }

    #[test]
    fn a_file_that_is_not_a_model_is_refused() {
        let dir = std::env::temp_dir().join(format!("bk-pth-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("song.pth");
        std::fs::write(&f, b"ID3 not a zip at all").unwrap();
        assert!(read(&f).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
