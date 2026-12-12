"""Export Demucs v4 (htdemucs / htdemucs_6s) to ONNX with the STFT/iSTFT left outside the model,
then check the ONNX file against PyTorch on the same input.
usage: python -I convert.py <demucs-for-onnx dir> <out dir> <model name>"""
import sys
import time
from pathlib import Path

repo, out_dir, name = Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3]
sys.path.insert(0, str(repo))
sys.path.insert(0, str(Path(__file__).parent / "stubs"))

import numpy as np
import torch
from torch.nn import functional as F
from demucs.pretrained import get_model
from demucs.htdemucs import HTDemucs, standalone_spec, standalone_magnitude

torch.manual_seed(0)
# the fused attention kernel has no ONNX form; the plain path computes the same thing
torch.backends.mha.set_fastpath_enabled(False)
model = get_model(name)
core = model if isinstance(model, HTDemucs) else model.models[0]
assert isinstance(core, HTDemucs), type(core)
core.eval()
print("sources:", core.sources, "segment:", float(core.segment), "rate:", core.samplerate)

seg = int(core.segment * core.samplerate)
mix = torch.randn(1, 2, seg) * 0.1
spec = standalone_magnitude(standalone_spec(mix))
print("inputs:", tuple(mix.shape), tuple(spec.shape))

out_dir.mkdir(parents=True, exist_ok=True)
path = out_dir / f"{name}.onnx"
t = time.time()
with torch.no_grad():
    torch.onnx.export(
        core, (mix, spec), str(path),
        export_params=True, opset_version=17, do_constant_folding=True,
        input_names=["mix", "spec"], output_names=["spec_out", "wave_out"],
        dynamo=False,
    )
print(f"exported {path} ({path.stat().st_size / 1e6:.1f} MB) in {time.time() - t:.0f}s")

import onnxruntime as ort
with torch.no_grad():
    ref_x, ref_xt = core(mix, spec)
sess = ort.InferenceSession(str(path), providers=["CPUExecutionProvider"])
print("onnx inputs:", [(i.name, i.shape) for i in sess.get_inputs()])
print("onnx outputs:", [(o.name, o.shape) for o in sess.get_outputs()])
ox, oxt = sess.run(None, {"mix": mix.numpy(), "spec": spec.numpy()})
dx = np.abs(ox - ref_x.numpy()).max() / (np.abs(ref_x.numpy()).max() + 1e-9)
dxt = np.abs(oxt - ref_xt.numpy()).max() / (np.abs(ref_xt.numpy()).max() + 1e-9)
print(f"relative max diff  spec: {dx:.2e}  wave: {dxt:.2e}")
assert dx < 1e-3 and dxt < 1e-3, "ONNX output differs from PyTorch"
print("OK")
