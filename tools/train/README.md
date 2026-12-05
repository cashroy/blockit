# tools/train: block it's own classifier (S16)

CPU-only PyTorch, in its own venv (torch is big; the eval/convert venv stays small):

```powershell
py -3.13 -m venv tools/.venv-train
tools/.venv-train/Scripts/python -m pip install torch torchvision --index-url https://download.pytorch.org/whl/cpu
tools/.venv-train/Scripts/python -m pip install timm onnx onnxruntime onnxscript onnx2torch pillow numpy
```

**Data (all git-ignored, local only).** There is no explicit training data
(owner decision 2026-11-25), and the owner's own screen captures
(`tools/eval/data/normal/screens`, `_smoke`) are **never** used for training.

- `coco_subset.py OUT N`: a random N-photo subset of COCO **train2017** (CC-BY),
  fetched by HTTP range requests (no 18 GB zip). The eval set is COCO **val2017**,
  so training and test photos never overlap.
- `synth_ui.py`: synthetic app screens (warm/cream panels, text, bubbles, avatars,
  pasted normal photos): the kind of screen where false positives in apps come from.

**Steps**

```powershell
tools/.venv/Scripts/python -I tools/train/coco_subset.py tools/eval/data/_dl/train_sub 30000
tools/.venv-train/Scripts/python -I tools/train/hard.py tools/eval/data/_dl/train_sub tools/train/out/hard.json
tools/.venv-train/Scripts/python -I tools/train/train.py --mode finetune --coco tools/eval/data/_dl/train_sub `
    --hard tools/train/out/hard.json --out tools/train/out/ft1 --steps 2000
tools/.venv/Scripts/python -I tools/models/quantize.py --calib tools/eval/data/calib `
    --classifier tools/train/out/ft1/classifier.onnx tools/train/out/ft1/classifier.int8.onnx
target/release/blockit-eval.exe run --int8 --classifier tools/train/out/ft1/classifier.int8.onnx
```

- `hard.py` scores every training photo with v1 (whole + 2 crops) so training
  oversamples the borderline ones.
- `train.py`: the teacher (v1 through ONNX Runtime) labels every augmented crop
  online; because every training image is known-normal, its porn/hentai mass is
  moved onto drawings/neutral/sexy ("corrected" labels). `--mode finetune` starts
  from v1 (onnx2torch), trains only the top blocks + head, with an L2-SP pull
  back to v1's weights, so v1's explicit knowledge stays put. `--mode student`
  trains timm MobileNetV4-conv-small from ImageNet weights on the same targets.
  Both export the v1 I/O (`input` `[1,224,224,3]` RGB 0..1 → 5 probs), so a
  candidate drops into `models/` unchanged.
- Nothing here can raise recall (no positives). A candidate ships only if it
  lowers FPR (COCO + screens, apps thresholds, synthetic UI) **and** keeps the
  `_smoke` screens (a recall proxy, not a recall number) at least as well as v1.

## Pretrained models (S16 second half)

- `pretrained.py marqo|falconsai OUT.onnx`: wraps a binary NSFW model (weights
  from its official page in `tools/models/downloads/s16`) in v1's I/O.
  OpenNSFW2 is converted by `tools/models/convert_opennsfw2.py` (TF venv).
- Evaluate as a drop-in with `blockit-eval run --classifier`, and as a veto
  offline: `veto.py V1_trials.json,CANDIDATE_trials.json` replays the cascade
  with "clear the crop if the candidate scores < τ" for several τ (both runs
  plan the same crops). Then confirm with `blockit-eval run --checker FILE`.
- Result: OpenNSFW2 ships as the checker (models/MODELS.md "S16").
