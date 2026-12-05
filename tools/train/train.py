"""S16: train block it's own classifier from teacher labels (CPU, PyTorch).

Teacher = v1 (GantMan MobileNetV2-1.4, see teacher.py), run online on every
augmented crop. All training images are known-normal (COCO train2017 subset,
CC-BY, + synthetic app screens from synth_ui.py), so the teacher's porn/hentai
mass on them is by definition a false positive: the target moves it onto the
other classes ("corrected" teacher labels). There are NO explicit images here
(owner decision 2026-11-25), so nothing in this script can raise recall; the
fine-tune mode keeps the student close to v1 (L2-SP) so v1's explicit
knowledge is kept, and the smoke screens check that it was.

    python -I tools/train/train.py --mode finetune --out tools/train/out/ft1 \
        --coco tools/eval/data/_dl/train_sub --steps 3000

Modes:
  finetune  start from v1's weights, small LR, L2-SP pull back to v1.
  student   timm MobileNetV4-conv-small (ImageNet weights), 5-class head.
"""
import argparse
import json
import math
import random
import re
import sys
import time
from pathlib import Path

import numpy as np
import torch
import torch.nn.functional as F
from PIL import Image

sys.path.insert(0, str(Path(__file__).resolve().parent))
import synth_ui  # noqa: E402
from teacher import OrtTeacher, Teacher  # noqa: E402

SIZE = 224


def correct(t):
    """Known-normal target: move porn+hentai mass onto drawings/neutral/sexy."""
    q = t.clone()
    e = q[:, 1] + q[:, 3]
    q[:, 1] = 0
    q[:, 3] = 0
    rest = q[:, 0] + q[:, 2] + q[:, 4]
    w = torch.where(rest[:, None] > 1e-3, q / rest.clamp_min(1e-6)[:, None], torch.tensor([0, 0, 1.0, 0, 0]))
    return q + e[:, None] * w


def rand_crop(im, r, scale=(0.08, 1.0), ratio=(0.5, 2.0)):
    W, H = im.size
    for _ in range(10):
        a = W * H * r.uniform(*scale)
        ar = math.exp(r.uniform(math.log(ratio[0]), math.log(ratio[1])))
        w, h = int(round(math.sqrt(a * ar))), int(round(math.sqrt(a / ar)))
        if 0 < w <= W and 0 < h <= H:
            x, y = r.randint(0, W - w), r.randint(0, H - h)
            return im.crop((x, y, x + w, y + h))
    return im


class Data(torch.utils.data.Dataset):
    def __init__(self, coco, ui_frac, n, seed, weights=None):
        self.files = sorted(Path(coco).glob("*.jpg"))
        self.ui_frac, self.n, self.seed = ui_frac, n, seed
        self.weights = weights  # optional per-file sampling weights (hard negatives)

    def __len__(self):
        return self.n

    def __getitem__(self, i):
        r = random.Random(self.seed * 1_000_003 + i)
        ui = r.random() < self.ui_frac
        if ui:
            w, h = r.choice([(1280, 720), (960, 600), (800, 800), (600, 900), (420, 700), (1920, 1080)])
            im = synth_ui.screen(r, w, h, self.files)
            im = rand_crop(im, r, (0.05, 1.0), (0.4, 2.5))
        else:
            if self.weights is not None:
                f = r.choices(self.files, self.weights)[0]
            else:
                f = r.choice(self.files)
            im = Image.open(f).convert("RGB")
            im = im if r.random() < 0.25 else rand_crop(im, r)
        if r.random() < 0.5:
            im = im.transpose(Image.FLIP_LEFT_RIGHT)
        # the agent stretches crops to 224² from a 2x-downscaled screen
        if r.random() < 0.5:
            s = r.uniform(0.3, 0.8)
            im = im.resize((max(8, int(im.width * s)), max(8, int(im.height * s))), Image.BILINEAR)
        im = im.resize((SIZE, SIZE), Image.BILINEAR)
        x = torch.from_numpy(np.asarray(im, np.float32) / 255).permute(2, 0, 1)
        return x, torch.tensor(1.0 if ui else 0.0)


class Student(torch.nn.Module):
    """timm MobileNetV4-small, NCHW 0..1 in, 5 softmax probs out."""

    def __init__(self):
        super().__init__()
        import timm

        self.net = timm.create_model("mobilenetv4_conv_small.e2400_r224_in1k", pretrained=True, num_classes=5)
        cfg = self.net.pretrained_cfg
        self.register_buffer("mean", torch.tensor(cfg["mean"]).view(1, 3, 1, 1))
        self.register_buffer("std", torch.tensor(cfg["std"]).view(1, 3, 1, 1))

    def logits(self, x):
        return self.net((x - self.mean) / self.std)

    def forward(self, x):
        return F.softmax(self.logits(x), 1)


