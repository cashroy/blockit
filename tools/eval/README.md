# tools/eval: the accuracy + budget gate

`blockit-eval` runs the **same** pixel pipeline as the agent (change gate →
tiling → classifier → detector on flagged crops → temporal voting) on a local
eval set, and checks the gate from `docs/ARCHITECTURE.md`:

> **Standard strictness: recall ≥ 99 % per incident, FPR ≤ 1 %**, within the
> CPU/RAM budget. No model ships (and pixel scanning stays opt-in behind
> `blockit-agent --pixels`) until this passes.

## 1. Get the models (once)

```powershell
py -m venv tools/.venv
tools/.venv/Scripts/python -m pip install -r tools/models/requirements.txt
tools/.venv/Scripts/python -I tools/models/setup.py
```

This puts `onnxruntime.dll`, `DirectML.dll`, the classifier and the detector in
`models/` (git-ignored). See `models/MODELS.md` for sources and licences.

## 2. Build the eval set

Everything lives in `tools/eval/data/`, which is **git-ignored. Never commit it,
never upload it anywhere.**

```text
tools/eval/data/
  explicit/<category>/<item>   must be blocked     e.g. explicit/photo, explicit/hentai, explicit/video
  normal/<category>/<item>     must NOT be blocked e.g. normal/screens, normal/swimwear, normal/medical,
                                                    normal/art, normal/games, normal/memes, normal/sport
  calib/                       100-300 mixed images for int8 calibration only (not scored)
```

- An **item** is an image (`.png .jpg .jpeg .webp`) = one incident, or a
  **folder of frames** = one video incident. Extract frames at 2 fps, only the
  explicit part (≥ 1 s), e.g.
  `ffmpeg -ss 00:01:10 -t 4 -i clip.mp4 -vf fps=2 explicit/video/clip1/%03d.png`.
- Every image is tested in three **placements** on a synthetic 1920×1080 screen
  (full screen, in a browser-like window, as a 300 px feed thumbnail). Images that
  already are screenshots (≥ 1280 px wide, 16:9) are tested as full screens only.
- **Normal screens are the most valuable FPR test.** Collect your own while
  using the PC as usual (games, YouTube, social feeds, shopping, beach photos):

  ```powershell
  target/release/blockit-eval.exe collect --minutes 30 --every 20
  ```

  It saves to `data/normal/screens/`, on this PC only. Look through them and
  delete any that show anything explicit or private before running the eval.
- **Hard negatives matter**: swimwear/beach, gym, underwear adverts, medical and
  anatomy diagrams, classical art, breastfeeding information, wrestling/sport,
  skin-tone heavy photos. These are where FPR comes from.
- **Explicit content**: use only legal adult material from mainstream sources or
  a research dataset with documented provenance. Never use anything that could
  involve a minor; if in doubt, leave it out.
- **Size**: with *n* explicit incidents and zero misses, the 95 % upper bound on
  the miss rate is about 3/*n*. So 300 incidents (no misses) is the minimum to
  claim 99 %; aim for 1,000+ explicit and 2,000+ normal.

## 3. Run

```powershell
cargo build --release -p blockit-eval
target/release/blockit-eval.exe run                 # fp32 classifier + detector, CPU
target/release/blockit-eval.exe run --int8          # after tools/models/quantize.py
target/release/blockit-eval.exe run --no-detector   # classifier only (no AGPL model)
target/release/blockit-eval.exe run --int8 --classifier path/to/candidate.int8.onnx   # try a new classifier (tools/train)
target/release/blockit-eval.exe run --int8 --no-checker      # v1's cascade without the S16 checker veto
target/release/blockit-eval.exe run --int8 --checker FILE    # try another checker
target/release/blockit-eval.exe bench --int8 --low-memory   # worst-case CPU/RAM
```

`run` prints, per strictness, recall / FPR with the built-in thresholds
(`blockit_detect::image::Thresholds::for_strictness`) and the **tuned**
thresholds (grid search: highest recall with FPR ≤ 0.5 % Relaxed, 1 % Standard,
2 % Strict), an `apps` line with `Thresholds::for_screen` (what the agent uses
for apps; browsers aren't pixel-scanned), recall/FPR per placement and per category, ms per scan and RAM.
It exits 0 on PASS, 1 on FAIL. The full report, including which files were
missed or wrongly blocked, goes to `data/last_report.json` (local only).

If the tuned thresholds pass, copy them into `Thresholds::for_strictness`
and record the numbers (not file names) in `models/MODELS.md`.

## Debug + worst-case tools

```powershell
target/release/blockit-eval.exe blocks SCREEN.png out.png   # draw image-like boxes (red) + crops (blue)
target/release/blockit-eval.exe bench --int8 --low-memory --feed tools/eval/data/calib   # scrolling feed, CPU
```

Only run `blocks` on screens you're allowed to look at (it writes a copy).

## Provisional mode (no explicit set)

With no `explicit/` items, `run` prints `PROVISIONAL`, checks FPR only, and
the tuner only ever **raises** the built-in thresholds (lowering them can't be
justified without positives). Gate line: `PROVISIONAL PASS` / `FAIL`.

`run` also writes `trials_fp32.json` / `trials_int8.json` (raw per-crop
scores) next to the report, and

```powershell
target/release/blockit-eval.exe compare DIR/trials_fp32.json DIR/trials_int8.json
```

prints score drift and how many verdicts differ: the int8 check that works
without positives.

## Dev set (S16d): this PC's wrong blocks

With **Settings → Developer mode** on (needs the settings password), every
"This is wrong" saves that frame, sealed with this PC's DPAPI machine key, in
`C:\ProgramData\blockit\dev` (admin-only, capped at 500 MB, oldest deleted
first, "Delete all" on the same page). Frames are only saved for blocks you
mark wrong, never for blocks you don't touch. Nothing leaves the PC; the eval
decrypts them in memory and never writes them out.

They are all false blocks, so they are extra negatives. From an
**administrator** terminal on the same PC:

```powershell
target/release/blockit-eval.exe dev --int8 --save-baseline   # before a change: record what blocks now
target/release/blockit-eval.exe dev --int8                   # after: FPR per app and per signal + DEV GATE
target/release/blockit-eval.exe run --int8 --dev             # the normal gate and the dev gate together
```

`--dev DIR` / `dev DIR` reads another folder. **DEV GATE** fails if any frame
the baseline let through blocks now (`data/dev_baseline.json`, local, file
names only). A threshold or model change ships only if both `run` and the dev
gate pass. Frames that blocked on text, a title or a site show in "by signal"
but can't be fixed by pixel changes.

## 4. int8 (smaller RAM)

```powershell
tools/.venv/Scripts/python -I tools/models/quantize.py --calib tools/eval/data/calib
target/release/blockit-eval.exe run --int8
```

Only keep int8 if its recall/FPR match fp32.
