# block it — Roadmap

One session ≈ one milestone. Start each new session with the prompt shown, so it picks up where the last one stopped.

Status key: ☐ not started · ◐ in progress · ☑ done

Full notes, measurements and old prompts for finished milestones are in `docs/HISTORY.md`. Don't read it up front: open it (or grep it) only when a task touches that area.

## Done (S0–S12)
- ☑ **S0 Research + plan**: research, architecture, theme, workspace.
- ☑ **S1 Toolchain + skeleton** (2026-11-24): Rust MSVC + VS 2022 Build Tools + Node, Cargo workspace, `blockit-core` config/IPC/Argon2id/OS traits.
- ☑ **S2 Context + text detection** (2026-11-24): `blockit-detect` normalize/text/domain/context; agent's Windows `ContextSource` + event-driven watcher.
- ☑ **S3 Overlay** (2026-11-24): hysteresis, per-window verdicts, veil + block card (Direct2D, excluded from capture).
- ☑ **S4 Screen capture + change gate** (2026-11-24): DXGI duplication per monitor, GPU downscale, `ChangeGate`.
- ☑ **S5 Eval harness + image model** (2026-11-25): ONNX pipeline (GantMan classifier + NudeNet detector, int8), `tools/eval`, provisional gate (FPR only).
- ☑ **S6 Feed tiling + recall counter + OCR spike** (2026-11-25): feed thumbnails at their own scale, clean-crop cache, local recall counter, Windows OCR works.
- ☑ **S7 Performance pass + Game mode** (2026-11-25): game mode, stream mode, OCR wired in, motion deferral, battery mode, self-throttle.
- ☑ **S8 Service + IPC** (2026-11-26): LocalSystem service, named pipe, per-session agent launch, watchdog, events, real install verified.
- ☑ **S9 Password + settings app** (2026-11-26): Tauri `blockit.exe`, Argon2id, DPAPI-sealed config, lockout, pause.
- ☑ **S10 DNS / SafeSearch / browser policies** (2026-11-26): hosts SafeSearch, family DNS, DoH/incognito policies, re-applied on change.
- ☑ **S11 Installer + uninstall gate** (2026-11-28): WiX MSI, locked ACLs, password/token-gated uninstall through the service; game guard (pixels never block a fullscreen game alone).
- ☑ **S12 Supabase schema + auth** (2026-11-28): `supabase/` migrations, RLS, device registration (anonymous sign-in), pairing code, quotes, verse picks (refs only), S13 command/event tables; 22 RLS tests on PGlite. **No real project linked yet.**

## Still open from S0–S12 (read this; details in HISTORY)
**Rules + conventions**
- Deps are pinned exactly in root `[workspace.dependencies]` (add there first); cargo warns on unused deps, so add a dep only in the session that uses it. `windows` crate `=0.62.2` features live there too.
- Logs never contain titles, URLs or screen text. Budget counts **working set**.
- **License not chosen**: ask the owner before the repo goes public (S17).
- Fonts: no LT Superior files in `design/fonts/` yet (UI falls back to Segoe UI); drop them in and `build.rs` embeds them.
- Any change to `image/blocks.rs` must re-run the full COCO gate (~25 min) and `_smoke`; `_runs/coco600` is a 4-min first check.

