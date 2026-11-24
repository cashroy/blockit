# Models

`.onnx` and `.dll` files here are git-ignored. `tools/models/setup.py` fetches,
checks and converts them (see `tools/eval/README.md`).

A model may only be **on by default** in the agent after `tools/eval` passes
(recall ≥ 99% per incident, FPR ≤ 1% at Standard; see ARCHITECTURE "Accuracy
target"). Until then pixel scanning is opt-in: `blockit-agent --pixels`.

| File | Source | License | SHA-256 | Input | Eval (recall / FPR / ms) |
|------|--------|---------|---------|-------|--------------------------|
| `nsfw_mobilenet_v2_140_224.onnx` | GantMan nsfw_model 1.2.0 `mobilenet_v2_140_224.1.zip` (zip SHA-256 `22c08926…e109f7`), converted with tf2onnx 1.17 (opset 17), batch fixed to 1. Matches TF to 4e-7. | MIT | varies per conversion (tf2onnx isn't byte-deterministic); check the zip | `[1,224,224,3]` RGB 0..1, stretched | **not run yet** (no eval set) · 15–21 ms/crop CPU 1 thread |
| `nsfw_mobilenet_v2_140_224.int8.onnx` | `tools/models/quantize.py` (static QDQ, per-channel) | MIT | per calibration | same | **not run yet** · same speed as fp32, ~10 MB less RAM |
| `nudenet_320n.onnx` | NudeNet 3.4.2 wheel (PyPI) `nudenet/320n.onnx` (YOLOv8n, 18 classes) | ⚠ **AGPL-3.0** | `c15d8273adad2d0a92f014cc69ab2d6c311a06777a55545f2c4eb46f51911f0f` | `[1,3,320,320]` RGB 0..1, letterboxed top-left | **not run yet** · 26–36 ms/run CPU |
| `nudenet_320n.int8.onnx` | `tools/models/quantize.py` | ⚠ AGPL-3.0 | per calibration | same | **not run yet** · ~6 MB less RAM |
| `onnxruntime.dll` | `onnxruntime-directml` 1.24.4 (PyPI, Microsoft) | MIT | `3345de4dc2bb7a71ed615e711db3bb47b532b1e1e3ca9b3aae4eb6e02e286dd2` | — | ORT API 24 (`ort` 2.0.0-rc.15, `load-dynamic`) |
| `DirectML.dll` | same package | MIT (redistributable) | `9f7d19ab3bec5488bbcd572942c202c8ad2cd23d4f6ecf00000a2200e574b6c9` | — | loaded by full path before ORT |

## Licence note (decide before release, S17)

NudeNet's weights are **AGPL-3.0** (Ultralytics YOLOv8 base). Shipping them is
fine only if block it. itself is released under a compatible licence (AGPL-3.0
or GPL-3.0 with the AGPL clause), and the licence isn't chosen yet. The detector
is optional: `Pipeline` works without it (`--no-detector`), and S16 plans our
own small model. Ask the owner before shipping it in an installer.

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
