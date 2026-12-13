"""Real-ESRGAN compact models (.pth, BSD-3-Clause, xinntao/Real-ESRGAN v0.2.5.0) -> ONNX.

    python esrgan.py realesr-general-x4v3.pth   esrgan-general-x4.onnx 32
    python esrgan.py realesr-animevideov3.pth   esrgan-anime-x4.onnx   16

The network (SRVGGNetCompact) is written out here so nothing beyond torch is needed.
Input: 1x3xHxW RGB in 0..1, any size. Output: 1x3x(4H)x(4W). Then fp16.py makes the fp16 copy.
"""
import sys
import torch
import torch.nn as nn
import torch.nn.functional as F


class SRVGGNetCompact(nn.Module):
    def __init__(self, num_feat=64, num_conv=16, upscale=4):
        super().__init__()
        self.upscale = upscale
        self.body = nn.ModuleList()
        self.body.append(nn.Conv2d(3, num_feat, 3, 1, 1))
        self.body.append(nn.PReLU(num_parameters=num_feat))
        for _ in range(num_conv):
            self.body.append(nn.Conv2d(num_feat, num_feat, 3, 1, 1))
            self.body.append(nn.PReLU(num_parameters=num_feat))
        self.body.append(nn.Conv2d(num_feat, 3 * upscale * upscale, 3, 1, 1))
        self.upsampler = nn.PixelShuffle(upscale)

    def forward(self, x):
        out = x
        for layer in self.body:
            out = layer(out)
        out = self.upsampler(out)
        return out + F.interpolate(x, scale_factor=self.upscale, mode="nearest")


def main():
    src, dst, convs = sys.argv[1], sys.argv[2], int(sys.argv[3])
    state = torch.load(src, map_location="cpu", weights_only=True)
    state = state.get("params_ema", state.get("params", state))
    net = SRVGGNetCompact(num_conv=convs)
    net.load_state_dict(state, strict=True)
    net.eval()
    x = torch.rand(1, 3, 64, 64)
    torch.onnx.export(
        net, x, dst, opset_version=17, input_names=["input"], output_names=["output"],
        dynamic_axes={"input": {2: "h", 3: "w"}, "output": {2: "h4", 3: "w4"}}, dynamo=False,
    )
    print("saved", dst)


if __name__ == "__main__":
    main()
