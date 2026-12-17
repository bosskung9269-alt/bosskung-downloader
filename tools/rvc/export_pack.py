"""Builds the AI Cover model files from RVC's official release (MIT).
Run once by the developer (needs PyTorch + onnx + onnxruntime + transformers + RVC's code):

  python export_pack.py <RVC repo> <hubert_base.pt> <rmvpe.pt> <out dir>

out/contentvec.onnx   16 kHz mono [1,N] -> v2 [1,T,768] (layer 12), v1 [1,T,256] (layer 9 -> final_proj), T = 50/s
out/rmvpe.onnx        16 kHz mono [1,N], N = 160*(32k-1) -> pitch salience [1,N/160+1,360] (100 frames/s)
out/rvc-<v>-<sr>.onnx weightless voice graph (weights come from voice.bin next to it)
out/rvc-<v>-<sr>.json chunk length, sample rate, and where each weight sits in voice.bin
"""
import json, os, pickle, sys, types
import numpy as np
import torch
import onnx
import onnxruntime as ort

RVC, HUBERT, RMVPE, OUT = sys.argv[1:5]
sys.path.insert(0, RVC)
os.makedirs(OUT, exist_ok=True)
from infer.module import models  # noqa: E402
from infer.rmvpe import E2E, MelSpectrogram  # noqa: E402

CHUNK = 600  # generator frames per run (100 per second)


def check(path, feeds, ref, what, tol):
    s = ort.InferenceSession(path, providers=["CPUExecutionProvider"])
    got = s.run(None, feeds)
    for g, r in zip(got, ref):
        d = float(np.abs(g - r).max())
        print(f"  {what}: {g.shape} max|diff| {d:.2e}")
        assert d < tol, what


# ---------- ContentVec (fairseq checkpoint, read without fairseq) ----------
def contentvec():
    from transformers import HubertConfig, HubertModel

    class Stub:
        def __init__(self, *a, **k): pass
        def __setstate__(self, s): pass

    class U(pickle.Unpickler):
        def find_class(self, m, n):
            return super().find_class(m, n) if m.startswith("torch") or m == "collections" else Stub

    pm = types.ModuleType("pm"); pm.Unpickler = U; pm.load = pickle.load
    sd = torch.load(HUBERT, map_location="cpu", pickle_module=pm, weights_only=False)["model"]
    m = HubertModel(HubertConfig(feat_extract_norm="group", do_stable_layer_norm=False, conv_bias=False)).eval()
    m.final_proj = torch.nn.Linear(768, 256)
    new = {}
    for k, v in sd.items():
        p = k.split(".")
        if k.startswith("feature_extractor.conv_layers."):
            new[f"feature_extractor.conv_layers.{p[2]}." + ("conv." if p[3] == "0" else "layer_norm.") + p[-1]] = v
        elif k.startswith("encoder.layers."):
            r = k.replace("self_attn.", "attention.").replace("self_attn_layer_norm", "layer_norm")
            new[r.replace("fc1", "feed_forward.intermediate_dense").replace("fc2", "feed_forward.output_dense")] = v
        elif k == "encoder.pos_conv.0.bias":
            new["encoder.pos_conv_embed.conv.bias"] = v
        elif k == "encoder.pos_conv.0.weight_g":
            new["encoder.pos_conv_embed.conv.parametrizations.weight.original0"] = v
        elif k == "encoder.pos_conv.0.weight_v":
            new["encoder.pos_conv_embed.conv.parametrizations.weight.original1"] = v
        elif k.startswith("encoder.layer_norm."):
            new[k] = v
        elif k.startswith("layer_norm."):
            new["feature_projection.layer_norm." + p[-1]] = v
        elif k.startswith("post_extract_proj."):
            new["feature_projection.projection." + p[-1]] = v
        elif k.startswith("final_proj."):
            new[k] = v
    missing, unexpected = m.load_state_dict(new, strict=False)
    assert not [x for x in missing if "masked_spec_embed" not in x] and not unexpected, (missing, unexpected)

    class W(torch.nn.Module):
        def __init__(self, m):
            super().__init__(); self.m = m
        def forward(self, wav):
            h = self.m(wav, output_hidden_states=True).hidden_states
            return h[12], self.m.final_proj(h[9])

    w = W(m).eval()
    path = os.path.join(OUT, "contentvec.onnx")
    torch.onnx.export(w, (torch.randn(1, 48000),), path, input_names=["wav"], output_names=["v2", "v1"], opset_version=17,
                      dynamo=False, dynamic_axes={"wav": {1: "N"}, "v2": {1: "T"}, "v1": {1: "T"}})
    x = np.random.default_rng(0).standard_normal((1, 16000 * 5 + 77)).astype(np.float32)
    with torch.no_grad():
        ref = [t.numpy() for t in w(torch.from_numpy(x))]
    check(path, {"wav": x}, ref, "contentvec", 2e-3)


