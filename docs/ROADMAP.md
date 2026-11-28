# block it — Roadmap

One session ≈ one milestone. Start each new session with the prompt shown, so it picks up where the last one stopped.

Status key: ☐ not started · ◐ in progress · ☑ done

Full notes, measurements and old prompts for finished milestones are in `docs/HISTORY.md`. Don't read it up front: open it (or grep it) only when a task touches that area.

## Done (S0–S13)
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
- ☑ **S12 Supabase schema + auth** (2026-11-28): `supabase/` migrations, RLS, device registration (anonymous sign-in), pairing code, quotes, verse picks (refs only), S13 command/event tables; 22 RLS tests on PGlite.
- ☑ **S13 Remote commands + heartbeats** (2026-11-28): hosted project `blockit` (London, free) linked + migrated; device registration, pairing code on screen, 5-min check-in, Realtime + 60 s poll, seq/expiry checks, acks, uninstall token, tamper events + pg_cron sweep; 27 RLS tests pass on the hosted DB; live-tested.

## Still open from S0–S13 (read this; details in HISTORY)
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

**Backend (S13+)**
- Hosted project `blockit`, ref `xpjfgvqxryvtzpinhrbs` (London, free, org `cashroy`); public URL + publishable key in `supabase/project.json`. How to push migrations and run the RLS tests against it (CLI login role, no DB password, Supabase CA): `supabase/README.md`. The CLI is logged in on the desktop PC only (the Surface needs its own `supabase login`).
- `npx` is blocked by PowerShell's execution policy here: use `npx.cmd`. `supabase login` needs a real terminal (Terminal panel tab), not the Bash tool.
- Live test tool: dev service `--console --no-launch` + `cargo run -p blockit-core --example pipe_ui -- '{"type":"unlock","password":"hunter22"}' '{"type":"enable_remote","device_name":"x"}' …`; play the partner with SQL through the Management API (claims as in `supabase/tests`). Delete test auth users afterwards.

**For S14 / S14b (dashboard)**
- Partners use `claim_pairing_code`, `issue_command` (payloads: `pause {minutes 1–240}`, `resume`, `set_strictness {strictness}`, `add_allow {app?: "x.exe", domain?}`, `uninstall_token`/`reset_password {hash: $argon2id$…, expires_at_ms}`), read `devices`, `device_events` (`kind` + `detail` words, see ARCHITECTURE "Remote sync"), `partner_notices`; Realtime on `commands` and `partnerships`.
- Command **signatures**: the device verifies `keys::command_message` (Ed25519, base64) whenever it knows the issuing partner's key; partner keys don't exist yet, so S14b must add a partner-key table, sign on the phone, and have the device fetch the keys (then require signatures).
- Tamper alerts are rows only (`tamper/silent`, `tamper/service_gap`, `service_stop/stop`, `protection_off/*`, `uninstall_started`); Web Push comes with S14b. A sleeping laptop whose `service_stop/sleep` upload didn't get out before the network dropped gets a `silent` flag (the late sleep event explains it).
- Unblock requests: the card's button is still off (`CardText::show_unblock_request`), so the device rejects `approve_unblock` ("not on yet") and no-ops `deny_unblock`; `TemporaryAllow` is still ignored by the agent; block events carry no domain yet.
- Lost sign-in (refresh token refused): the app says to turn online features off/on and pair again (new device row). Device-key re-auth could fix this later.

**Not verified (S13)**
- The last upload as the service stops (shutdown/uninstall) and sleep/wake events were not tested live (no graceful stop of a background console process; needs the installed service: one UAC run). The disable path that uses the same upload code was.
- Final flush uses 3 s timeouts; Windows may give a stopping service less at shutdown.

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
- ☐ **S14 Website + partner dashboard**: static site on Cloudflare Pages (landing page + login + dashboard), **email + password accounts with optional passkeys for quick sign-in** (owner decision 2026-11-28, see below), phone-friendly, house style, approve/deny unblock requests, pause, uninstall token, **add/edit/delete card quotes** (text + author), **pick Bible verses from the indexed set** when the user turned them on (see S15). Self mode and Parent mode wording. **Installable PWA** (manifest, service worker, offline queue).
  > _Prompt:_ "block it S14: read CLAUDE.md, docs/ROADMAP.md (Still open: Backend, For S14 / S14b) and docs/ARCHITECTURE.md (Remote sync (S13), Web app). Build S14 Website + partner dashboard in apps/partner-web: a static, phone-friendly PWA in the house style (design/theme.css) for Cloudflare Pages, using the hosted Supabase project in supabase/project.json (publishable key only). Partner accounts (owner decision 2026-11-28, revised): normal Supabase **email + password** sign-up/sign-in (partners stay auth.users rows, so S12/S13 RLS on auth.uid() is unchanged), plus an optional **"Add a passkey"** in account settings (Face ID / Touch ID / fingerprint / Windows Hello; several per account, list + remove) so later sign-ins are one tap; the passkey is verified by a Supabase Edge Function (free) that issues a normal Supabase session; password always still works. Domain + email (owner decision 2026-11-29): the site is served at a free **dpdns.org** subdomain (e.g. `blockit.dpdns.org`, registered by the owner at domain.digitalplat.org, nameservers pointed at Cloudflare, added as a Pages custom domain), and auth email goes through **Resend** (free, 100/day) set as Supabase custom SMTP from a sending subdomain (e.g. `no-reply@mail.blockit.dpdns.org`; SPF/DKIM/MX + `_dmarc p=none` records as DNS-only), so **email confirmation and normal "forgot password" emails are on**; set the Supabase auth email rate limit to fit Resend's cap and update Site URL + redirect URLs. Walk the owner through the sign-ups and DNS (they type all passwords/keys; the Resend key lives only in Supabase, never in the repo). If the domain isn't ready yet, build against *.pages.dev with confirmation off and a one-line switch to turn it on. Keep a one-time recovery code at sign-up as a backup to email reset (only its hash stored). Lockout on repeated failures, migrations + RLS tests for the passkey tables. **Keep the site's address in one config value** (site URL, passkey RP ID, redirect URLs, links the desktop app shows) so moving to a paid domain later (planned: `cashroy.uk`) is a config change + new DNS/Resend/Supabase settings; then passkeys and web-push permissions must be re-added by users (passwords keep working), and the old address should redirect for a while. The site then offers: claim a pairing code, see paired devices with their status and events (blocks, tamper alerts, pauses), pause/resume, change strictness, issue an uninstall token or a password reset (made on the phone, only the Argon2id hash is sent), add/edit/delete card quotes, pick Bible verses from the indexed set when the device has them on, Self/Parent wording, manifest + service worker + offline queue. Ask me before deploying anything to Cloudflare (the repo is private: deploy only the built static files). Keep the privacy rule."
- ☐ **S14b Web app lock + push**: app lock reusing S14's passkeys (Face ID / Touch ID / fingerprint), PIN fallback with server-side check + lockout, fresh biometric check on sensitive actions (Edge Function verify), Web Push for unblock requests and tamper alerts.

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
- **Owner decision 2026-11-29: free dpdns.org domain for now.** Website at a free `*.dpdns.org` subdomain on Cloudflare Pages (DNS on Cloudflare), auth email via Resend as Supabase custom SMTP (confirmation + password reset on); alerts by **web push** (S14b). Avoid us.kg (suspended) and spam-prone TLDs (.xyz/.top/.party/.online). Later, once there are real users, move to a paid domain (`cashroy.uk`, ≈$5.30 USD/yr at Cloudflare): config change + re-add passkeys/push. Fallback if dpdns stalls: *.pages.dev + Gmail SMTP (app password).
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
