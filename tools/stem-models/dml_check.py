"""Compare DirectML vs CPU on the same input, at several graph optimization levels.
usage: python -I dml_check.py <model.onnx>"""
import sys
import numpy as np
import onnxruntime as ort

path = sys.argv[1]
rng = np.random.default_rng(0)
mix = (rng.standard_normal((1, 2, 343980)) * 0.3).astype(np.float32)
spec = (rng.standard_normal((1, 4, 2048, 336)) * 0.05).astype(np.float32)
feeds = {"mix": mix, "spec": spec}

cpu = ort.InferenceSession(path, providers=["CPUExecutionProvider"])
ref = cpu.run(None, feeds)

levels = {
    "disable": ort.GraphOptimizationLevel.ORT_DISABLE_ALL,
    "basic": ort.GraphOptimizationLevel.ORT_ENABLE_BASIC,
    "extended": ort.GraphOptimizationLevel.ORT_ENABLE_EXTENDED,
    "all": ort.GraphOptimizationLevel.ORT_ENABLE_ALL,
}
for name in sys.argv[2:] or levels:
    so = ort.SessionOptions()
    so.graph_optimization_level = levels[name]
    so.enable_mem_pattern = False
    so.execution_mode = ort.ExecutionMode.ORT_SEQUENTIAL
    s = ort.InferenceSession(path, so, providers=["DmlExecutionProvider", "CPUExecutionProvider"])
    out = s.run(None, feeds)
    rel = [float(np.abs(o - r).max() / (np.abs(r).max() + 1e-9)) for o, r in zip(out, ref)]
    print(f"{name:8s} rel max diff spec_out {rel[0]:.2e}  wave_out {rel[1]:.2e}   max |out| {np.abs(out[1]).max():.3g} vs {np.abs(ref[1]).max():.3g}")
