"""Reference separation with the original PyTorch Demucs (apply_model: split, overlap 0.25, no shifts),
then compare with the Rust/ONNX output folder.
usage: python -I reference.py <demucs-for-onnx dir> <model> <clip.wav> <ref out dir> [<rust out dir>]"""
import sys
from pathlib import Path

repo, name, clip, ref_dir = Path(sys.argv[1]), sys.argv[2], Path(sys.argv[3]), Path(sys.argv[4])
rust_dir = Path(sys.argv[5]) if len(sys.argv) > 5 else None
sys.path.insert(0, str(repo))
sys.path.insert(0, str(Path(__file__).parent / "stubs"))

import numpy as np
import soundfile as sf
import torch
from demucs.pretrained import get_model
from demucs.apply import apply_model

torch.backends.mha.set_fastpath_enabled(False)
model = get_model(name)
model.eval()
wav, sr = sf.read(str(clip), dtype="float32", always_2d=True)
assert sr == 44100, sr
mix = torch.from_numpy(wav.T.copy())
ref = mix.mean(0)
m, s = ref.mean(), ref.std()
with torch.no_grad():
    out = apply_model(model, ((mix - m) / s)[None], shifts=0, split=True, overlap=0.25, progress=False)[0]
out = out * s + m
ref_dir.mkdir(parents=True, exist_ok=True)
for i, src in enumerate(model.sources):
    sf.write(str(ref_dir / f"{src}.wav"), out[i].numpy().T, 44100, subtype="FLOAT")
print("reference written:", model.sources)

if rust_dir:
    def sdr(ref, est):
        n = min(len(ref), len(est))
        ref, est = ref[:n], est[:n]
        return 10 * np.log10((ref ** 2).sum() / (((ref - est) ** 2).sum() + 1e-12) + 1e-12)
    for i, src in enumerate(model.sources):
        r = out[i].numpy().T
        e, _ = sf.read(str(rust_dir / f"{src}.wav"), dtype="float32", always_2d=True)
        print(f"{src:7s}  rust vs pytorch agreement (SDR): {sdr(r, e):6.1f} dB   len {len(e)} / {len(r)}")
