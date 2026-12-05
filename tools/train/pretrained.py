"""S16: wrap pretrained NSFW classifiers in v1's I/O for a drop-in eval.

v1 I/O: input `[1,224,224,3]` RGB 0..1 (the agent's stretched crop) → 5 probs
[drawings, hentai, neutral, porn, sexy]. A binary model's NSFW probability p
becomes [0, 0, 1-p, p, 0], so `explicit()` = p and "sexy" never fires.
Weights come only from the official model pages (tools/models/downloads/s16,
git-ignored); see models/MODELS.md for licences and hashes.

    python -I tools/train/pretrained.py marqo|falconsai OUT.onnx
"""
import sys
from pathlib import Path

import torch
import torch.nn.functional as F

ROOT = Path(__file__).resolve().parents[2]
DL = ROOT / "tools" / "models" / "downloads" / "s16"


class Binary(torch.nn.Module):
    def __init__(self, net, size, mean, std, nsfw_index, hf=False):
        super().__init__()
        self.net, self.size, self.nsfw, self.hf = net, size, nsfw_index, hf
        self.register_buffer("mean", torch.tensor(mean).view(1, 3, 1, 1))
        self.register_buffer("std", torch.tensor(std).view(1, 3, 1, 1))

    def forward(self, x):  # N,224,224,3
        x = x.permute(0, 3, 1, 2)
        if x.shape[-1] != self.size:
            x = F.interpolate(x, size=(self.size, self.size), mode="bilinear", align_corners=False)
        x = (x - self.mean) / self.std
        logits = self.net(pixel_values=x).logits if self.hf else self.net(x)
        p = F.softmax(logits, 1)[:, self.nsfw : self.nsfw + 1]
        z = torch.zeros_like(p)
        return torch.cat([z, z, 1 - p, p, z], 1)


def marqo():
    import timm
    from safetensors.torch import load_file

    net = timm.create_model("vit_tiny_patch16_384", pretrained=False, num_classes=2)
    net.load_state_dict(load_file(str(DL / "Marqo" / "model.safetensors")))
    return Binary(net.eval(), 384, [0.5] * 3, [0.5] * 3, nsfw_index=0)  # labels [NSFW, SFW]


def falconsai():
    from transformers import ViTForImageClassification

    net = ViTForImageClassification.from_pretrained(str(DL / "Falconsai"))
    return Binary(net.eval(), 224, [0.5] * 3, [0.5] * 3, nsfw_index=1, hf=True)  # {0 normal, 1 nsfw}


if __name__ == "__main__":
    m = {"marqo": marqo, "falconsai": falconsai}[sys.argv[1]]().eval()
    x = torch.rand(1, 224, 224, 3)
    with torch.no_grad():
        print("probs", m(x))
    torch.onnx.export(m, (x,), sys.argv[2], input_names=["input"], output_names=["probs"], opset_version=17, dynamo=False)
    print("saved", sys.argv[2])