# ---------- RMVPE with its mel spectrogram inside the graph ----------
def rmvpe():
    net = E2E(4, 1, (2, 2))
    net.load_state_dict(torch.load(RMVPE, map_location="cpu"))
    net.eval()
    melx = MelSpectrogram(False, 128, 16000, 1024, 160, None, 30, 8000)

    class W(torch.nn.Module):
        """STFT as a convolution (runs on DirectML), then RVC's mel + log, then the network."""
        def __init__(self):
            super().__init__()
            n = 1024
            win = torch.hann_window(n, periodic=True)
            k = torch.arange(513)[:, None] * torch.arange(n)[None] * (2 * np.pi / n)
            self.register_buffer("cos", (torch.cos(k) * win)[:, None, :].float())
            self.register_buffer("sin", (-torch.sin(k) * win)[:, None, :].float())
            self.register_buffer("mel", melx.mel_basis.float())
            self.net = net
        def forward(self, wav):
            x = torch.nn.functional.pad(wav[:, None, :], (512, 512), mode="reflect")
            re = torch.nn.functional.conv1d(x, self.cos, stride=160)
            im = torch.nn.functional.conv1d(x, self.sin, stride=160)
            mag = torch.sqrt(re * re + im * im)
            mel = torch.log(torch.clamp(torch.matmul(self.mel, mag), min=1e-5))
            return self.net(mel)

    w = W().eval()
    n = 160 * (32 * 4 - 1)  # frames = N/160+1 must be a multiple of 32
    path = os.path.join(OUT, "rmvpe.onnx")
    torch.onnx.export(w, (torch.randn(1, n),), path, input_names=["wav"], output_names=["salience"], opset_version=17,
                      dynamo=False, dynamic_axes={"wav": {1: "N"}, "salience": {1: "T"}})
    x = (np.random.default_rng(1).standard_normal((1, 160 * (32 * 9 - 1))) * 0.1).astype(np.float32)
    with torch.no_grad():
        mel_ref = melx(torch.from_numpy(x), center=True)
        ref = net(mel_ref).numpy()
        mine = w(torch.from_numpy(x)).numpy()
    print("  rmvpe: conv-STFT vs RVC's mel path, max|diff|", float(np.abs(mine - ref).max()))
    assert np.abs(mine - ref).max() < 1e-3
    check(path, {"wav": x}, [ref], "rmvpe", 1e-3)


# ---------- the voice graphs (one per RVC architecture), weights left out ----------
def sine_forward(self, f0, upp):
    with torch.no_grad():
        f0 = f0[:, None].transpose(1, 2)
        sine = self._f02sine(f0, upp) * self.sine_amp
        uv = self._f02uv(f0)
        uv = torch.nn.functional.interpolate(uv.transpose(2, 1), scale_factor=float(upp), mode="nearest").transpose(2, 1)
        amp = uv * self.noise_std + (1 - uv) * self.sine_amp / 3
        sine = sine * uv + amp * self._noise
    return sine, uv, None


def f02sine(self, f0, upp):  # harmonic_num = 0: RVC's random start phase is always 0
    rad = f0 / self.sampling_rate * torch.arange(1, upp + 1, device=f0.device)
    rad2 = torch.fmod(rad[..., -1:].float() + 0.5, 1.0) - 0.5
    rad_acc = rad2.cumsum(dim=1).fmod(1.0).to(f0)
    rad += torch.nn.functional.pad(rad_acc, (0, 0, 1, -1))
    rad = rad.reshape(f0.shape[0], -1, 1)
    return torch.sin(2 * np.pi * rad)


