"""The v1 classifier (GantMan MobileNetV2-1.4, MIT) as a PyTorch module.

Input NCHW float RGB 0..1 at 224 (we transpose to the ONNX model's NHWC).
Output: 5 softmax probs [drawings, hentai, neutral, porn, sexy].
"""
from pathlib import Path
import onnx
import torch
from onnx2torch import convert

ROOT = Path(__file__).resolve().parents[2]
ONNX = ROOT / "models" / "nsfw_mobilenet_v2_140_224.onnx"
CLASSES = ["drawings", "hentai", "neutral", "porn", "sexy"]


class Teacher(torch.nn.Module):
    def __init__(self, path=ONNX):
        super().__init__()
        self.net = convert(onnx.shape_inference.infer_shapes(onnx.load(str(path))))

    def forward(self, x):  # x: N,3,H,W
        return self.net(x.permute(0, 2, 3, 1).contiguous())


def explicit(p):
    """block it's explicit score: porn + hentai (score.rs ClassScores::explicit)."""
    return p[:, 1] + p[:, 3]


class OrtTeacher:
    """Same teacher through ONNX Runtime (~4x faster than the torch graph on
    CPU); for labels only (no gradients). Batch is fixed to 1 in the model."""

    def __init__(self, path=ONNX, threads=4):
        import onnxruntime as ort

        so = ort.SessionOptions()
        so.intra_op_num_threads = threads
        self.s = ort.InferenceSession(str(path), so)
        self.name = self.s.get_inputs()[0].name

    def __call__(self, x):  # torch N,3,H,W → torch N,5
        import numpy as np

        xn = x.permute(0, 2, 3, 1).contiguous().numpy()
        out = [self.s.run(None, {self.name: xn[i : i + 1]})[0] for i in range(len(xn))]
        return torch.from_numpy(np.concatenate(out))