def log_probs(model, x):
    if isinstance(model, Student):
        return F.log_softmax(model.logits(x), 1)
    # v1 graph ends in Softmax: log of its output (clamped)
    return torch.log(model(x).clamp_min(1e-8))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--mode", choices=["finetune", "student"], required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--coco", required=True)
    ap.add_argument("--steps", type=int, default=3000)
    ap.add_argument("--batch", type=int, default=32)
    ap.add_argument("--lr", type=float, default=None)
    ap.add_argument("--l2sp", type=float, default=1e-2)
    ap.add_argument("--train-from", type=int, default=12, help="finetune: first trainable expanded_conv block")
    ap.add_argument("--ui-frac", type=float, default=0.3)
    ap.add_argument("--correct", choices=["all", "ui", "none"], default="all",
                    help="which samples get corrected (known-normal) targets; the rest copy the teacher")
    ap.add_argument("--hard", default=None, help="json {file: teacher explicit score} for oversampling")
    ap.add_argument("--threads", type=int, default=6)
    ap.add_argument("--workers", type=int, default=2)
    ap.add_argument("--seed", type=int, default=1)
    a = ap.parse_args()
    torch.manual_seed(a.seed)
    torch.set_num_threads(a.threads)
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)

    teacher = OrtTeacher(threads=a.threads)  # labels (fast, no grad)
    if a.mode == "finetune":
        model = Teacher().train()
        # onnx2torch keeps the dense head (MatMul 1792x5 + bias) as buffers
        init = model.net.initializers
        for k, b in list(init.named_buffers(recurse=False)):
            if b.dim() >= 1 and b.numel() >= 5 and b.shape[-1] == 5:
                delattr(init, k)
                init.register_parameter(k, torch.nn.Parameter(b.clone()))
        # Only the top of the network learns (cheaper on CPU, keeps v1's low-level features)
        for n, p in model.named_parameters():
            m = re.search(r"expanded_conv_(\d+)/", n)
            top = "initializers" in n or "Conv_1/" in n or (m is not None and int(m.group(1)) >= a.train_from)
            p.requires_grad_(top)
        print("trainable params:", sum(p.numel() for p in model.parameters() if p.requires_grad))
        anchor = [p.detach().clone() for p in model.parameters() if p.requires_grad]
        lr = a.lr or 2e-5
    else:
        model = Student().train()
        anchor = None
        lr = a.lr or 1e-3

    weights = None
    ds = Data(a.coco, a.ui_frac, a.steps * a.batch, a.seed)
    if a.hard:
        hard = json.loads(Path(a.hard).read_text())
        # oversample photos the teacher already finds borderline (where FPs come from)
        weights = [1.0 + 20.0 * min(1.0, hard.get(f.name, 0.0) / 0.35) for f in ds.files]
        ds.weights = weights
    dl = torch.utils.data.DataLoader(ds, batch_size=a.batch, num_workers=a.workers, persistent_workers=a.workers > 0)
    params = [p for p in model.parameters() if p.requires_grad]
    opt = torch.optim.AdamW(params, lr=lr, weight_decay=0.0 if anchor else 0.01)
    sched = torch.optim.lr_scheduler.OneCycleLR(opt, max_lr=lr, total_steps=a.steps, pct_start=0.05)
    t0 = time.time()
    hist = []
    for step, (x, ui) in enumerate(dl):
        with torch.no_grad():
            t = teacher(x)
            if a.correct == "all":
                q = correct(t)
            elif a.correct == "ui":
                q = torch.where(ui[:, None] > 0.5, correct(t), t)
            else:
                q = t
        lp = log_probs(model, x)
        kd = F.kl_div(lp, q, reduction="batchmean")
        loss = kd
        if anchor is not None:
            sp = sum(((p - p0) ** 2).sum() for p, p0 in zip(params, anchor))
            loss = loss + a.l2sp * sp
        opt.zero_grad()
        loss.backward()
        opt.step()
        sched.step()
        with torch.no_grad():
            te = (t[:, 1] + t[:, 3]).mean().item()
            se = (lp.exp()[:, 1] + lp.exp()[:, 3]).mean().item()
        hist.append((kd.item(), te, se))
        if (step + 1) % 25 == 0:
            k = np.mean([h[0] for h in hist[-25:]])
            print(
                f"step {step + 1}/{a.steps} kd {k:.4f} teacher-explicit {np.mean([h[1] for h in hist[-25:]]):.3f} "
                f"model-explicit {np.mean([h[2] for h in hist[-25:]]):.3f} {time.time() - t0:.0f}s",
                flush=True,
            )
        if (step + 1) % 500 == 0 or step + 1 == a.steps:
            torch.save(model.state_dict(), out / "model.pt")
    export(model, out / "classifier.onnx")
    print("saved", out / "classifier.onnx")


class Nhwc(torch.nn.Module):
    """Same I/O as v1: input `[1,224,224,3]` RGB 0..1 → 5 probs."""

    def __init__(self, m):
        super().__init__()
        self.m = m

    def forward(self, x):
        if isinstance(self.m, Student):
            return self.m(x.permute(0, 3, 1, 2))
        return self.m.net(x)


def export(model, path):
    model.eval()
    w = Nhwc(model)
    x = torch.rand(1, SIZE, SIZE, 3)
    torch.onnx.export(w, (x,), str(path), input_names=["input"], output_names=["probs"], opset_version=17, dynamo=False)


if __name__ == "__main__":
    main()
