# tools

- `eval/`: `blockit-eval` (Rust, workspace member): the accuracy + budget
  gate for pixel models (recall per incident, FPR, ms per scan, RAM), a
  worst-case bench, and a screen collector for normal screens. Eval data lives
  in `tools/eval/data/` and is git-ignored (sensitive, large): never commit it.
  See `eval/README.md`.
- `models/`: Python scripts (venv in `tools/.venv`, git-ignored):
  `setup.py` (fetch + check + convert everything into `models/`),
  `convert_gantman.py` (Keras → ONNX), `quantize.py` (static int8 with real
  calibration images), `requirements.txt` (pinned).