models.SineGen.forward = sine_forward
models.SineGen._f02sine = f02sine


def voice(version, tag):
    cfg_file = {("v1", "32k"): "v1/32k.json", ("v1", "40k"): "v1/40k.json", ("v1", "48k"): "v1/48k.json",
                ("v2", "32k"): "v2/32k.json", ("v2", "40k"): "v1/40k.json", ("v2", "48k"): "v2/48k.json"}[(version, tag)]
    c = json.load(open(os.path.join(RVC, "configs", cfg_file)))
    m, d = c["model"], c["data"]
    config = [d["filter_length"] // 2 + 1, 32, m["inter_channels"], m["hidden_channels"], m["filter_channels"],
              m["n_heads"], m["n_layers"], m["kernel_size"], m["p_dropout"], m["resblock"], m["resblock_kernel_sizes"],
              m["resblock_dilation_sizes"], m["upsample_rates"], m["upsample_initial_channel"], m["upsample_kernel_sizes"],
              m["spk_embed_dim"], m["gin_channels"], d["sampling_rate"]]
    cls = models.SynthesizerTrnMs768NSFsid if version == "v2" else models.SynthesizerTrnMs256NSFsid
    dim = 768 if version == "v2" else 256
    torch.manual_seed(0)
    net = cls(*config, is_half=False)
    del net.enc_q
    # weights as a trained .pth has them (weight norm still applied), to know which names fold
    names = set(net.state_dict().keys())
    net.eval()
    net.remove_weight_norm()
    # every weight distinct: the exporter merges initializers with equal values (fresh ones, zeros),
    # which would make two names share one slot in voice.bin
    with torch.no_grad():
        for p_ in net.parameters():
            p_.copy_(torch.randn_like(p_) * 0.02)
    expect = {k for k in names if not k.endswith((".weight_g", ".weight_v"))} | {k[: -len("_g")] for k in names if k.endswith(".weight_g")}

    class Wrap(torch.nn.Module):
        def __init__(self, n):
            super().__init__(); self.n = n
        def forward(self, phone, phone_lengths, pitch, pitchf, sid, rnd, noise):
            n = self.n
            n.dec.m_source.l_sin_gen._noise = noise
            g = n.emb_g(sid).unsqueeze(-1)
            m_p, logs_p, x_mask = n.enc_p(phone, pitch, phone_lengths)
            z_p = (m_p + torch.exp(logs_p) * rnd * 0.66666) * x_mask
            z = n.flow(z_p, x_mask, g=g, reverse=True)
            return n.dec(z * x_mask, pitchf, g=g)

    w = Wrap(net).eval()
    upp = int(np.prod(m["upsample_rates"]))
    rng = np.random.default_rng(2)
    T = CHUNK
    f0 = (220 * 2 ** (np.sin(np.linspace(0, 6, T)) / 3)).astype(np.float32)
    args = (torch.from_numpy(rng.standard_normal((1, T, dim)).astype(np.float32)), torch.tensor([T - 37]),
            torch.from_numpy(rng.integers(1, 256, (1, T))), torch.from_numpy(f0[None]), torch.tensor([0]),
            torch.from_numpy(rng.standard_normal((1, 192, T)).astype(np.float32)),
            torch.from_numpy(rng.standard_normal((1, T * upp, 1)).astype(np.float32)))
    feeds = dict(zip(["phone", "phone_lengths", "pitch", "pitchf", "sid", "rnd", "noise"], [a.numpy() for a in args]))
    with torch.no_grad():
        ref = w(*args).numpy()
    full = os.path.join(OUT, f"_full-{version}-{tag}.onnx")
    torch.onnx.export(w, args, full, input_names=list(feeds), output_names=["audio"], opset_version=17,
                      do_constant_folding=False, dynamo=False)
    check(full, feeds, [ref], f"voice {version} {tag}", 1e-3)

    mdl = onnx.load(full)
    for i in mdl.graph.initializer:
        assert i.name.startswith("n."), i.name
    ren = {i.name: i.name[2:] for i in mdl.graph.initializer}
    for i in mdl.graph.initializer:
        i.name = ren[i.name]
    for node in mdl.graph.node:
        for j, x in enumerate(node.input):
            if x in ren:
                node.input[j] = ren[x]
    folded = {k[: -len("_g")] for k in names if k.endswith(".weight_g")}
    got = {i.name for i in mdl.graph.initializer}
    assert got == expect, ("weights missing from the graph", sorted(expect - got)[:10], sorted(got - expect)[:10])
    manifest, offset = [], 0
    for i in mdl.graph.initializer:
        assert i.name in names or i.name in folded, i.name
        assert i.data_type == onnx.TensorProto.FLOAT, i.name
        dims = list(i.dims)
        n = int(np.prod(dims)) * 4
        i.ClearField("raw_data"); i.ClearField("float_data")
        i.data_location = onnx.TensorProto.EXTERNAL
        del i.external_data[:]
        for k, v in (("location", "voice.bin"), ("offset", str(offset)), ("length", str(n))):
            e = i.external_data.add(); e.key, e.value = k, v
        manifest.append({"name": i.name, "shape": dims, "offset": offset})
        offset += (n + 63) // 64 * 64
    mdl.graph.ClearField("value_info")
    onnx.save(mdl, os.path.join(OUT, f"rvc-{version}-{tag}.onnx"))
    json.dump({"version": version, "sr": d["sampling_rate"], "chunk": CHUNK, "upp": upp, "dim": dim,
               "upsample_rates": m["upsample_rates"], "size": offset, "tensors": manifest},
              open(os.path.join(OUT, f"rvc-{version}-{tag}.json"), "w"), separators=(",", ":"))
    os.remove(full)
    print(f"  rvc-{version}-{tag}: {len(manifest)} tensors, voice.bin {offset / 1e6:.1f} MB")