**Testing tips**
- An idle desktop doesn't scan: measure with the scroll-and-pause feed (`target\s8test\feed.ps1`, git-ignored). Desktop duplication gives no frames while the monitor is off.
- `--console` service data: `%LOCALAPPDATA%\blockit\service` (sealed test config, password `hunter22`). MSI install fails over a dev `blockit-service install`: run the dev uninstall first. To swap a rebuilt agent under a running service, rename the running exe, build, kill the agent.
- Elevated test scripts live in `target\s1Xtest\` (git-ignored; the S11 ones are also in the private release `models-1` as `s11test-scripts.zip`). Batch elevated steps into one UAC prompt: the owner is often away from the PC.

**For S13 (remote)**
- "Ask to unblock" button exists but is off (`CardText::show_unblock_request`); `TemporaryAllow` is received but ignored; block events carry no domain yet (`reporting.include_domains`).
- Write `remote.uninstall_token` (hash + expiry) when a partner issues one. Send `uninstall_started` before the uninstall purge deletes `%ProgramData%\blockit`.
- Forgot-password has no local reset on purpose: the partner "reset local password" command is the only path.
- Tamper alerts rely on gaps: check `SERVICE_CONTROL_SHUTDOWN` records `service_stop` (a reboot once left none).
- **Supabase not linked yet** (owner step, `supabase/README.md`): free project, Anonymous + Email sign-in on, `supabase link` + `db push`, then the RLS tests with `DATABASE_URL`. Migrations were only tested on PGlite with an `auth` shim (Docker isn't installed), so the first real push may show Supabase-only differences.
- Add `commands` (and `partnerships`, for unpair) to the `supabase_realtime` publication in an S13 migration.
- `commands.signature` exists but nothing fills or checks it; the device must ignore expired rows and `seq <= remote.last_command_seq`. Partner keys (WebAuthn) come in S14b.
- Uninstall token: the dashboard makes the token and sends only `{hash: $argon2id$…, expires_at_ms}` (`issue_command` enforces it); the device stores it as `remote.uninstall_token`.
- Tamper cron: flag devices with `last_seen_at` older than 30 min (previously online) and `service_stop`/`service_start` gaps.
- A device can't drop a partner (no RLS path): add an audited RPC that tells the partner.
- `devices.public_key` = base64 Ed25519: generate it in `blockit-cloud` at registration and keep the private key in DPAPI. The app must ignore verse refs not in its embedded WEB set.

**For S15 / S16 (accuracy)**
- **False positives are the main real-world problem** (~0.45% per image at Standard; a feed re-tests the same photo; the Claude app once scored 0.4). S16's own model is the fix; until then consider a higher pixel threshold for non-browser apps.
- int8 was calibrated on normal images only (drops scores on explicit content). Recall is unmeasured (LSPD set: request via its authors, non-profit research only).
- Recall counter is local (`RecallCounts`); S15 shows it. The app's Quotes page is a stub.
- Parent mode: anyone with the password can pause (hiding Pause from a child is open).

**Not verified / not covered yet**
- Chrome/Firefox/Brave address bars (only Edge tested); `chrome://policy` / `edge://policy`; exclusive-fullscreen games + the minimise path; battery mode on a laptop; Game Bar recording detection; multi-monitor game checks; rotated monitors.
- Opera/Vivaldi policies, browser VPNs, VPN adapter DNS, Windows 11 system DoH. Family DNS also lands on virtual adapters (ZeroTier). UIA can't read elevated windows (needs `uiAccess` once signed).
- Ideas: skip OCR for a foreground window with > 1,000 chars of UIA text; `D3D11_MAP_FLAG_DO_NOT_WAIT` readback; check session state before relaunching the agent at log off.

## Phase 3 — Accounts & remote
- ☐ **S13 Remote commands + heartbeats**: realtime/poll, signed one-time commands, tamper alerts.
  > _Prompt:_ "block it S13: read CLAUDE.md, docs/ROADMAP.md (Still open, For S13) and docs/ARCHITECTURE.md (Accounts & remote model, Supabase schema (S12)). First, set up Supabase for me: if no project is linked yet, open supabase.com in the built-in browser (or run `supabase login`) and wait while I sign in myself. Then do the rest: I approve creating one FREE-tier Supabase project named "blockit" (say the region you pick first; stop and ask if anything would cost money or needs a card). I'll type or save the database password myself in the dashboard; don't type it. Link it with the Supabase CLI, push the migrations in supabase/, turn on anonymous sign-ins, run the RLS tests against it, and keep only the project URL and anon key in the repo (never the service_role key or the DB password). Then build S13 Remote commands + heartbeats in blockit-cloud + the service: device registration (anonymous sign-in, Ed25519 key in DPAPI), pairing code on screen, heartbeat every 5 min, Realtime with 60 s poll fallback, seq/expiry checks, acks, uninstall token delivery, tamper events and the tamper cron. Keep the background budget and the privacy rule."
