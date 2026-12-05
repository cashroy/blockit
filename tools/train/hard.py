"""Score every training photo with the teacher (whole image + 2 crops, max
explicit) so train.py can oversample the borderline ones (where false
positives come from). Writes {file name: score} JSON.

    python -I tools/train/hard.py tools/eval/data/_dl/train_sub tools/train/out/hard.json
"""
import json
import random
import sys
from pathlib import Path

import numpy as np
import torch
from PIL import Image

sys.path.insert(0, str(Path(__file__).resolve().parent))
from teacher import OrtTeacher, explicit  # noqa: E402
from train import rand_crop  # noqa: E402


def main():
    src, dst = Path(sys.argv[1]), Path(sys.argv[2])
    torch.set_num_threads(1)
    t = OrtTeacher(threads=int(sys.argv[3]) if len(sys.argv) > 3 else 6)
    out = json.loads(dst.read_text()) if dst.exists() else {}
    files = [f for f in sorted(src.glob("*.jpg")) if f.name not in out]
    r = random.Random(5)
    for i in range(0, len(files), 16):
        batch, names = [], []
        for f in files[i : i + 16]:
            try:
                im = Image.open(f).convert("RGB")
            except Exception:  # noqa: BLE001
                continue
            for c in (im, rand_crop(im, r, (0.1, 0.5)), rand_crop(im, r, (0.1, 0.5))):
                batch.append(np.asarray(c.resize((224, 224), Image.BILINEAR), np.float32) / 255)
            names.append(f.name)
        if not batch:
            continue
        with torch.no_grad():
            e = explicit(t(torch.from_numpy(np.stack(batch)).permute(0, 3, 1, 2))).view(-1, 3).max(1).values
        for n, s in zip(names, e.tolist()):
            out[n] = round(s, 4)
        if (i // 16) % 100 == 0:
            print(f"{i + len(names)}/{len(files)}", flush=True)
            dst.write_text(json.dumps(out))
    dst.write_text(json.dumps(out))
    s = np.array(list(out.values()))
    print(f"{len(s)} scored; >=0.35: {(s >= 0.35).sum()}, >=0.93: {(s >= 0.93).sum()}")


if __name__ == "__main__":
    main()
