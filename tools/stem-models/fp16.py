import sys, onnx
from onnxconverter_common import float16
m = onnx.load(sys.argv[1])
m16 = float16.convert_float_to_float16(m, keep_io_types=True)
onnx.save(m16, sys.argv[2])
