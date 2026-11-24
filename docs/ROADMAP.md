# block it — Roadmap

One session ≈ one milestone. Start each new session with the prompt shown, so it picks up from here without re-reading everything.

Status key: ☐ not started · ◐ in progress · ☑ done

## Phase 0 — Foundations
- ☑ **S0 Research + plan** (this session): research, architecture, theme, workspace.
- ☑ **S1 Toolchain + skeleton** (2026-11-24): Rust 1.100 stable MSVC + VS 2022 Build Tools (C++ workload) + Node 26.13; Cargo workspace with all 6 crates; `blockit-core` config schema, IPC messages + framing, Argon2id hash/verify, OS traits; 19 tests passing, no warnings (build, release, clippy).
  > **Notes for S2+:**
  > - Versions are pinned exactly (`=x.y.z`) in root `[workspace.dependencies]`; crates use `{ workspace = true }`. Add new deps there first.
  > - This cargo warns on **unused dependencies** (crate and workspace level). Only add a dep (incl. `blockit-capture` → agent, `blockit-cloud` → service, and their `[workspace.dependencies]` path entries) in the session that first uses it.
  > - Release profile: opt-level 3 (CPU budget beats size), fat LTO, codegen-units 1, strip, panic=unwind (service survives a panicking worker). Release bins are ~115 KB now.
  > - OS traits live in `blockit_core::platform`: `ScreenCapture`, `Overlay`, `Ocr`, `ContextSource` (foreground window, URL, UIA text), `SecretStore` (DPAPI), `SystemState`. S2 implements `ContextSource` for Windows in `blockit-agent` (add the `windows` crate, pin `=0.62.2` or newer at the time).
  > - Config: JSON, `#[serde(default)]` everywhere, `CONFIG_VERSION = 1`. Schedules can only *raise* strictness. Allowlist domains match subdomains, and never override the adult-domain blocklist (S2 decision engine must honour this).
  > - IPC: `u32` LE length + JSON, 1 MiB max, `PROTOCOL_VERSION = 1`. Config is sent as `Config::without_secrets()`.
  > - **License not chosen yet.** Ask the owner before the repo goes public (S17).
  > - `apps/desktop`, `apps/partner-web`, `tools/`, `models/MODELS.md` are placeholders only.

## Phase 1 — It blocks things (local only)
- ☑ **S2 Context + text detection** (2026-11-24): `blockit-detect` has `normalize` (homoglyphs, full-width/maths letters, zero-width chars, leet, `p.o.r.n`, stretched letters), `text` (weighted term scorer, phrases, glued/split words, capped context negatives, length damping, thresholds per strictness), `domain` (address-bar URL parser, adult-domain + TLD blocklist), `context` (stages A–C → `Hit`). Agent: Windows `ContextSource` (Win32 foreground/exe/UWP/fullscreen, UIA address bar + visible text), event-driven watcher, OS-independent `Agent` loop. 45 tests, clippy clean. **Measured** (release, Edge in front, 90 s): 0.026% CPU, 11.4 MB working set; UIA text read avg 46 ms, first URL lookup 45 ms then cached ~0 ms.
  > **Notes for S3+:**
  > - Lists: `crates/blockit-detect/lists/terms.txt` (format in its header) and `domains.txt`, embedded with `include_str!`. Starter weights/thresholds only: S5's eval harness must tune them (`text::Thresholds`). Compressed, updatable list files are still to do (S10 or with the service).
  > - Rules kept: blocklisted domain blocks at every strictness, in allowlisted apps too, and can't be allowlisted. Allowlisted app/domain skips title + UIA text (and later pixels). URL host words → `AdultDomain`; search queries/paths → `ExplicitText` via `BrowserUrl`.
  > - Agent flow: `win::watcher::run` = one thread with a message loop: `SetWinEventHook` foreground hook + a name-change hook scoped to the foreground pid only, 200 ms debounce, 1 s thread-timer poll. `agent::Agent` returns `Transition::{Blocked, Cleared}` instantly (no hysteresis yet: S3 adds it and drives the overlay from these transitions). UIA text: read on change, again after 1.5 s, then every 10 s; skipped for fullscreen non-browser apps.
  > - Logs never contain titles/URLs/text. `blockit-agent --probe [secs]` prints one reading (incl. title/URL, local only) for debugging; `--verbose` logs CPU/RAM every 60 s; `--config FILE` until IPC exists (S8).
  > - Not yet verified: Chrome/Firefox/Brave address bars (assumes the first UIA Edit is the omnibox; only Edge tested). UIA can't read elevated windows from a non-elevated agent (UIPI); fix via `uiAccess` manifest when signed + installed in Program Files (S11). Querying Chrome's UIA tree turns on its accessibility mode, which costs Chrome some CPU: measure in S7.
  > - `windows` crate `=0.62.2` features live in root `[workspace.dependencies]`; add new features there. `VARIANT` has no `From` impls in 0.62 (see `win/context.rs::i4`).
