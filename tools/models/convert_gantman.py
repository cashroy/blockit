"""Convert GantMan nsfw_model (MobileNetV2 1.4, 224, Keras SavedModel) to ONNX.

Usage (from the repo root, with tools/.venv):
  tools/.venv/Scripts/python -I tools/models/convert_gantman.py SRC_DIR

SRC_DIR is the unzipped release asset `mobilenet_v2_140_224.1.zip`
(https://github.com/GantMan/nsfw_model/releases/tag/1.2.0, MIT).

Writes models/nsfw_mobilenet_v2_140_224.onnx (fp32, batch fixed to 1); for
int8 see quantize.py. Normally run via setup.py.
Input: [1, 224, 224, 3] RGB float 0..1 (NHWC). Output: softmax over
drawings, hentai, neutral, porn, sexy.
"""
import argparse
import hashlib
import os
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
OUT = os.path.join(ROOT, "models", "nsfw_mobilenet_v2_140_224.onnx")


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def fix_batch(path):
    import onnx
    m = onnx.load(path)
    for t in list(m.graph.input) + list(m.graph.output):
        d = t.type.tensor_type.shape.dim
        if d and not d[0].dim_value:
            d[0].ClearField("dim_param")
            d[0].dim_value = 1
    onnx.save(m, path)
    return m


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("src")
    a = ap.parse_args()
    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    subprocess.run([sys.executable, "-I", "-m", "tf2onnx.convert", "--saved-model", a.src,
                    "--output", OUT, "--opset", "17"], check=True)
    m = fix_batch(OUT)
    print("inputs ", [(i.name, [d.dim_value for d in i.type.tensor_type.shape.dim]) for i in m.graph.input])
    print("outputs", [(o.name, [d.dim_value for d in o.type.tensor_type.shape.dim]) for o in m.graph.output])
    print(f"fp32: {OUT} sha256 {sha256(OUT)}")


if __name__ == "__main__":
    main()