if __name__ == "__main__":
    what = sys.argv[5:] or ["contentvec", "rmvpe", "voices"]
    if "contentvec" in what: contentvec()
    if "rmvpe" in what: rmvpe()
    if "voices" in what:
        for v in ("v1", "v2"):
            for t in ("32k", "40k", "48k"):
                voice(v, t)


def half_weights(src, dst):
    """Same graph, big weights stored as fp16 and cast back to fp32 on load: half the download,
    the math stays fp32 (only the weights are rounded)."""
    from onnx import helper, numpy_helper
    m = onnx.load(src)
    g = m.graph
    keep, casts = [], []
    for i in g.initializer:
        if i.data_type == onnx.TensorProto.FLOAT and int(np.prod(i.dims)) >= 1024:
            a = numpy_helper.to_array(i).astype(np.float16)
            keep.append(numpy_helper.from_array(a, i.name + "__h"))
            casts.append(helper.make_node("Cast", [i.name + "__h"], [i.name], to=onnx.TensorProto.FLOAT))
        else:
            keep.append(i)
    del g.initializer[:]
    g.initializer.extend(keep)
    nodes = casts + list(g.node)
    del g.node[:]
    g.node.extend(nodes)
    onnx.save(m, dst)


if __name__ == "__main__" and "half" in sys.argv[5:]:
    for n in ("contentvec", "rmvpe"):
        src = os.path.join(OUT, f"{n}.onnx")
        dst = os.path.join(OUT, f"{n}-h.onnx")
        half_weights(src, dst)
        x = (np.random.default_rng(3).standard_normal((1, 160 * (32 * 20 - 1))) * 0.1).astype(np.float32)
        a = ort.InferenceSession(src, providers=["CPUExecutionProvider"]).run(None, {"wav": x})[0]
        b = ort.InferenceSession(dst, providers=["CPUExecutionProvider"]).run(None, {"wav": x})[0]
        rel = float(np.abs(a - b).max() / np.abs(a).max())
        extra = f", same pitch bin {np.mean(a[0].argmax(-1) == b[0].argmax(-1)):.1%}" if n == "rmvpe" else ""
        print(f"  {n}: {os.path.getsize(src) / 1e6:.0f} MB -> {os.path.getsize(dst) / 1e6:.0f} MB, max diff {rel:.2e} of range{extra}")
        os.replace(dst, src)
