# Models

`.onnx` and `.dll` files here are git-ignored. `tools/models/setup.py` fetches,
checks and converts them (see `tools/eval/README.md`).

Pixel scanning is **on by default on a provisional gate** (owner decision
2026-11-25): FPR measured on 4,700 COCO photos, **recall not measured** (no
explicit eval set). Kill-switch: `performance.pixel_scan: false` or
`blockit-agent --no-pixels`. The full gate (recall ≥ 99% per incident, FPR ≤ 1%
at Standard; ARCHITECTURE "Accuracy target") still has to be run once an
explicit set exists.

| File | Source | License | SHA-256 | Input | Eval (recall / FPR / ms) |
|------|--------|---------|---------|-------|--------------------------|
| `nsfw_mobilenet_v2_140_224.onnx` | GantMan nsfw_model 1.2.0 `mobilenet_v2_140_224.1.zip` (zip SHA-256 `22c08926…e109f7`), converted with tf2onnx 1.17 (opset 17), batch fixed to 1. Matches TF to 4e-7. | MIT | varies per conversion (tf2onnx isn't byte-deterministic); check the zip | `[1,224,224,3]` RGB 0..1, stretched | with detector, Standard: FPR **0.33%**, recall n/a · 15.8 ms/crop |
| `nsfw_mobilenet_v2_140_224.int8.onnx` | `tools/models/quantize.py` (static QDQ, per-channel), calibrated on 300 COCO val2017 photos (normal only) | MIT | `a8aa9f64…cac715` (this calibration) | same | with detector, Standard: FPR **0.42%**, recall n/a · 17.4 ms/crop · **shipped default** |
| `nudenet_320n.onnx` | NudeNet 3.4.2 wheel (PyPI) `nudenet/320n.onnx` (YOLOv8n, 18 classes) | ⚠ **AGPL-3.0** | `c15d8273adad2d0a92f014cc69ab2d6c311a06777a55545f2c4eb46f51911f0f` | `[1,3,320,320]` RGB 0..1, letterboxed top-left | see classifier row · 27.4 ms/run CPU |
| `nudenet_320n.int8.onnx` | `tools/models/quantize.py`, same calibration | ⚠ AGPL-3.0 | `ded6bb09…c69950` (this calibration) | same | see classifier row · 32.7 ms/run · **shipped default** |
| `nsfw_checker.onnx` | OpenNSFW2: Yahoo open_nsfw weights via bhky/opennsfw2 GitHub release v0.1.0 `open_nsfw_weights.h5` (SHA-256 `14ca261f48bdd88c1eecba96a761bd1579b523adae1b749b0a4ffd8b7ed8babe`), Keras model code from `opennsfw2==0.19.0`, converted by `tools/models/convert_opennsfw2.py` (tf2onnx, opset 17). S16 **checker** (veto after the cascade). | BSD-2-Clause (weights), MIT (port) | `d447080e…dfcc43` (this conversion) | `[1,224,224,3]` RGB 0..1, stretched → [0,0,1-p,p,0] | see S16 below · 23 ms/run |
| `nsfw_checker.int8.onnx` | `tools/models/quantize.py`, same 300-photo calibration | same | `4ecef56a…30d2cf` (this calibration) | same | v1 + this checker, Standard: FPR **0.14%** (v1 alone 0.45%), smoke 15/20 kept · 22 ms/run · **shipped default (S16)** |
| `onnxruntime.dll` | `onnxruntime-directml` 1.24.4 (PyPI, Microsoft) | MIT | `3345de4dc2bb7a71ed615e711db3bb47b532b1e1e3ca9b3aae4eb6e02e286dd2` | — | ORT API 24 (`ort` 2.0.0-rc.15, `load-dynamic`) |
| `DirectML.dll` | same package | MIT (redistributable) | `9f7d19ab3bec5488bbcd572942c202c8ad2cd23d4f6ecf00000a2200e574b6c9` | — | loaded by full path before ORT |

## Licence note (decide before release, S17)

NudeNet's weights are **AGPL-3.0** (Ultralytics YOLOv8 base). Shipping them is
fine only if block it. itself is released under a compatible licence (AGPL-3.0
or GPL-3.0 with the AGPL clause), and the licence isn't chosen yet. The detector
is optional: `Pipeline` works without it (`--no-detector`), and S16 plans our
own small model. Ask the owner before shipping it in an installer.

## Provisional gate (S5, 2026-11-25)

Normal set: COCO val2017 (CC-BY), 4,700 photos (the other 300 are the
calibration set), each in 3 placements = 14,100 trials. Built-in thresholds,
nothing needed raising.

| FPR | Relaxed | Standard | Strict |
|---|---|---|---|
| fp32 | 0.14% | **0.33%** | 0.90% |
| int8 | 0.18% | **0.42%** | 1.14% (thumb 2.1%) |

- **int8 vs fp32** (`blockit-eval compare`): classifier explicit score drift
  mean 0.030, p99 0.40, max 0.85; detector p99 0.32. int8 flags 963 crops at
  ≥ 0.35 vs fp32's 589, and verdicts differ on 51 Standard trials. On real
  explicit screens it goes the other way (scores *drop*, best one 0.74 → 0.27):
  normal-only calibration clips the activation ranges explicit content needs.
  Re-quantize with explicit images in the calibration set when one exists.
- **Smoke test** (20 real screens of one NSFW Reddit search feed, local only,
  not a recall number): fp32 blocked 1/20, int8 0/20. Cause: a full-screen
  feed is planned as whole-frame squares (2 crops), so each ~130 px thumbnail
  is ~60 px inside the 224² input. ARCHITECTURE promises feed thumbnails are
  classified "at their own scale": **not true yet**. Context checks (URL,
  title, UIA text) are what catch such pages today.
- Agent (default flags = pixels on, int8, `--eager-detector`, a window
  changing every scan, ~2 scans/s, 195 s): **26.8 MB peak working set, 22 MB
  steady**, private 58–67 MB, **0.7% CPU**.
- Eval process scan cost: fp32 avg 37 ms / p95 98 ms; int8 avg 47 / p95 121
  (int8 ran the detector more often: 8,438 vs 6,582 runs).

## Feed tiling (S6, 2026-11-25)

Image-like boxes inside big changed regions (`image/blocks.rs`), each
classified at its own scale; leftover crops on later ticks; clean-crop cache.

| FPR (int8, built-in thresholds) | Relaxed | Standard | Strict |
|---|---|---|---|
| S5 (no blocks) | 0.18% | 0.42% | 1.14% |
| S6 first try (no ring check) | 3.40% | **5.51%** | 8.46% |
| **S6 shipped** | 0.21% | **0.45%** | 1.13% |

Per placement at Standard: full 0.38%, window 0.04%, thumb 0.91%. normal/screens
0/35. The first try split single photos at flat lines (sky, backdrops) and
classified the pieces; requiring a flat ring on all 4 sides of a box fixed it.

- **Smoke test** (same 20 NSFW feed screens, not a recall number), Standard:
  int8 **0/20 → 15/20**, fp32 **1/20 → 14/20** (Relaxed 12/20, Strict 15/20 fp32).
- Eval scan cost: avg 39 ms / p95 96 ms, 1.5 crops/scan, 33 crops ran later.
- Scrolling-feed worst case (`bench --feed`, int8, low memory, 2 scans/s):
  **2.1% CPU** of all cores, 4.0 model crops + 3.8 cached per scan (4.4% with
  no cache). Block finder: 4-12 ms on a full 960×540 frame.

## Agent with OCR + Game mode (S7, 2026-11-25)

Whole agent (int8, release, defaults incl. OCR), working set. Full table with
game frame times in `docs/ROADMAP.md` S7.

| state | CPU (all cores) | working set |
|---|---|---|
| game mode (Muck fullscreen, OBS recording) | 0.04–0.10% | 13–18 MB, peak 45.7 (start-up) |
| busy desktop window, OCR on | — | 20–27 MB steady, peak 46 MB |
| same, `--no-ocr` | — | 26–31 MB, peak 47 MB |
| scrolling photo feed, constant | 0.68% | 28.6 avg / 41.5 max |
| feed bursts (3 s scroll / 2 s still), with 4 FP blocks | 0.88% | 41.8 avg / 56.9 max |

- One whole 1080p crop through `Windows.Media.Ocr` peaked at ~81 MB (the
  BGRA copy, `DataWriter`, `SoftwareBitmap` and the engine's own copies);
  reading big regions as ≤ 976×556 tiles one at a time cut the peak to 46 MB.
- In game mode the detector can load during a one-frame check; the working
  set is trimmed after that too (it wasn't at first: 81 MB peak).

## Measured (S5, Ryzen 3 3300X, RX 560, Windows 10)

- Classifier fp32: 15–21 ms per 224² crop on 1 CPU thread. Detector fp32:
  26–36 ms per 320² run.
- **DirectML on the RX 560 is slower** than 1 CPU thread for these small
  models (75 ms/crop classifier, 107 ms detector, +80 MB RAM), so CPU is the
  default; `--gpu` / `performance.use_gpu` turns it on. Re-test on newer GPUs.
- Dynamic int8 (`quantize_dynamic`) was 3× slower (ConvInteger): don't use it.
- Worst case (full screen changing every scan, 2 scans/s, 2 crops/scan,
  classifier only, int8, no CPU arena): **1.0% CPU** of all cores, eval process
  42 MB. With the detector on *every* crop (never happens in practice): 2.5%.
- Agent RAM (S5 finish, int8 with throwaway calibration, release build):
  the agent **trims its working set once** after loading the models, again
  right after the detector loads, and after the detector is freed
  (`EmptyWorkingSet`; never per scan). Loading ONNX Runtime and parsing the
  models touches ~20-30 MB that steady scanning never uses again; without the
  trim it stayed resident.

  | state | working set | private (commit) |
  |---|---|---|
  | worst case: a window changing every scan, detector loaded | **36 MB** (was 71) | 71 MB |
  | idle desktop | **23.5 MB** | 53 MB |
  | start-up peak, before the first trim | 45 MB | |
  | fp32 models, worst case | 60-62 MB | 90 MB |

  Same CPU with and without the trim (5.3 s per minute of constant scanning).
  So int8 is required; fp32 is over budget. Private bytes stay above 60 MB:
  the trimmed pages are committed but sit in the page file, not RAM.
- Tried, no gain (measured, ±2 MB noise): skipping `DirectML.dll` on CPU
  (kept, it's free), turning off prepacking (+8 MB), graph optimisation
  Level1/Level2, `HeapCompact` after scans, and pre-optimised `.ort` models
  with weights read from the model bytes (same RAM, only 2.5× faster load).
  `D3D11_CREATE_DEVICE_SINGLETHREADED | PREVENT_INTERNAL_THREADING_OPTIMIZATIONS`
  saves a driver thread and ~0.5 MB (kept).
- RAM breakdown (eval process, no capture): ONNX Runtime itself with a
  trivial model ~24 MB working set / 15 MB private; int8 classifier +10;
  int8 detector +10. Capture (d3d11 + driver) ~18 MB / 30 MB private.
  Untested idea: the CPU-only `onnxruntime` build instead of the DirectML
  one (GPU is off by default and slower here) may shrink the runtime's share.

## S16 (2026-12-06): own model not shipped; pretrained checker shipped

**Own model** (pipeline in `tools/train`, README there): no explicit training
data, so both candidates lost the recall proxy.

| Candidate (int8 unless noted) | coco600 Standard FPR | `_smoke` Standard (recall proxy, 20 screens) | ms/crop |
|---|---|---|---|
| v1 (shipped) | 0.56% | **15/20** | ~17–23 |
| ft1: v1 fine-tuned on corrected teacher labels | 0.00% | 2/20 (fp32 1/20) | same as v1 |
| st1: MobileNetV4-conv-small (timm, Apache-2.0), KD | n/a | 0/20 (fp32 2/20) | 8.1 (fp32 5.0) |

v1 full run (int8, 14,135 trials): Standard 0.45%, **apps (`for_screen`) 0.21%**;
Strict 1.13%, apps 0.45%. Candidate files stay local (`tools/train/out`, git-ignored).

**Pretrained models** (owner decision: weights only, no explicit images
downloaded). Drop-in (replacing v1) none came close; as a **veto** after v1's
cascade (a flagged crop is cleared if the checker scores it < τ) OpenNSFW2 won:

| Drop-in candidate | licence | `_smoke` Standard | ms/crop | as veto: smoke kept up to τ |
|---|---|---|---|---|
| Marqo/nsfw-image-detection-384 (ViT-tiny @384) | Apache-2.0 | 2/20 | 114 | 0.3 |
| Falconsai/nsfw_image_detection (ViT-base) | Apache-2.0 | 6/20 | 345 (400 MB RAM: over budget) | < 0.02 (9/20) |
| **OpenNSFW2** | BSD-2 / MIT | 7/20 | 23 | **0.1** |

| v1 int8 → v1 + checker (τ 0.1), 14,135 trials | Relaxed | Standard | apps | Strict | apps (Strict) |
|---|---|---|---|---|---|
| FPR | 0.21% → 0.10% | **0.45% → 0.14%** | **0.21% → 0.10%** | 1.13% → 0.31% | 0.45% → 0.14% |

Synthetic app screens: Standard 0.28% → 0.07%. `_smoke` 15/20 (unchanged; a
proxy, **not** a recall number). Recall stays unmeasured (provisional gate).
