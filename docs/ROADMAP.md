# block it — Roadmap

One session ≈ one milestone. Start each new session with the prompt shown, so it picks up where the last one stopped.

Status key: ☐ not started · ◐ in progress · ☑ done

Full notes, measurements and old prompts for finished milestones are in `docs/HISTORY.md`. Don't read it up front: open it (or grep it) only when a task touches that area.

## Done (S0–S14b)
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
- ☑ **S14 Website + partner dashboard** (2026-11-30): `apps/partner-web` PWA for parents and partners, email/password + passkeys (`auth-extra`) + recovery code, QR pairing, co-parent invites, offline queue, site address in `config/site.json`; 46 + 13 tests.
- ☑ **S14b Web app lock + push** (2026-12-01): signed commands (Ed25519 on the phone, PC requires them), "confirm it's you", app lock (passkey/PIN), Web Push, Delete my account, styled emails on our own links; live-tested on a phone.

## Still open from S0–S14b (read this; details in HISTORY)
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

**S14 website (do these first)**
- **Backend live (2026-11-30, owner OK):** migrations 05 + 06 pushed, `auth-extra` deployed (smoke test: unknown origin 403, preflight 204, `login-options` 200 with RP ID `blockit-app.pages.dev`, signed-in actions refuse without a session). **Website live (2026-11-30):** `https://blockit-app.pages.dev` (Pages project `blockit-app`, only `dist/` uploaded; headers/CSP verified, no console errors). Redeploy: `docs/SITE.md`. **Auth live (2026-11-30):** Site URL `https://blockit-app.pages.dev`, redirects `…/**` + `localhost:8788/**`, Confirm email off (fallback), min password 10 (set in the owner's Chrome; `supabase/config.toml` pulled from the live project and matches it). Live test passed: sign-up, recovery code, sign-out, sign-in, recovery-code reset through `auth-extra`; test user deleted.
- **Domain live (2026-11-30):** `https://blockit.dpdns.org` (DigitalPlat free slot, expires 2027-11-30, free renewal in the last 120 days; Cloudflare Free zone; Pages custom domain). `site_url` switched, function + site redeployed, Supabase Site URL + redirect added; `blockit-app.pages.dev` forwards (remove it from `previous_site_urls` and Supabase redirects in a few months). Email: Resend refuses dpdns.org, so the owner bought `cashroy.uk` (2026-12-01): Resend domain verified, Supabase SMTP on (sender `blockit@cashroy.uk`), rate limit 10/h. "Confirm email" **on** + `email_confirmations: true`, site + function redeployed (2026-12-01; the site shows "Email me a reset link"). Not verified: a real confirmation/reset email arriving (inbox vs spam). **Google sign-in live (2026-12-01)**: privacy page `/privacy` added (owner to review the wording; it gives `blockit@cashroy.uk` for deletion requests, which **doesn't receive mail yet**: set up Cloudflare Email Routing to the owner's inbox), Google Branding home page + privacy link, app **In production** (basic scopes, no logo: no review). Not verified: a real Google sign-in. Google's screen names `xpjfgvqxryvtzpinhrbs.supabase.co` (a Supabase custom domain to fix that is paid). **Site moved to `https://blockit.cashroy.uk` (2026-12-01)**; dpdns + pages.dev forward there (remove them from `previous_site_urls` and Supabase redirects in a few months; passkeys made on dpdns must be re-added). The custom-domain zones send `max-age=14400` (Cloudflare Browser Cache TTL 4 h) on `/app.js` etc.; the service worker now installs with `cache: 'reload'`, but first-time visitors can still get a stale `app.js` for up to 4 h after a deploy: set the zone's Browser Cache TTL to "Respect existing headers" (owner OK) or hash `app.js`. Cloudflare auto-injects its Web Analytics beacon on the zone; CSP blocks it (consider turning it off in the dashboard).
- Not verified live: pairing with a real PC, Realtime refresh (see also "After S14b").
- Password lockout is per phone + Supabase's IP limit only (server-side password hook is paid); consider Turnstile CAPTCHA (free) if abuse shows up.
- Uninstall token / temp password must be typed exactly (device checks `trim()` only, case-sensitive); a device-side uppercase normalise would be kinder.
- **"Continue with Google"** is live (see S14 in HISTORY); same-email accounts are linked by Supabase; new Google accounts pick parent/partner once. Not tested on a phone.
- QR pairing (owner request 2026-11-30) is in: the PC's pairing screen shows a QR of `<site>/app/#/pair/XXXX-XXXX` (drawn locally, `apps/desktop/ui/vendor/qrcode.js`), the phone's camera opens it, the code survives sign-in/sign-up (10 min), and the dashboard has an in-app scanner (BarcodeDetector, else jsQR) with typing as fallback. Co-parent invites (Parent mode only, 24 h, single use, QR + link + share) and the "Parents on this PC" list are in (migration 06). Self-mode partners are still added only from the PC, and still can't see each other (privacy); removing someone is done on the PC or by them leaving. Not tested on a real phone camera yet.
- Verse picker shows references + topics only; S15's embedded WEB pack must contain every entry of `data/verses/index.json` (and can add the text to the picker).

**After S14b (web app lock + push)**
- **The installed PC build predates S14b**: rebuild + reinstall the MSI (one UAC run) so the PC requires signed commands, then live-test a signed pause / uninstall token / replay refusal with a paired phone. Until then the old build accepts commands as before (the server already refuses unsigned ones).
- Partners use `issue_command(device, kind, payload, expires_ms, nonce, signature)` / `decide_unblock_request(…)` (signed, see ARCHITECTURE "Built in S14b"); payloads as before: `pause {minutes 1–240}`, `resume`, `set_strictness {strictness}`, `add_allow {app?: "x.exe", domain?}`, `uninstall_token`/`reset_password {hash: $argon2id$…, expires_at_ms}`. Sensitive kinds need a fresh check (5 min).
- Unblock requests: the card's button is still off (`CardText::show_unblock_request`), so the device rejects `approve_unblock` ("not on yet") and no-ops `deny_unblock`; `TemporaryAllow` is still ignored by the agent; block events carry no domain yet. Push for requests is built and tested only with SQL rows.
- Lost sign-in (refresh token refused): the app says to turn online features off/on and pair again (new device row). Device-key re-auth could fix this later.
- Google-only accounts can't use the password "confirm it's you": they're told to sign in again (a fresh sign-in counts for 5 min) or add a passkey.
- Not tested on a real phone: passkey **sign-in** (adding one and unlocking with it were), Continue with Google (its screen names `…supabase.co`; a custom domain is paid), the 5-min background lock timer, PWA install on Android, offline queue, QR scan. iPhone web push works only from a Home Screen install and always says "from block it." (iOS label; a native app would need the $99/yr Apple program).
- Email: Supabase **caches templates for a few minutes** after a push (the first reset after a change still had the old supabase.co link). Links go to `<site>/app/?token_hash=…&type=…`, checked by `api.takeEmailLink`; moving the domain = site deploy first, then `node tools/email-templates.mjs --push` (needs `SUPABASE_ACCESS_TOKEN`). Auth email limit 10/h.
- `blockit@cashroy.uk` (owner, 2026-12-01): Cloudflare Email Routing forwards only that address to the owner's Gmail (catch-all off/drop); a Google account on it has the red-dot photo so Gmail shows it next to our mail. Later: a separate block it. Gmail inbox as the forward target (owner deferred); swap the photo when the real icon arrives; Apple Branded Mail (Business Connect, free, needs DMARC enforcement).
- Owner decision 2026-12-01: a password-reset link **skips the app lock** and then offers "Set a new PIN too?" (optional).
- Tamper alerts: a sleeping laptop whose `service_stop/sleep` upload didn't get out before the network dropped gets a `silent` flag (the late sleep event explains it), and now also a push.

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
All done (S12–S14b, see Done above).

## Phase 4 — Polish & extras
- ☐ **S15 Streaks + urge support screen**, stats page, weekly report to partner, **quotes on the block card**, **"I'm struggling" button** (quotes), **optional Bible verses**.
  > _Prompt:_ "block it S15: read CLAUDE.md, docs/ROADMAP.md (Still open incl. After S14b, the S15 owner requests below) and docs/ARCHITECTURE.md. First, rebuild and reinstall the MSI (one UAC run) so this PC has the S14b signed-command check, and with me on my phone pair it and live-test a signed pause, an uninstall token and that a replayed command is refused. Then build S15: streak counter + stats page in the app (shows the local recall counter), weekly partner summary (counts only), the built-in quote pack + partner quotes on every block card (50% rule, no repeats, ≈200 chars, synced and cached offline), the first-run screen (sign-in form + live pairing QR side by side, see the owner request below), the "I'm struggling" button and calm support screen (quotes only, optional partner notice), and the optional Bible verses (asked as a step in first-run setup, changeable later without the password; World English Bible, public domain) with the whole World English Bible indexed and pickable plus the curated "Suggested" set (data/verses/index.json) in one picker, picked only from that index through a clean list-based picker in our theme on the PC and the website (search, topic/book pills, rows with pill Add/Remove buttons; no browser dropdowns or confirm dialogs, see the owner correction below). Budgets: nothing runs until used; packs under ~100 KB each, except the full Bible pack (compressed on disk, read per verse; the website loads one book at a time). Keep the privacy rule."
  > **Owner request (2026-11-30, layout + style revised the same day): first-run screen = sign in + QR side by side (desktop; macOS later).** One screen, no separate choices. **Left:** email + password form (Sign in / Sign up), for a parent setting up a child's PC; the device then pairs to that account directly (needs a device-side claim path, e.g. the app uses the session once to `claim_pairing_code` its own fresh code, then signs that session out so the PC never keeps the parent's login). **Right:** a live pairing QR (`<site>/app/#/pair/XXXX-XXXX`, turns on online features and makes the code in one step), the line **"or scan with your phone"**, and the short code under it as a fallback; refreshed before it expires (codes last 10 min). Below both, a smaller link **"Use on my own (Self mode)"** (no account, offline). Narrow window: stack the two parts. Mode (Self/Parent) and the verse option come after this screen. The PC shows the QR and the phone scans it (PCs often have no camera); QR drawn locally (`vendor/qrcode.js`), no QR web service.
  > **Google on the PC (owner, 2026-11-30):** the sign-in side also has "Continue with Google" (pill button), which opens the **system browser** (not an embedded web view: Google blocks those) and returns to the app, e.g. a loopback redirect on `127.0.0.1` with PKCE, then the same one-time claim + sign-out as the email path.
  > **Style (owner):** more minimal than Discord/WhatsApp, strictly `design/theme.css`: lots of white space; the "block it." wordmark with the red dot and one 900-weight heading; pill buttons; at most one 20px card with a 1.5px ink border (or none); QR in plain ink on white, no logo in the middle, no gradients or illustrations; text limited to the heading, the form, "or scan with your phone" and the small code; red only for the dot and the main button.
  > **Owner request (2026-11-28, revised): an "I'm struggling right now" button, quotes only (no videos for now).** In the app (and on the block card / tray), one tap opens a calm support screen with a quote: a partner/parent quote if any exist (same 50% rule and no-repeat as the card), otherwise a built-in one; always works offline. Optionally tell the partner "they pressed I'm struggling" (count/timestamp only; the user can turn it off in Self mode). Budget: nothing runs until the button is pressed. **Videos dropped by the owner 2026-11-28** (partner-uploaded clips and curated YouTube were considered; if they come back: Supabase free storage is 1 GB total, R2 needs a card, YouTube embeds show related videos; ask first).
  > **Owner correction (2026-12-01): verses are a setup step, not hidden behind the password, and picked from the index with our own UI.** First-run setup asks plainly "Show Bible verses?" (Yes / No pill buttons, nothing pre-ticked) as one of its steps; it can be changed later in the app's settings **without the password**. **The whole Bible is indexed and pickable** (owner, 2026-12-01: World English Bible, every book/chapter/verse), **integrated with a curated set**: the picker opens on "Suggested" (a few hundred hand-picked verses on temptation, strength, hope, by topic: today's `data/verses/index.json`, grown in S15), and the same search/browse reaches any verse: type a reference ("1 Corinthians 10:13", "Psalm 46") or browse Book → Chapter → Verse as lists. Never free text: partners pick references, the text comes from the built-in WEB pack. Verses longer than the card cap (~200 chars) are shown but marked "too long for the card" and can't be added. Size: the full WEB pack is ~1–1.5 MB compressed, so it's the one exception to the ~100 KB pack rule: the PC keeps it compressed on disk and reads only the verse it needs (nothing loaded until verses are on and a card shows one); the website fetches one book at a time on demand (cached by the service worker). Store only references (book/chapter/verse) as today. **Picker UI (app and website):** a clean list, no browser defaults (no `<select>` dropdowns, no native `confirm()`): a search field, topics and books as pill buttons, results as a list of rows (reference in 900 weight + the verse text + a pill "Add"/"Added" button), picked verses as their own list with "Remove"; strictly `design/theme.css`. Replace the S14 website picker's topic dropdown with this, and restyle the website's other dropdowns (pause length, strictness) and `confirm()` dialogs the same way.
  > **Owner request (2026-11-28): Bible verse option.** (Superseded where the correction above differs.) An on/off choice in first-run setup (and later in settings), **off by default**. When on, the built-in pack also includes Bible verses, and partners/parents can **pick verses from an indexed built-in set** on the dashboard (search by book/topic; they can't type free text into a verse). Shown as `"verse text" — Book Chapter:Verse`, and a partner-picked one adds `— Partner name` (e.g. `"…" — 1 Corinthians 10:13 — Mum`). Use a **public-domain translation** (World English Bible; KJV optional, but it's crown copyright in the UK), embedded like the quote pack (a few hundred verses on temptation, strength, hope; ≈100 KB extra at most). Verses obey the same ≈200-char cap (pick short ones, or split). Applies to the block card quotes and the "I'm struggling" screen. S12 stores partner picks as verse references (not text); S14 adds the picker.
  > **Owner request (2026-11-26): a quote on every block card.** Shown as `"…" — Author`. A large built-in pack (hundreds+, short, encouraging, no religious/political slant unless the owner says so; public-domain or clearly attributed) embedded in the agent like the lists. Parents/partners add their own on the dashboard (S14); they sync to the device and are cached in the config, so they work offline. When any partner quotes exist, **50% of cards show a partner quote**, otherwise a built-in one; don't repeat the last few. Cap length (≈200 chars) so the card layout holds. Self mode with no partner: the user can add their own in the settings app (S9 page can be stubbed). Budget: the pack is text only, keep it under ~100 KB.
- ☐ **S15b People, not PCs + quote pack choice** (owner, 2026-12-02).
  > **Owner request (2026-12-02): manage a person, not a PC.** A parent/partner manages *people* (e.g. "Sam"), and each person can have several devices (PC now, macOS later). Quotes and verse picks belong to the person, so every one of their devices shows the same ones; adding a device to an existing person copies nothing by hand. The website lists people, each with their devices; the PC's pairing can attach to an existing person or create one. Partner names are per account (one "your name", changeable), never the PC's or the child's name. Keep RLS: a partner sees only the people they're paired with.
  > **Quote sync:** the PC refreshes quotes/verses at least hourly (today every 30 min plus the manual refresh), and right away when Realtime says they changed.
  > **Default pack choice:** the person (and their parent/partner, from the website) can browse the built-in quote pack and untick quotes they don't want, or turn the pack off and use only their own and their partners' quotes. The 50% partner share stays (parent/partner picks on half of all cards whenever there is one).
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
- **Later / paid:** Sign in with Apple needs a paid Apple Developer account (≈$99 USD/yr); not planned until the owner decides (also needed for macOS notarisation, S19).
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