- ☑ **S3 Overlay** (2026-11-24): `blockit-detect::hysteresis` (N positives to block, M clean reads + hold time to clear; `CONTEXT` = 1 / 2 / 1 s). Agent tracks a verdict per window (`WindowId` now in `ForegroundInfo`): a blocked window stays covered after you switch away, and is only uncovered once it's in front and reads clean, or when it closes. `Overlay` trait reworked (`Cover::{Blur, BlockCard{window, browser, text}}`, `refresh`, `close`, `take_events`). Windows backend `win/overlay.rs`: per blocked window a click-through **veil** (layered + `WS_EX_TRANSPARENT`, solid `--tint`, window region = the target's DWM frame minus normal windows above it) + an interactive **card** (Direct2D/DirectWrite, house style, `WS_EX_NOACTIVATE`, hover states, hand cursor). Both topmost and `WDA_EXCLUDEFROMCAPTURE`. Card buttons: **Close tab** (Ctrl+W, only if that window is in front) / **Hide window** (minimise) for non-browsers; `protection.close_tab` closes at once. Process is per-monitor DPI aware v2. `--demo [secs] [--show-in-capture]` for looking at it. 50 tests, clippy clean. **Measured** (release): covered-window steady state 0.020% CPU, 23.9 MB working set / 10 MB private (D2D+DWrite load on the first card); demo peak 20 MB. Verified by screen grab: overlay invisible to BitBlt capture; end-to-end: Notepad "gangbang.txt" blocked → real click on Hide window minimised it; Edge local page with explicit title → Close tab closed it.
  > **Notes for S4+:**
  > - **Capture exclusion gotcha:** `SetWindowDisplayAffinity` fails with `0x80070008` on `UpdateLayeredWindow` windows. So the card is a plain window painting a cached DIB on `WM_PAINT` (corners filled with the tint). Don't make it per-pixel-alpha again. S4 should still confirm DXGI duplication doesn't see the overlay (BitBlt already doesn't).
  > - "Blur" never shows the pixels underneath (opaque tint) on purpose: even a heavy blur leaks outlines. S5 feeds `Cover::Blur(rect)` from detector boxes (screen coords, physical px). Today nothing emits Blur outside `--demo`.
  > - Uncover rule is conservative: windows above the target only cut a hole in the veil if they're normal (not topmost/layered/transparent/tool/owned by the target), so a transparent overlay can't be used to peek through.
  > - Geometry follows via: foreground + move/size + minimise hooks (system-wide, rare), a LOCATIONCHANGE hook scoped to blocked windows' pids, and the 1 s poll. All post `WM_APP_GEOMETRY` (coalesced). Window procs only queue input (`WM_APP_INPUT`); the loop handles it, so there's no re-entrant state.
  > - Fonts: no LT Superior files in `design/fonts/` yet, so the card uses Segoe UI (Black/Bold weights look close). Drop `LTSuperior-*.ttf` into `design/fonts/` (dev) or `fonts/` next to the exe and it's picked up (family name "LT Superior" assumed, untested).
  > - "Ask to unblock" button exists (`CardText::show_unblock_request`) but is off until S13 wires partners. `OverlayEvent::UnblockRequested` is logged only.
  > - Exclusive-fullscreen DirectX games can't show a topmost window over them (flip-model/borderless can). Handle it in S7 (Game mode): minimise or drop to desktop.
- ☑ **S4 Screen capture + change gate** (2026-11-24): `blockit-capture::win::DxgiCapture` (DXGI Desktop Duplication per monitor, one D3D11 device per GPU, `DuplicateOutput1` with BGRA, fallback `DuplicateOutput`; skips pointer-only updates; dirty + move rects → screen coords; **GPU downscale** = copy into a mipmapped texture + `GenerateMips`, read back only the first mip ≤ `max_width` (default 1024 → 960×540 for 1080p); `Lost` drops and recreates the duplication). `gate::ChangeGate` (pure): luma diff in 16 px cells, only inside dirty rects; 8-connected changed cells → `Region { thumb, screen, cells, image }`; `image` = ≥ 3 cells both ways (≈ 96 screen px) → pixel classifier, any region → OCR candidate. `Scanner` polls all monitors through their gates. Agent: `--capture-bench [SECS] [--interval MS] [--max-width PX]` (headless), `--capture-check` (overlay vs DXGI). `Frame` gained `bounds`; `Usage` reports private MB. 61 tests, clippy clean. **Measured** (release, 1080p, RX 560, poll every 500 ms, 90 s with a game/video open so the screen changed constantly): **0.054% CPU**, **18.9 MB working set / 30.8 MB private** (mostly the GPU driver), poll with a frame avg 14 ms (max 74; mostly waiting on the GPU readback, not CPU), empty poll 0.07 ms. DXGI reported 100% dirty on every frame here; the gate cut that to the ~43% that really changed.
  > **Notes for S5+:**
  > - **Not verified yet (the owner runs it later; it flashes a small box on screen for ~2 s):** `target
eleaselockit-agent.exe --capture-check` should print `PASS` (control: un-excluded overlay seen ~100%, excluded ~0%). S3 already confirmed BitBlt can't see the overlay.
  > - Hook S5 onto `Scanner::poll(Duration::ZERO, |frame, outcome| ...)`: run the classifier only if `outcome.pass_pixels()`, on `outcome.image_regions()` (biggest first; `thumb` coords index into `frame.image`, BGRA, `stride` = w*4) plus a whole-screen pass. After a verdict change call `Scanner::reset` so the next frame is scanned in full. The scan thread isn't started in the normal watch loop yet (nothing would use it); S5 starts it next to the watcher thread.
  > - Bench: 1.9 frames/s at 500 ms polls. GPU readback blocks the scan thread for ~10-20 ms; if S7 needs it, map with `D3D11_MAP_FLAG_DO_NOT_WAIT` and read the frame on the next poll.
  > - RAM: capture alone is ~19 MB working set (d3d11 + AMD driver DLLs). Agent total (S2/S3 ~11-24 MB + this + ONNX in S5) must stay < 60 MB: measure everything together in S5.
  > - Not handled: rotated monitors (the image is unrotated, the bounds are rotated) and DRM video (DXGI gives black; fine, URL/title checks still apply). Game mode (S7) should drop the duplication entirely, since duplication can stop a fullscreen game from using independent flip.
  > - Thumbnail scale is a power of two (`max_width` picks the mip level). For tiling small feed images S5 may want full res (`--max-width 1920`) on regions only; benchmark before changing the default.
- ☑ **S5 Eval harness + image model** (2026-11-24, code; RAM 2026-11-25; **provisional gate passed 2026-11-25, recall not measured**): `blockit-detect::image` = `prep` (BGRA crop → RGB tensor, area-filter down / bilinear up, NHWC + NCHW, letterbox), `plan` (tiling: square crop per changed image region, long strips cut into squares, whole-frame squares only when ≥ 40% changed or no regions, IoU dedupe, max 6 crops), `score` (GantMan 5-class scores, NudeNet YOLOv8 parse + NMS, explicit detector classes per strictness tier, cascade `judge` → Clean/Weak/Positive, `Voter` 2-of-3 for weak scans), `model` (`ort` 2.0.0-rc.15 `load-dynamic` from our own `onnxruntime.dll` 1.24.4 DirectML build, never System32's; 1 thread, no spinning; DirectML toggle with CPU fallback; lazy detector freed after 60 s idle; `Pipeline::scan`). Agent: `win/pixels.rs` scan thread (DXGI → gate → pipeline every 500 ms → window under each crop/box via z-order `EnumWindows` → `PixelObs` posted as `WM_APP_PIXELS`); `Agent::on_pixels` = per-window voter + own `PIXEL_HYSTERESIS` (block at once, clear after 3 clean scans + 3 s), forced rescans every 1 s while a pixel block is up; pixel and context verdicts never clear each other. **Opt-in: `blockit-agent --pixels [--gpu] [--fp32]`** until the gate passes. `tools/eval` = `blockit-eval run|bench|collect` (synthetic 1920×1080 screens in 3 placements, 2× box downscale like the DXGI mip, real `ChangeGate`, record once then replay any thresholds; grid-search tuning per strictness; exit 0 on PASS). `tools/models/` = `setup.py` (fetch + SHA-256 + convert), `convert_gantman.py`, `quantize.py`, pinned `requirements.txt`. 77 tests (workspace), clippy clean. **Measured** (3300X, RX 560): classifier 15–21 ms/crop, detector 26–36 ms (CPU, 1 thread); DirectML slower on the RX 560 (75/107 ms); worst case (screen changing every scan, 2 scans/s) 1.0% CPU classifier-only; agent `--pixels` idle 0.01% CPU, 52 MB (int8) / 62 MB (fp32), detector loaded +12–17 MB.
  > **S5 finish session (2026-11-25): RAM done, gate still blocked: `tools/eval/data/` did not exist**, so no calibration, no eval run, no tuned thresholds, pixels stay opt-in.
  > - **RAM: done.** The pixel thread trims the working set once after loading, after the detector loads and after it's freed (`win/pixels.rs::trim_working_set`). Measured with a window changing every scan (detector loaded, int8): **36 MB working set** (was 71), idle 23.5 MB, start-up peak 45 MB; CPU unchanged. fp32 is still 60-62 MB worst case, so **ship int8 only** (if int8 passes the gate). Private bytes stay ~71 MB (trimmed pages sit in the page file). Full table + what didn't help in `models/MODELS.md`. `--eager-detector` loads the detector at start for measuring.
  > - Small changes: `DirectML.dll` only loaded with `--gpu`; D3D11 device is single-threaded with no driver worker thread; `Pipeline::trim` returns whether it freed the detector.
  > - Measuring tip: an idle desktop doesn't scan, so idle readings hide the peak. Run a window that animates image-sized blobs (≥ 3×3 gate cells) while sampling the agent; `--capture-bench` should show ~100% pixel-pass.
  > **S5 gate session (2026-11-25): provisional gate, pixels on by default.** Owner decision: no explicit eval set (the owner won't collect or view one), so option A: FPR measured here, recall not measured (CLAUDE.md + ARCHITECTURE updated). Numbers in `models/MODELS.md` "Provisional gate".
  > - Data (git-ignored, local only): `tools/eval/data/normal/coco` (4,700 COCO val2017, CC-BY), `calib/` (300 other COCO), `normal/screens` (35 of the owner's everyday screens), `_smoke/explicit/reddit_screens` (20 real NSFW-feed screens the collector caught; smoke test only, not part of the gate), `_runs/coco` = junction to `normal/coco` for COCO-only runs.
  > - `blockit-eval`: provisional mode (no `explicit/` → FPR only, `tune_fpr_only` only ever raises thresholds), `trials_*.json` written per run, new `compare A.json B.json` (int8 vs fp32 drift).
  > - Result: built-in Standard FPR fp32 0.33%, **int8 0.42%** (shipped). Thresholds unchanged (nothing needed raising). Agent default (pixels on, int8): 27 MB peak working set, 0.7% CPU under constant change.
  > - Config: `performance.pixel_scan` (default true) is the kill-switch; agent `--no-pixels` / `--pixels` (force on).
  > - **Known gaps (fix before claiming much for pixels):**
  >   1. **Feed thumbnails are missed.** A full-screen feed becomes 2 whole-frame crops, thumbnails end up ~60 px in the 224² input: smoke test fp32 1/20, int8 0/20. Fix: find image-like sub-rectangles inside large changed regions (edges/flat-colour borders of the layout, or a grid of tiles at ~2× finer scale) and classify each at its own scale; re-run COCO FPR + smoke after. S6's OCR region work is a good place to share this.
  >   2. **int8 calibrated on normal images only** drops scores on real explicit content (0.74 → 0.27). Re-quantize with explicit calibration images if a set ever exists; meanwhile consider fp32 classifier + int8 detector if RAM allows (~+10 MB).
  >   3. Recall is unmeasured. A trusted person or an access-controlled academic set (LSPD: request to duypd@uit.edu.vn, non-profit research only) can supply `explicit/` later; then run the full gate.
- ☐ **S6 OCR**: Windows.Media.Ocr spike (package-identity check) on changed regions; fallback plan if blocked. Also fix S5 gap 1 (feed thumbnails at their own scale) since it shares the region work, and add the in-use recall counter.
  > **Plan (owner OK'd 2026-11-25, no LSPD request for now):**
  > 1. Feed tiling: `Pipeline::scan` only gets rects, so add a cheap pixel pass (e.g. `image/blocks.rs`: per 8 px cell luma/colour variance on the thumb → flat UI vs textured photo cells → connected components → image-like boxes ≥ `min_side`) and run it inside large changed regions / whole-frame scans; feed each box through `region_crops`. Watch `max_crops` (CPU) and text blocks (FPR). Check: `_smoke` should go well above 1/20; COCO Standard FPR must stay ≤ 1% (now 0.42% int8).
  > 2. In-use recall counter (privacy-safe, counts only): when a high-precision context hit (blocklisted `AdultDomain`) blocks a window, record whether pixels also flagged that window within N s. Keep `pixel_hits / domain_blocks` per strictness in local stats (later: weekly report). No URLs, titles or images stored. The overlay is capture-excluded, so pixels still see the page under it.
  > 3. Then the Windows.Media.Ocr spike.
  > _Prompt:_ "block it S6: read CLAUDE.md, docs/ROADMAP.md (S5 gate notes + S6 plan) and models/MODELS.md. Fix feed-thumbnail tiling and re-run the COCO FPR + _smoke checks, add the in-use recall counter, then do the Windows.Media.Ocr spike on changed regions."
- ☐ **S7 Performance pass + Game mode**: scheduler budgets, fullscreen/game detection, battery mode, self-throttle. Goal < 1% CPU avg.

## Phase 2 — It's hard to turn off
- ☐ **S8 Service + IPC**: Windows service, named pipe, agent launch per session, mutual watchdog.
- ☐ **S9 Password + settings app**: Tauri app in house style, Argon2id password, DPAPI config, settings pages.
- ☐ **S10 DNS / SafeSearch / browser policies**: hosts SafeSearch, family DNS, disable DoH + incognito policies, re-apply if changed.
- ☐ **S11 Installer + uninstall gate**: MSI, ACLs, service DACL, password/token uninstall.

## Phase 3 — Accounts & remote
- ☐ **S12 Supabase schema + auth**: tables, RLS policies, device registration, pairing code.
- ☐ **S13 Remote commands + heartbeats**: realtime/poll, signed one-time commands, tamper alerts.
- ☐ **S14 Website + partner dashboard**: static site on Cloudflare Pages (landing page + login + dashboard), phone-friendly, house style, approve/deny unblock requests, pause, uninstall token. Self mode and Parent mode wording. **Installable PWA** (manifest, service worker, offline queue).
- ☐ **S14b Web app lock + push**: WebAuthn passkeys (Face ID / Touch ID / fingerprint), PIN fallback with server-side check + lockout, fresh biometric check on sensitive actions (Edge Function verify), Web Push for unblock requests and tamper alerts.

## Phase 4 — Polish & extras
- ☐ **S15 Streaks + urge support screen**, stats page, weekly report to partner.
- ☐ **S16 Own small model**: fine-tune MobileNetV4-small (teacher-labelled), eval vs v1, swap if better.
- ☐ **S17 Release** (only when you say so): make repo public, SignPath signing, auto-update, link from cashroy.github.io, docs.

## Phase 5 — macOS
- ☐ **S18 macOS capture + OCR**: ScreenCaptureKit backend, Vision OCR, overlay window.
- ☐ **S19 macOS daemon + install**: launch daemon/agent, uninstall gate, notarisation.

## Decisions (2026-11-24)
- Audience: **both** — Self mode (optional partner) and Parent mode.
- **Open source, but the repo stays private until the owner says otherwise.** Don't publish, push publicly, or link it anywhere public.
- Platforms: Windows, then macOS.
- Backend: Supabase. Website: Cloudflare Pages (free, works with a private repo).
- Everything must stay on free tiers.
- Name: **"block it."**, all lowercase (red dot). Owner decision 2026-11-24. The owner will supply the icon later.
- Website is an installable phone web app, locked with Face ID / Touch ID and/or a PIN.

## Feature list
**Core (requested)**: screen-based detection in any app, offline, lightweight · password-locked settings · accounts · remote enable/bypass/allow · uninstall protection with password + remote override.

**Added**:
- Strictness levels (Relaxed / Standard / Strict) + per-app allowlist (e.g. art or medical apps)
- Unblock request button on the block screen → partner approves from phone
- Schedules (stricter at night)
- Game mode + battery mode
- Tamper alerts when a device goes silent
- SafeSearch + family DNS + browser DoH/incognito lockdown
- Streak counter + "urge" screen (breathing timer, reasons you wrote, call-partner button)
- Weekly partner summary (counts only, never images)
- "False block" report to improve lists locally
- Multi-monitor support
