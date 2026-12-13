// Runs the Demucs ONNX model with ONNX Runtime, loaded at run time from the downloaded pack:
// the graphics card through DirectML when it works, otherwise the processor.
use super::dsp::{BINS, FRAMES, SEGMENT};
use ort::ep;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::Tensor;
use std::path::Path;
use std::sync::OnceLock;

static ENV: OnceLock<Result<ort::environment::Environment, String>> = OnceLock::new();

/// Loads onnxruntime.dll (and the DirectML.dll next to it) once per run of the app.
fn environment(pack: &Path) -> Result<&'static ort::environment::Environment, String> {
    ENV.get_or_init(|| {
        // onnxruntime.dll looks DirectML.dll up by name: load ours first, or Windows' older copy is used
        let _ = ort::util::preload_dylib(pack.join("DirectML.dll"));
        ort::init_from(pack.join("onnxruntime.dll"))
            .map_err(|e| format!("โหลด ONNX Runtime ไม่ได้: {e}"))?
            .with_name("bosskung-stems")
            .build()
            .map_err(|e| format!("เริ่ม ONNX Runtime ไม่ได้: {e}"))
    })
    .as_ref()
    .map_err(|e| e.clone())
}

/// Opens an ONNX model from the pack folder on the graphics card (DirectML) or the processor.
/// Shared by แยกเสียง and ตัดพื้นหลัง.
pub(crate) fn session(pack: &Path, file: &Path, device: Device) -> Result<Session, String> {
    let env = environment(pack)?;
    let err = |e: ort::Error<_>| e.to_string();
    let mut b = Session::builder(env).map_err(|e| e.to_string())?;
    b = b.with_optimization_level(GraphOptimizationLevel::Level3).map_err(err)?;
    b = match device {
        // DirectML needs these two off (onnxruntime's DirectML notes)
        Device::Gpu => b
            .with_memory_pattern(false)
            .map_err(err)?
            .with_parallel_execution(false)
            .map_err(err)?
            .with_execution_providers([ep::DirectML::default().build().error_on_failure()])
            .map_err(err)?,
        Device::Cpu => {
            let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
            b.with_intra_threads(threads).map_err(err)?
        }
    };
    let name = file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    b.commit_from_file(file).map_err(|e| format!("เปิดโมเดล {name} ไม่ได้: {e}"))
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub enum Device {
    Gpu,
    Cpu,
}

pub struct Engine {
    session: Session,
    pub device: Device,
    pub model: String,
    pub sources: usize,
}

impl Engine {
    pub fn load(pack: &Path, model: &str, device: Device) -> Result<Engine, String> {
        let session = session(pack, &pack.join(format!("{model}.onnx")), device)?;
        let sources = session
            .outputs()
            .first()
            .and_then(|o| o.dtype().tensor_shape().and_then(|s| s.get(1).copied()))
            .unwrap_or(4) as usize;
        Ok(Engine { session, device, model: model.to_string(), sources })
    }

    /// One 7.8 s segment: `mix` [2][SEGMENT] (normalized), `spec` [4][2048][FRAMES]
    /// -> (spectrogram output [S][4][2048][FRAMES], waveform output [S][2][SEGMENT]).
    pub fn run(&mut self, mix: Vec<f32>, spec: Vec<f32>) -> Result<(Vec<f32>, Vec<f32>), String> {
        let mix = Tensor::from_array(([1usize, 2, SEGMENT], mix)).map_err(|e| e.to_string())?;
        let spec = Tensor::from_array(([1usize, 4, BINS - 1, FRAMES], spec)).map_err(|e| e.to_string())?;
        let out = self.session.run(ort::inputs!["mix" => mix, "spec" => spec]).map_err(|e| e.to_string())?;
        let (_, x) = out["spec_out"].try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
        let (_, xt) = out["wave_out"].try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
        Ok((x.to_vec(), xt.to_vec()))
    }
}
