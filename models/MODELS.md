# Models

No models yet. Added in **S5** (eval harness + image model) and **S16**.

`.onnx` files are git-ignored; every model used must be listed here with:

| File | Source | License | SHA-256 | Input | Eval (recall / FPR / ms) |
|------|--------|---------|---------|-------|--------------------------|

A model may only be wired into the agent after `tools/eval` passes
(recall ≥ 99% per incident, FPR ≤ 1%; see ARCHITECTURE "Accuracy target").