- ☐ **S14 Website + partner dashboard**: static site on Cloudflare Pages (landing page + login + dashboard), phone-friendly, house style, approve/deny unblock requests, pause, uninstall token, **add/edit/delete card quotes** (text + author), **pick Bible verses from the indexed set** when the user turned them on (see S15). Self mode and Parent mode wording. **Installable PWA** (manifest, service worker, offline queue).
- ☐ **S14b Web app lock + push**: WebAuthn passkeys (Face ID / Touch ID / fingerprint), PIN fallback with server-side check + lockout, fresh biometric check on sensitive actions (Edge Function verify), Web Push for unblock requests and tamper alerts.

## Phase 4 — Polish & extras
- ☐ **S15 Streaks + urge support screen**, stats page, weekly report to partner, **quotes on the block card**, **"I'm struggling" button** (quotes), **optional Bible verses**.
  > **Owner request (2026-11-28, revised): an "I'm struggling right now" button, quotes only (no videos for now).** In the app (and on the block card / tray), one tap opens a calm support screen with a quote: a partner/parent quote if any exist (same 50% rule and no-repeat as the card), otherwise a built-in one; always works offline. Optionally tell the partner "they pressed I'm struggling" (count/timestamp only; the user can turn it off in Self mode). Budget: nothing runs until the button is pressed. **Videos dropped by the owner 2026-11-28** (partner-uploaded clips and curated YouTube were considered; if they come back: Supabase free storage is 1 GB total, R2 needs a card, YouTube embeds show related videos; ask first).
  > **Owner request (2026-11-28): Bible verse option.** An on/off choice in first-run setup (and later in settings, behind the password like other settings), **off by default**. When on, the built-in pack also includes Bible verses, and partners/parents can **pick verses from an indexed built-in set** on the dashboard (search by book/topic; they can't type free text into a verse). Shown as `"verse text" — Book Chapter:Verse`, and a partner-picked one adds `— Partner name` (e.g. `"…" — 1 Corinthians 10:13 — Mum`). Use a **public-domain translation** (World English Bible; KJV optional, but it's crown copyright in the UK), embedded like the quote pack (a few hundred verses on temptation, strength, hope; ≈100 KB extra at most). Verses obey the same ≈200-char cap (pick short ones, or split). Applies to the block card quotes and the "I'm struggling" screen. S12 stores partner picks as verse references (not text); S14 adds the picker.
  > **Owner request (2026-11-26): a quote on every block card.** Shown as `"…" — Author`. A large built-in pack (hundreds+, short, encouraging, no religious/political slant unless the owner says so; public-domain or clearly attributed) embedded in the agent like the lists. Parents/partners add their own on the dashboard (S14); they sync to the device and are cached in the config, so they work offline. When any partner quotes exist, **50% of cards show a partner quote**, otherwise a built-in one; don't repeat the last few. Cap length (≈200 chars) so the card layout holds. Self mode with no partner: the user can add their own in the settings app (S9 page can be stubbed). Budget: the pack is text only, keep it under ~100 KB.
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
- **Owner decision 2026-11-28: no custom domain for now.** Website on the free `*.pages.dev` address (aim for `blockit.pages.dev`); alerts go by **web push** (S14b), not email. Email needs a domain whose DNS we control (Resend sending, Cloudflare Email Routing receiving): if the owner later gets a free `cashroy.eu.org` (slow approval) or similar, add it then. Supabase's built-in auth email is test-only (few per hour, team addresses only), so partner login should not depend on email until then (passkey / magic link while testing).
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
- Quotes on the block card: big built-in pack + partner-written ones (50% chance when present)
- Streak counter + "urge" screen (breathing timer, reasons you wrote, call-partner button)
- Weekly partner summary (counts only, never images)
- "False block" report to improve lists locally
- Multi-monitor support
