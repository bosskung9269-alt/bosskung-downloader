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

models/birefnet-lite-fp16.onnx is BiRefNet general with the Swin-tiny backbone (ZhengPeng7/BiRefNet,
MIT), the official export BiRefNet-general-bb_swin_v1_tiny-epoch_232.onnx from the repository's v1
release, converted to float16 with inputs / outputs kept float32:

    pip install onnx onnxconverter-common
    python -I fp16.py BiRefNet-general-bb_swin_v1_tiny-epoch_232.onnx birefnet-lite-fp16.onnx
    # fp16.py: float16.convert_float_to_float16(onnx.load(src), keep_io_types=True), then onnx.save

(114,538,787 bytes, SHA-256 311cfd8088ee71224ba0687b00dfad1ed28fc05aae0ce64e87965cc3d4b29d6a, pinned in
src-tauri/src/bgremove.rs.) The float32 export runs out of memory on a 4 GB card under DirectML;
float16 fits. Input 1x3x1024x1024 RGB with ImageNet mean/std, output `output_image` = logits.

The app then drops mask pieces smaller than 2% of the biggest (specks, corner watermarks) and
recolours the soft edge pixels with blur-fusion foreground estimation (Forte & Pitié 2021), so the old
background does not show through hair.

Checked on an RTX 3050 with a 1333x2000 portrait: 5.2 s on DirectML, 18.5 s on CPU, fp16 GPU vs CPU
mean mask difference 5e-5; clean-up 1.0 s (`cargo test --release live_bgremove -- --ignored
--nocapture`, BK_PACK / BK_IMG). ISNet general-use (Apache-2.0) was used first: 0.1 s a picture but
it left halos around hair and kept watermarks. RMBG-1.4 / 2.0 are not used (non-commercial licence).

## ขยายรูป (picture enlarging)

Real-ESRGAN compact models (SRVGGNetCompact, BSD-3-Clause), from the official release
https://github.com/xinntao/Real-ESRGAN/releases/tag/v0.2.5.0:

| app file | from | convs | fp16 size |
|---|---|---|---|
| `esrgan-general-x4.onnx` (รูปถ่าย) | `realesr-general-x4v3.pth` | 32 | 2,444,914 |
| `esrgan-anime-x4.onnx` (การ์ตูน) | `realesr-animevideov3.pth` | 16 | 1,253,073 |

```
python esrgan.py realesr-general-x4v3.pth esrgan-general-x4-fp32.onnx 32
python fp16.py esrgan-general-x4-fp32.onnx esrgan-general-x4.onnx
```

`esrgan.py` writes the network out itself (only torch needed); input 1×3×H×W RGB 0..1, output 4×.
The app feeds fixed 288×288 tiles (256 kept + 16 overlap each side) so DirectML compiles once.
Checked against the PyTorch model on a 266×400 photo: DirectML fp16 max diff 0.013 (mean 0.0003),
CPU fp16 0.0035; RTX 3050: 0.12 s (GPU) vs 2.5 s (CPU). In the app (tiles, 400×600 → 1600×2400):
0.6 s GPU, 10 s CPU, GPU vs CPU max 3/255. Tile corners show no seam.

## ลบสิ่งของ (object / watermark removal)

big-lama (advimman/lama, Apache-2.0) from the ONNX export
https://huggingface.co/Carve/LaMa-ONNX/resolve/main/lama_fp32.onnx (opset 17, fixed 1×3×512×512 image in
0..1 with the hole blanked + 1×1×512×512 mask, 1 = fill; output 0..255).

DirectML rejects its 144 `MatMul(A[n,n], B[b,c,h,w,1])` nodes (2-D × 5-D broadcast, "parameter is
incorrect"); `lama_dml.py` rewrites each as `Unsqueeze(MatMul(Squeeze(B,-1), Transpose(A)), -1)`:

```
python lama_dml.py lama_fp32.onnx lama-inpaint.onnx      # 208,056,461 bytes
```

Same output as the original (CPU max 0.0005, DirectML max 0.006 on 0..255). RTX 3050: 0.3 s per
512 piece after the first run (DirectML compiles once, ~1-2 s), CPU ~3 s. Float16 is not usable:
activations overflow and the fill turns to noise. The app cuts each painted spot out at about twice
its size, fills it at 512 and pastes back only the painted part (soft edge), so the rest of the
picture is untouched.

## ซับอัตโนมัติ (Thai speech to subtitles)

Engine: whisper.cpp v1.9.6 `whisper-cli`, built by `tools/whisper/build.ps1` with Vulkan (any GPU
vendor), ggml and the C runtime linked in, OpenMP off: one 44.8 MB exe whose only outside need is
the driver's `vulkan-1.dll`. Uploaded to models-v1 as `whisper-cli-vk.exe`.

Model: biodatlab/whisper-th-large-v3-combined (Apache-2.0), converted and quantized:

```
git clone --depth 1 https://github.com/openai/whisper            # mel filters for the script
python -I whisper.cpp/models/convert-h5-to-ggml.py <hf model folder> whisper <out>   # f16, 3.1 GB
whisper-quantize <out>/ggml-model.bin ggml-th-large-v3-q5_0.bin q5_0                # 1,081,140,203 bytes
```

The result is byte-identical to the q5_0 file other people published from the same model, so the
conversion is reproducible.

How the app runs it: `-l th -bs 1 -dtw large.v3 -nfa -ojf`. Greedy gave the same text as beam 5 on
test clips. DTW times every token to the moment it is spoken: matches the real pauses to 0.02 s,
where plain token timestamps were 2.7 s off; it needs flash attention off. Whisper writes at most 224
tokens per 30 s window and Thai is about one token per letter, so a busy window overflows and
Whisper skips ahead (a 57 s test lost 27 s). The app cuts the sound into pieces of at most 10 s at
the quietest 100 ms, skips silent pieces, and passes all pieces to one whisper-cli run (the model
loads once). RTX 3050: 57 s of speech in 17 s; the processor alone is about 3–5× slower than real time.
