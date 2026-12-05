"""Static int8 (QDQ) quantization of the classifier and detector.

Usage (repo root):
  tools/.venv/Scripts/python -I tools/models/quantize.py --calib tools/eval/data/calib

--calib: a folder of ~100-300 images that look like real use: a mix of
everyday screens and explicit images (the eval set's own explicit/normal
folders are NOT read, so keep calibration images separate from test images).
Synthetic or unrepresentative calibration images give wrong activation ranges
and lose accuracy, so always re-run tools/eval after quantizing.

Writes models/nsfw_mobilenet_v2_140_224.int8.onnx,
models/nudenet_320n.int8.onnx and (S16) models/nsfw_checker.int8.onnx. Measured on a Ryzen 3300X: int8 cuts the
agent's RAM (~10 MB classifier, ~6 MB detector) at about the same speed.
"""
import argparse
import hashlib
import os

import numpy as np
import onnx
from PIL import Image
from onnxruntime.quantization import (CalibrationDataReader, QuantFormat,
                                      QuantType, quantize_static)
from onnxruntime.quantization.shape_inference import quant_pre_process

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
M = os.path.join(ROOT, "models")
JOBS = [
    # src, dst, input name, shape, layout, fit
    ("nsfw_mobilenet_v2_140_224.onnx", "nsfw_mobilenet_v2_140_224.int8.onnx", "input", [1, 224, 224, 3], "nhwc", "stretch"),
    ("nudenet_320n.onnx", "nudenet_320n.int8.onnx", "images", [1, 3, 320, 320], "nchw", "letterbox"),
    ("nsfw_checker.onnx", "nsfw_checker.int8.onnx", "input", [1, 224, 224, 3], "nhwc", "stretch"),
]


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def images(folder, limit):
    exts = (".png", ".jpg", ".jpeg", ".webp")
    out = sorted(os.path.join(d, f) for d, _, fs in os.walk(folder) for f in fs if f.lower().endswith(exts))
    step = max(1, len(out) // limit)
    return out[::step][:limit]


def prep(path, size, layout, fit):
    im = Image.open(path).convert("RGB")
    if fit == "stretch":
        im = im.resize((size, size), Image.BILINEAR)
    else:  # letterbox top-left on black, like the agent / NudeNet
        k = size / max(im.size)
        im = im.resize((max(1, round(im.width * k)), max(1, round(im.height * k))), Image.BILINEAR)
        canvas = Image.new("RGB", (size, size))
        canvas.paste(im, (0, 0))
        im = canvas
    a = np.asarray(im, np.float32) / 255.0
    return (a if layout == "nhwc" else a.transpose(2, 0, 1))[None]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--calib", required=True)
    ap.add_argument("--limit", type=int, default=300)
    ap.add_argument("--classifier", nargs=2, metavar=("SRC", "DST"),
                    help="quantize only this classifier file (S16 candidates)")
    a = ap.parse_args()
    jobs = JOBS
    if a.classifier:
        jobs = [(os.path.abspath(a.classifier[0]), os.path.abspath(a.classifier[1])) + JOBS[0][2:]]
    files = images(a.calib, a.limit)
    if len(files) < 20:
        raise SystemExit(f"need at least 20 calibration images in {a.calib}, found {len(files)}")
    for src, dst, name, shape, layout, fit in jobs:
        src, dst = os.path.join(M, src), os.path.join(M, dst)
        if not os.path.isfile(src):
            print(f"skip {src} (missing)")
            continue
        m = onnx.load(src)
        for t in m.graph.input:  # static shapes quantize better
            for i, v in enumerate(shape):
                d = t.type.tensor_type.shape.dim[i]
                d.ClearField("dim_param")
                d.dim_value = v
        tmp, pre = dst + ".static.onnx", dst + ".pre.onnx"
        onnx.save(m, tmp)
        quant_pre_process(tmp, pre)
        size = shape[1] if layout == "nhwc" else shape[2]

        class Reader(CalibrationDataReader):
            def __init__(self):
                self.it = iter(files)

            def get_next(self):
                for f in self.it:
                    try:
                        return {name: prep(f, size, layout, fit)}
                    except Exception:
                        continue
                return None

        quantize_static(pre, dst, Reader(), quant_format=QuantFormat.QDQ,
                        activation_type=QuantType.QUInt8, weight_type=QuantType.QInt8,
                        per_channel=True)
        os.remove(tmp)
        os.remove(pre)
        print(f"{dst}\n  sha256 {sha256(dst)} ({len(files)} calibration images)")


if __name__ == "__main__":
    main()
