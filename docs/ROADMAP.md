# Block it — Roadmap

One session ≈ one milestone. Start each new session with the prompt shown, so it picks up from here without re-reading everything.

Status key: ☐ not started · ◐ in progress · ☑ done

## Phase 0 — Foundations
- ☑ **S0 Research + plan** (this session): research, architecture, theme, workspace.
- ☐ **S1 Toolchain + skeleton**: install Rust + Node, Cargo workspace with all crates compiling, `blockit-core` config schema, CI-less `cargo test` passing, git first commit.
  > _Prompt:_ "Block it S1: read docs/ROADMAP.md + ARCHITECTURE.md, set up the toolchain and Cargo workspace skeleton."

## Phase 1 — It blocks things (local only)
- ☐ **S2 Context + text detection**: foreground window/title/process watcher, browser URL via UI Automation, UIA text reader, text scorer + starter term/domain lists, unit tests.
- ☐ **S3 Overlay**: click-through topmost overlay excluded from capture, block card in house style, blur region, close-tab action, hysteresis.
- ☐ **S4 Screen capture + change gate**: DXGI duplication, dirty rects, GPU downscale, CPU/RAM measurements.
- ☐ **S5 Eval harness + image model**: build `tools/eval` (recall per incident, FPR, ms/frame, RAM), assemble the eval set, convert GantMan nsfw_model → ONNX int8, add NudeNet confirm stage + tiling + temporal voting, wire into agent, DirectML toggle, benchmark on RX 560 / Ryzen 3300X. **Gate: recall ≥ 99%, FPR ≤ 1%.**
- ☐ **S6 OCR**: Windows.Media.Ocr spike (package-identity check) on changed regions; fallback plan if blocked.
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
- Name: **"Block it."** (red dot). The owner will supply the icon later.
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
