# stand-in: diffq is only used by the quantized Demucs models (not htdemucs / htdemucs_6s)
class DiffQuantizer: pass
class UniformQuantizer: pass
def restore_quantized_state(*a, **k):
    raise RuntimeError('quantized models are not supported here')
