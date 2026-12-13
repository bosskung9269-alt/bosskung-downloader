# A[n,n] @ B[...,n,1]  ==  Unsqueeze( Squeeze(B,-1) @ A^T , -1 )   (DirectML can't broadcast 2-D @ 5-D)
import sys, onnx
from onnx import helper, shape_inference, numpy_helper
import numpy as np
src, dst = sys.argv[1], sys.argv[2]
m = onnx.load(src)
inf = shape_inference.infer_shapes(m)
rank = {v.name: len(v.type.tensor_type.shape.dim) for v in list(inf.graph.value_info) + list(inf.graph.input)}
rank.update({i.name: len(i.dims) for i in m.graph.initializer})
g = m.graph
ax = "__ax_m1"
g.initializer.append(numpy_helper.from_array(np.array([-1], np.int64), ax))
out, k = [], 0
for n in g.node:
    if n.op_type == "MatMul" and rank.get(n.input[0]) == 2 and rank.get(n.input[1]) == 5:
        a, b = n.input; y = n.output[0]; p = f"__fix{k}"; k += 1
        out += [helper.make_node("Squeeze", [b, ax], [p + "_sq"]),
                helper.make_node("Transpose", [a], [p + "_at"], perm=[1, 0]),
                helper.make_node("MatMul", [p + "_sq", p + "_at"], [p + "_mm"]),
                helper.make_node("Unsqueeze", [p + "_mm", ax], [y])]
    else:
        out.append(n)
del g.node[:]; g.node.extend(out)
onnx.checker.check_model(m)
onnx.save(m, dst); print("rewrote", k)
