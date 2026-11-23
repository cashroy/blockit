# Block it — Roadmap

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
- ☐ **S3 Overlay**: click-through topmost overlay excluded from capture, block card in house style, blur region, close-tab action, hysteresis.
  > _Prompt:_ "Block it S3: read CLAUDE.md, docs/ROADMAP.md (S2 notes) and docs/ARCHITECTURE.md, then do milestone S3: overlay."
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
