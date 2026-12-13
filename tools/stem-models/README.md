# Models for "แยกเสียง" (published as release models-v1)

How htdemucs.onnx / htdemucs_6s.onnx were made (Python 3.12, CPU only):

    python -m venv venv
    venv\Scripts\pip install torch torchaudio --index-url https://download.pytorch.org/whl/cpu
    venv\Scripts\pip install onnx onnxruntime dora-search einops julius lameenc openunmix pyyaml tqdm soundfile
    git clone --depth 1 https://github.com/sevagh/demucs.onnx        # Demucs with STFT moved out of the model
    venv\Scripts\python -I convert.py demucs.onnx\demucs-for-onnx out htdemucs
    venv\Scripts\python -I convert.py demucs.onnx\demucs-for-onnx out htdemucs_6s
    venv\Scripts\python -I fix_instnorm.py out\htdemucs.onnx fixed\htdemucs.onnx
    venv\Scripts\python -I fix_instnorm.py out\htdemucs_6s.onnx fixed\htdemucs_6s.onnx

fix_instnorm.py works around two DirectML bugs (onnxruntime-directml 1.24.4) that made the
GPU output garbage: InstanceNormalization over ~1M values (GroupNorm(1, C)) and elementwise
ops fed by Split outputs. The rewritten graph computes the same thing.

Checks: dml_check.py (needs `pip install onnxruntime-directml` in a separate venv) compares
DirectML with CPU; reference.py compares the app's output with PyTorch Demucs
(`cargo test --release live_stems -- --ignored`, BK_STEMS / BK_PACK). Measured on an RTX 3050:
45 s of audio in 3.4 s (GPU) / 26 s (CPU), agreement with PyTorch 78-124 dB SDR.

The runtime files come unchanged from NuGet: Microsoft.ML.OnnxRuntime.DirectML 1.24.4
(runtimes/win-x64/native/onnxruntime.dll) and Microsoft.AI.DirectML 1.15.4 (bin/x64-win/DirectML.dll).
Sizes and SHA-256 of all four files are pinned in src-tauri/src/stems/mod.rs.
## ตัดพื้นหลัง (background removal)

models/isnet-general-use.onnx is ISNet general-use (xuebinqin/DIS, Apache-2.0) exactly as
rembg publishes it: https://github.com/danielgatis/rembg/releases/download/v0.0.0/isnet-general-use.onnx
(178,648,008 bytes, SHA-256 60920e99c45464f2ba57bee2ad08c919a52bbf852739e96947fbb4358c0d964a,
pinned in src-tauri/src/bgremove.rs). It runs on DirectML as is: no graph fixes needed.

Input 1x3x1024x1024 (RGB / brightest value - 0.5), output `output_image` 1x1x1024x1024 (already
sigmoid; stretched to 0-255 and scaled back to the picture's size as its alpha).

Checked on an RTX 3050: 0.12 s a picture on DirectML, 1.0 s on CPU, GPU/CPU masks differ by at
most 4e-6 (`cargo test live_bgremove -- --ignored --nocapture`, BK_PACK / BK_IMG).
BiRefNet (MIT) was tried first: its lite ONNX ran out of graphics memory on DirectML (4 GB card)
and took 20 s a picture on CPU. RMBG-1.4 / 2.0 are not used (non-commercial licence).
