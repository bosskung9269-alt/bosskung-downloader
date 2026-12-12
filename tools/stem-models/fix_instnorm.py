"""Replace InstanceNormalization nodes (GroupNorm(1, C) exports: input reshaped to (B, 1, N)) with
ReduceMean-based math, which DirectML computes correctly for very long N.
usage: python -I fix_instnorm.py <in.onnx> <out.onnx>"""
import sys
import onnx
from onnx import helper, numpy_helper, TensorProto

src, dst = sys.argv[1], sys.argv[2]
m = onnx.load(src)
g = m.graph
opset = next(o.version for o in m.opset_import if o.domain in ("", "ai.onnx"))
assert opset < 18, "ReduceMean axes are an attribute only before opset 18"
inits = {i.name: i for i in g.initializer}
consts = {n.output[0]: n for n in g.node if n.op_type == "Constant"}

def const_value(name):
    if name in inits:
        return numpy_helper.to_array(inits[name])
    if name in consts:
        return numpy_helper.to_array(consts[name].attribute[0].t)
    return None

import numpy as np
from onnx import shape_inference
shapes = {vi.name: vi for vi in shape_inference.infer_shapes(m).graph.value_info}
new_nodes, replaced, splits = [], 0, 0
for n in g.node:
    if n.op_type == "Split":
        # DirectML miscomputes elementwise ops fed by Split outputs: use one Slice per output
        axis = next((a.i for a in n.attribute if a.name == "axis"), 0)
        sizes = const_value(n.input[1]) if len(n.input) > 1 and n.input[1] else None
        if sizes is None:
            dims = shapes[n.input[0]].type.tensor_type.shape.dim
            total = dims[axis].dim_value
            assert total > 0, f"{n.name}: unknown split size"
            sizes = [total // len(n.output)] * len(n.output)
        start = 0
        for k, (out, size) in enumerate(zip(n.output, list(sizes))):
            pk = n.name.replace("/", "_") + f"_slice{k}"
            for nm, val in (("s", start), ("e", start + int(size)), ("a", axis)):
                g.initializer.append(numpy_helper.from_array(np.array([val], dtype=np.int64), f"{pk}_{nm}"))
            new_nodes.append(helper.make_node("Slice", [n.input[0], pk + "_s", pk + "_e", pk + "_a"], [out]))
            start += int(size)
        splits += 1
        continue
    if n.op_type != "InstanceNormalization":
        new_nodes.append(n)
        continue
    x, scale, bias = n.input
    eps = next((a.f for a in n.attribute if a.name == "epsilon"), 1e-5)
    sv = const_value(scale)
    assert sv is not None and sv.size == 1, f"{n.name}: expected a 1-channel instance norm, got scale {None if sv is None else sv.shape}"
    p = n.name.replace("/", "_") + "_fix"
    eps_name = p + "_eps"
    g.initializer.append(numpy_helper.from_array(__import__("numpy").array([eps], dtype="float32"), eps_name))
    y = n.output[0]
    new_nodes += [
        helper.make_node("ReduceMean", [x], [p + "_mean"], axes=[2], keepdims=1),
        helper.make_node("Sub", [x, p + "_mean"], [p + "_d"]),
        helper.make_node("Mul", [p + "_d", p + "_d"], [p + "_sq"]),
        helper.make_node("ReduceMean", [p + "_sq"], [p + "_var"], axes=[2], keepdims=1),
        helper.make_node("Add", [p + "_var", eps_name], [p + "_ve"]),
        helper.make_node("Sqrt", [p + "_ve"], [p + "_sd"]),
        helper.make_node("Div", [p + "_d", p + "_sd"], [p + "_n"]),
        helper.make_node("Mul", [p + "_n", scale], [p + "_s"]),
        helper.make_node("Add", [p + "_s", bias], [y]),
    ]
    replaced += 1
del g.node[:]
g.node.extend(new_nodes)
onnx.checker.check_model(m)
onnx.save(m, dst)
print("replaced", replaced, "InstanceNormalization and", splits, "Split nodes ->", dst)
