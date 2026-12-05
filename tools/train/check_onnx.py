"""Compare a trained classifier.onnx with v1 on a few images (sanity check)."""
import sys, glob
import numpy as np, onnxruntime as ort
from PIL import Image
a = ort.InferenceSession(sys.argv[1]); b = ort.InferenceSession(sys.argv[2])
fs = sorted(glob.glob(sys.argv[3] + "/*.*"))[:int(sys.argv[4]) if len(sys.argv) > 4 else 20]
d = []
for f in fs:
    x = (np.asarray(Image.open(f).convert("RGB").resize((224, 224)), np.float32) / 255)[None]
    pa = a.run(None, {a.get_inputs()[0].name: x})[0][0]; pb = b.run(None, {b.get_inputs()[0].name: x})[0][0]
    d.append(abs(pa - pb).max())
print(a.get_inputs()[0].name, a.get_inputs()[0].shape, a.get_outputs()[0].shape, "max |diff|", max(d), "mean", float(np.mean(d)))
