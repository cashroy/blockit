# block it — Roadmap

One session ≈ one milestone. Start each new session with the prompt shown, so it picks up where the last one stopped.

Status key: ☐ not started · ◐ in progress · ☑ done

Full notes, measurements and old prompts for finished milestones are in `docs/HISTORY.md`. Don't read it up front: open it (or grep it) only when a task touches that area.

## Done (S0–S20)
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
- ☑ **S15 Streaks, quotes, verses, support screen** (2026-12-04): stats + streaks, quote pack + whole-WEB verse picker, quotes and "I'm struggling" on the card, first-run sign-in + QR (+ Google), weekly summary + struggling push; live-tested with a phone.
- ☑ **S15b People, not PCs + quote pack choice** (2026-12-04): people with several devices, per-person quotes/verses/pack choice, Realtime + hourly sync, locked refresh, PC rename, instant website launch + 4-digit on-phone PIN; live-tested.
- ☑ **S16 Own small model → pretrained checker** (2026-12-06): own models lost the recall proxy without explicit data; **OpenNSFW2 veto after v1's cascade** ships: Standard FPR 0.45% → 0.14%, apps 0.21% → 0.10%, smoke 15/20 kept.
- ☑ **S16b Word blur + escape hatch** (2026-12-06): a few explicit words get small boxes instead of a block, hidden while the screen moves; every card has "Get me out" + Ctrl+Alt+Backspace + "This is wrong"; explicit sites remembered per session.
- ☑ **S16c App redesign** (2026-12-13): 11 flat tabs → 5 (Home, Blocking, People, Block card, Settings) with rarely used parts one level down; same gates; RAM as S9.
- ☑ **S17 Release** (2026-12-13): tray icon, 0.1.7 MSI, AGPL-3.0, update check, repo public (Gmail scrubbed from history), v0.1.7 on GitHub Releases, cashroy.github.io/blockit/.
- ☑ **S17b Web app feels native** (2026-12-13): bottom tab bar, slide transitions without reloads, pull-to-refresh, edge-swipe back, no zoom/selection glitches, bottom sheets, richer manifest; lock and push unchanged.
- ☑ **S18 macOS capture + OCR** (2026-12-13): ScreenCaptureKit capture + change gate, Vision OCR, AppKit overlay (blur + card), mac dev modes; CI on Windows + macOS runners. Not yet run on a real Mac.
- ☑ **S16d Dev mode + accuracy loop** (2026-12-13): dev-mode frames of wrong blocks (sealed, numbers only for strong blocks), eval dev set + gate, Storage page, opt-in numbers-only "Help improve". Notes: HISTORY.
- ☑ **S19 macOS daemon + install** (2026-12-13): mac agent loop (title/URL/AX text, card, service link), root launch daemon + per-user launch agent with the same IPC and password gate, unsigned .pkg + gated uninstall, Mac test pack (pre-release v0.2.0-mac-test). Not yet run on a real Mac.
- ☑ **S16e Image blur** (2026-12-14): one flagged picture gets a box (ink, red rim) that follows scrolling; big, playing, very strong or several still block the window; word boxes no longer invisible on white. Notes: HISTORY.
- ☑ **S17c Pre-release polish** (2026-12-14): "This is wrong" with a wait, a daily limit and Tell me / Ask me for partners, parent requests reach the phone, Pause from the phone only, faster UIA text, word-blur switch. Notes: HISTORY.
- ☑ **S20 Chromebook (Chrome extension)** (2026-12-14): browser-only MV3 extension, same models/text scorer/card/backend on-device (ORT Web), unpacked zip on pre-release v0.1.8-chromebook; Web Store $5 not paid. Notes: HISTORY, `docs/CHROMEBOOK.md`.
- ☑ **S21 Update notices** (2026-12-16): Windows Update button (verified MSI download through the password gate) + daily tray notice, Chromebook popup notice, dashboard "Needs updating" from a build-time `/versions.json`. Notes: HISTORY.
- ☑ **S22 Professional public site** (2026-12-16): Epic-style /download (detected-platform hero, platform cards with neutral device glyphs, install steps), shared header/footer and type scale on home and privacy; then redesigned to `docs/DESIGN.md` (research in `docs/DESIGN-RESEARCH.md`) with a /support "Buy me a coffee" page. Notes: HISTORY, `docs/SITE.md`.
- ☑ **S23 App and dashboard redesign** (2026-12-17): desktop app and /app dashboard rebuilt on the S22 rules (one sentence of state, spec lists, label rows, no eyebrows, one red mark); block card loses "BLOCKED"; RAM unchanged. Branch `app-restyle`, not merged or deployed. Notes: HISTORY.
- ☑ **S25 Parent unblock requests end to end** (2026-12-17): requests carry the site, approve is a timed pass on that page, keep blocked tells the card, requests whose card went are withdrawn; dashboard shows only open ones. Branch `unblock-requests-051772`. Notes: HISTORY.
- ☑ **S26 Chromebook catch-up** (2026-12-17): models in a worker that stops 5 s after use (RAM idle 115 → 59 MB avg), partner commands (reset password, uninstall token, unblock requests), popup restyle, Web Store listing prepared (not paid). Branch `claude/chromebook-next-ec436f`, not merged. Notes: HISTORY.
- ☑ **S19b Mac fixes** (2026-12-17, branch `mac-fixes`, on a real Mac): card draws, OCR under budget, pixel scanning + Mac game mode, .pkg with models installed and branded, Screen Recording kept across restarts and updates, menu bar icon, word blur, card stacked under other apps. Notes: HISTORY.
- ☑ **S19c Mac follow-ups** (2026-12-17, branch `mac-fixes`): agent memory peak 77 → 41 MB (MallocSpaceEfficient), card re-placed on app activation, uninstall tested and fixed. Notes: HISTORY.
- ☑ **S19d Mac settings** (2026-12-17, branch `mac-fixes`): menu bar Settings… (password, allow removal, stats), Accessibility how-to, fixed uninstall re-run clean. Notes: HISTORY.
- ☑ **S24 Mac app** (2026-12-17, branch `claude/mac-app-08c365` on top of `mac-fixes`): the Tauri app on macOS in the .pkg (socket, permissions step, Mac wording, menu bar "Open block it."), pairing/check-in/commands on the Mac daemon, .pkg updates. Built on CI only. Notes: HISTORY.
- ☑ **1.0.0 released** (2026-12-17): Windows MSI, Mac .pkg (universal, unsigned) and Chromebook zip on GitHub (`v1.0.0`, `v1.0.0-mac`, `v1.0.0-chromebook`); /download and versions.json show 1.0.0. Notes: HISTORY.

## Still open from S0–S20 (read this; details in HISTORY)
- **Site wording (S22):** owner should check the new copy (the signed "cashroy." notes, the "Sam's PC" sample). It says "content blocker", never "porn blocker" (owner decision 2026-12-16).
- **Cloudflare zone Browser Cache TTL (owner, free):** blockit.cashroy.uk sends `max-age=14400` on every file, overriding our `_headers` (pages.dev sends them as set). Public pages are safe because the build stamps `?v=<build>` on their CSS/JS, but setting Caching → Configuration → Browser Cache TTL to "Respect Existing Headers" would make `no-cache` on `sw.js`, `versions.json` and `/app/*` work too.
- **App restyle (S23), owner:** merged into main and the site redeployed (2026-12-17, owner OK): /app shows the new dashboard; the desktop app changes ship with the next MSI. Owner to look at both and say what to change.
- **App restyle (S23), not verified:** the agent's block card at 125 % and 150 % on a real screen (checked from the layout only: about 580 DIP tall, fits 720 DIP); the dashboard signed in on a real phone (checked with a stub API at 375 px and desktop). The weekly summary has no per-day numbers: the server keeps week totals only, so "blocks per day" needs a schema change. LT Superior font files are still missing (Segoe UI fallback).
- **Website (S22):** each release, update the MSI link, version and size in `apps/partner-web/public/download.html` (hero and Windows row; a test checks they match) and the Chromebook card the same way. Windows/Chrome logos need permission, so those use own glyphs (`public/glyphs.svg`); Mac uses the real Apple logo by owner decision 2026-12-16 (see `docs/SITE.md`). Mobile checked in headless Edge only, not on a real phone.
- **Ask to update (2026-12-24), not released yet:** migration `20261224000018_request_update.sql`, then redeploy `push-send`, then as below. Works from the release after the one that ships it. Not seen live: the whole ask → push → allow → install round trip.
- **Allow YouTube (2026-12-24), not released yet:** `protection.allow_youtube` + partner command `set_allow_youtube`. Release order: push migration `20261224000017_allow_youtube.sql`, then the MSI, then the partner site (its buttons fail without the migration). Not seen live: the switch on a real PC, the phone buttons, and whether Family DNS restricts YouTube by itself.
- **Updates (S21):** after each release, **redeploy the site** (`npm run build` in `apps/partner-web`, then deploy): `/versions.json` is written at build time and the dashboard's "Needs updating" is only as new as it. Tag names matter: Windows `vX.Y.Z` (MSI named `blockit-X.Y.Z-x64.msi`, not a pre-release), Chromebook `vX.Y.Z-chromebook`, Mac `vX.Y.Z-mac` (not a pre-release). Installs of 0.1.9 and older have the S17 panel, not the Update button, so the button first runs for real at the release after next. **Not verified live:** a real MSI install through Update (needs a release newer than the installed one), the tray balloon on an installed tray, the popup on a real Chromebook, the dashboard tag signed in. **Not done:** a push to partners once per new version (optional).
- **Owner decisions 2026-12-16 (1.0):** 1.0 means **all platforms** (Windows, Chromebook, Mac); Windows + Chromebook stay shipped as they are meanwhile. The red-dot icon is fine for now. Most 0.1.9 checks pass (owner, from memory). SignPath declined (see After S17). Before 1.0: the Mac fixes are on branch `mac-fixes` (S19b, pushed): the lead reviews and merges.
- **Site stats + reviews (live 2026-12-19):** owner-only /stats, /reviews emailed to the owner (test review emailed OK). Owner account added. Optional later: Turnstile.
**Rules + conventions**
- Deps are pinned exactly in root `[workspace.dependencies]` (add there first); cargo warns on unused deps, so add a dep only in the session that uses it. `windows` crate `=0.62.2` features live there too.
- Logs never contain titles, URLs or screen text. Budget counts **working set**.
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

**After S19b (Mac fixes; S18/S19 notes are in HISTORY)**
- Screen Recording grants now survive restarts and updates (fixed designated requirement, see HISTORY). **Installs from before that fix** must remove the block it. entries (–) under Screen Recording and Accessibility once and add them again (+): switching the old entry on keeps the old requirement. Notarisation still needs a paid Developer ID (≈$99 USD/yr, **flagged, not bought**).
- **block it. is not installed on the test Mac** (uninstalled clean in S19d). The settings window and Accessibility panel are tested from dev builds only: rebuild the pkg from `mac-fixes`, install, set a password in Settings…, check Pause asks for it and the uninstall needs Allow removal. No partner reset on the Mac yet (a forgotten password means no Pause and no uninstall).
- **Memory (S19c):** the agent runs with `MallocSpaceEfficient=1` (it re-execs itself; the plist sets it too); installed 35 MB footprint, peak 41 MB in 3 min. A peak during a real block (detector load) on the installed build not seen yet; watch `footprint -p` and `measure.sh` after model changes.
- Hosts/DNS protection is not on the Mac (the app's Blocking page still shows those switches; the daemon answers "This isn't on Mac yet."). Dev-mode frames are not on the Mac either.
- Card: re-placed as soon as any app activates (S19c). Owner to check by eye that the blocked app no longer flashes when switching back.
- Snapchat false flag seen once (picture classifier); collect more examples (counts only) before tuning.
- Local `build-pkg.sh` builds are arm64 only; CI packs universal binaries and the Installer allows the CPUs the binaries contain. Intel Macs never tested.
- Game mode on the Mac: Games-category apps and Minecraft launchers (path list in `mac/watcher.rs`); fullscreen games often sit at window layer 25, which `context::is_app_window` accepts. Other launchers (Steam games without the category) fall back to the "pixels never block a fullscreen game alone" guard.
- `cargo fmt --all` reformats ~20 files that were never fmt-clean (Windows files included); format only the files you edit (`rustfmt --edition 2024 <file>`).

**After S24 (Mac app; merged into main 2026-12-17 with `mac-fixes`, S25 and S26)**
- **The Mac app (1.0.0 .pkg) never ran on a real Mac yet:** steps for the owner's Claude on the Mac are in `tools/mac/MAC-APP-TEST.md` (install, setup + permissions, menu bar, pairing as a "Mac" on the dashboard, uninstall from the app, idle numbers; text-only report).
- **Mac fixes re-check (owner's Claude on the Mac, 2026-12-17, M2 8 GB, macOS 27.2, branch `mac-fixes` S19b–d):** build, 61 agent tests and clippy clean; capture-check PASS. Footprint, % of all 8 cores: ocr-bench 0.59%, 24.9 MB avg / 38 max (was 88–95 MB RSS); agent idle 0.04%, 5–7 MB; agent with pixels 60 s 0.19%, 15 MB; browsing 180 s 0.47%, 52.8 / 58 MB, 0 blocks; Minecraft fullscreen + OBS 0.13%, 32.8 / 43 MB, game mode on, 0 cards, **no stutter**; installed agent peak 77 → 41 MB. **Card fixed** (was hidden behind its veil). Still open: settings only tested from dev builds, not a fresh .pkg install (MAC-APP-TEST.md); memory peak during a real block on the installed build; owner to confirm the blocked app no longer flashes on switch-back; Intel Macs untested; one Snapchat picture false flag (needs more examples); no hosts/DNS protection on the Mac.
- The menu bar's Pause, I'm struggling and Settings… are still the agent's own (S19d); the app is opened by "Open block it.". No Quit item on purpose (launchd restarts the agent). The Settings… panel and the app both set the password: consider dropping the panel once the app is tested.
- Mac update: the app downloads `blockit-X.Y.Z.pkg` from the newest `vX.Y.Z-mac` release (not a pre-release), checks its SHA-256 and opens it in Installer (no silent install). First real run needs two `-mac` releases. Release asset name must be `blockit-X.Y.Z.pkg`.
- App open and idle on the CI Mac: 94.5 MB RSS + 80.8 MB in 2 WebKit helpers, 0.0% CPU. It's not a background part (it exits when closed), but a lighter first screen would help. Not verified: those numbers on a real Mac, WebKit rendering of the pages (only Edge/WebView2 checked), Retina icon, the Installer reopening the app after an update.
- `mac-fixes` leaves two unused-code warnings in the Windows agent build (`GOT_OUT_FOR`, `press_out` in `agent.rs`): from before S24.

**After S20 (Chromebook)**
- **Chrome Web Store: one-time $5 USD developer fee. Owner decision 2026-12-17: no, not now** (stay on the unpacked zip). The listing is ready to paste (S26: text, permission reasons, privacy answers, screenshot plan in `docs/CHROMEBOOK.md`); needs the owner's yes, then the 5 screenshots and a 440×280 tile. Until it is listed: unpacked zip, manual updates, and Family Link can't lock it (force-install needs the store or a self-hosted .crx through the Admin console).
- **Image recall gap vs the PC**: ORT Web int8 scores borderline crops a little lower (S20 smoke: Chrome 12/20 vs PC 15/20; 0 false blocks on 60 photos). Try the fp32 checker/classifier only for borderline crops, or WebGPU, and measure on a low-end Chromebook (none tested yet: only an 8-core PC in headless Chrome).
- **Chromebook, needs a real device:** low-end RAM/CPU (only an 8-core PC in headless Chrome so far); reset password, uninstall token and Ask a parent → approve/deny against the live backend with a real phone; "Remove block it." (`management.uninstallSelf`); the popup at real size. `set_wrong_policy` is still "not on Chromebook yet". The refresh token sits in `chrome.storage.local` (no OS secret store).
- RAM while scanning a picture feed non-stop is ~140 MB avg (ORT Web alone ~75 MB, the worker ~15 MB more at the peak); it drops to ~50 MB within seconds of the last crop. Under 60 MB while scanning needs another runtime or smaller models (classifier only until a hit).
- Extension fonts: LT Superior files are missing everywhere, so the popup and card use the system font (as the PC app).
- Android apps on ChromeOS (MediaProjection) not looked into.

**S14 website (do these first)**
- **Backend live (2026-11-30, owner OK):** migrations 05 + 06 pushed, `auth-extra` deployed (smoke test: unknown origin 403, preflight 204, `login-options` 200 with RP ID `blockit-app.pages.dev`, signed-in actions refuse without a session). **Website live (2026-11-30):** `https://blockit-app.pages.dev` (Pages project `blockit-app`, only `dist/` uploaded; headers/CSP verified, no console errors). Redeploy: `docs/SITE.md`. **Auth live (2026-11-30):** Site URL `https://blockit-app.pages.dev`, redirects `…/**` + `localhost:8788/**`, Confirm email off (fallback), min password 10 (set in the owner's Chrome; `supabase/config.toml` pulled from the live project and matches it). Live test passed: sign-up, recovery code, sign-out, sign-in, recovery-code reset through `auth-extra`; test user deleted.
- **Domain live (2026-11-30):** `https://blockit.dpdns.org` (DigitalPlat free slot, expires 2027-11-30, free renewal in the last 120 days; Cloudflare Free zone; Pages custom domain). `site_url` switched, function + site redeployed, Supabase Site URL + redirect added; `blockit-app.pages.dev` forwards (remove it from `previous_site_urls` and Supabase redirects in a few months). Email: Resend refuses dpdns.org, so the owner bought `cashroy.uk` (2026-12-01): Resend domain verified, Supabase SMTP on (sender `blockit@cashroy.uk`), rate limit 10/h. "Confirm email" **on** + `email_confirmations: true`, site + function redeployed (2026-12-01; the site shows "Email me a reset link"). Not verified: a real confirmation/reset email arriving (inbox vs spam). **Google sign-in live (2026-12-01)**: privacy page `/privacy` added (owner to review the wording; it gives `blockit@cashroy.uk` for deletion requests, which **doesn't receive mail yet**: set up Cloudflare Email Routing to the owner's inbox), Google Branding home page + privacy link, app **In production** (basic scopes, no logo: no review). Not verified: a real Google sign-in. Google's screen names `xpjfgvqxryvtzpinhrbs.supabase.co` (a Supabase custom domain to fix that is paid). **Site moved to `https://blockit.cashroy.uk` (2026-12-01)**; dpdns + pages.dev forward there (remove them from `previous_site_urls` and Supabase redirects in a few months; passkeys made on dpdns must be re-added). The custom-domain zones send `max-age=14400` (Cloudflare Browser Cache TTL 4 h) on `/app.js` etc.; the service worker now installs with `cache: 'reload'`, but first-time visitors can still get a stale `app.js` for up to 4 h after a deploy: set the zone's Browser Cache TTL to "Respect existing headers" (owner OK) or hash `app.js`. Cloudflare auto-injects its Web Analytics beacon on the zone; CSP blocks it (consider turning it off in the dashboard).
- Not verified live: pairing with a real PC, Realtime refresh (see also "After S14b").
- Password lockout is per phone + Supabase's IP limit only (server-side password hook is paid); consider Turnstile CAPTCHA (free) if abuse shows up.
- Uninstall token / temp password must be typed exactly (device checks `trim()` only, case-sensitive); a device-side uppercase normalise would be kinder.
- **"Continue with Google"** is live (see S14 in HISTORY); same-email accounts are linked by Supabase; new Google accounts pick parent/partner once. Not tested on a phone.
- QR pairing (owner request 2026-11-30) is in: the PC's pairing screen shows a QR of `<site>/app/#/pair/XXXX-XXXX` (drawn locally, `apps/desktop/ui/vendor/qrcode.js`), the phone's camera opens it, the code survives sign-in/sign-up (10 min), and the dashboard has an in-app scanner (BarcodeDetector, else jsQR) with typing as fallback. Co-parent invites (Parent mode only, 24 h, single use, QR + link + share) and the "Parents on this PC" list are in (migration 06). Self-mode partners are still added only from the PC, and still can't see each other (privacy); removing someone is done on the PC or by them leaving. Not tested on a real phone camera yet.

**After S14b (web app lock + push)**
- Partners use `issue_command(device, kind, payload, expires_ms, nonce, signature)` / `decide_unblock_request(…)` (signed, see ARCHITECTURE "Built in S14b"); payloads as before: `pause {minutes 1–240}`, `resume`, `set_strictness {strictness}`, `add_allow {app?: "x.exe", domain?}`, `uninstall_token`/`reset_password {hash: $argon2id$…, expires_at_ms}`. Sensitive kinds need a fresh check (5 min).
- Unblock requests (S25, Windows): the service inserts the row with the site (Parent mode or `include_domains`), approve becomes a timed pass on that page only, keep blocked tells the card, and a request whose card went (page left, agent restarted) is withdrawn (`device_withdraw_unblocks`, migration 15). The Mac service still only records requests locally.
- Lost sign-in (refresh token refused): the app says to turn online features off/on and pair again (new device row). Device-key re-auth could fix this later.
- Google-only accounts can't use the password "confirm it's you": they're told to sign in again (a fresh sign-in counts for 5 min) or add a passkey.
- Not tested on a real phone: passkey **sign-in** (adding one and unlocking with it were), Continue with Google (its screen names `…supabase.co`; a custom domain is paid), the 5-min background lock timer, PWA install on Android, offline queue, QR scan. iPhone web push works only from a Home Screen install and always says "from block it." (iOS label; a native app would need the $99/yr Apple program).
- Email: Supabase **caches templates for a few minutes** after a push (the first reset after a change still had the old supabase.co link). Links go to `<site>/app/?token_hash=…&type=…`, checked by `api.takeEmailLink`; moving the domain = site deploy first, then `node tools/email-templates.mjs --push` (needs `SUPABASE_ACCESS_TOKEN`). Auth email limit 10/h.
- `blockit@cashroy.uk` (owner, 2026-12-01): Cloudflare Email Routing forwards only that address to the owner's Gmail (catch-all off/drop); a Google account on it has the red-dot photo so Gmail shows it next to our mail. Later: a separate block it. Gmail inbox as the forward target (owner deferred); swap the photo when the real icon arrives; Apple Branded Mail (Business Connect, free, needs DMARC enforcement).
- Owner decision 2026-12-01: a password-reset link **skips the app lock** and then offers "Set a new PIN too?" (optional).
- Tamper alerts: a sleeping laptop whose `service_stop/sleep` upload didn't get out before the network dropped gets a `silent` flag (the late sleep event explains it), and now also a push.

**After S15**
- **Installed on this PC** (2026-12-04, upgraded in place to **0.1.1** in S15b; first installed as the S15 MSI, paired with the owner's name, Standard, verses on). Same-version MSIs don't upgrade: bump the workspace version before the next installer, or remove (needs "Allow an update") then install.
- **Google sign-in on the PC** (loopback `http://127.0.0.1:*/callback`, added in the dashboard): pairing worked; Google's consent screen names `…supabase.co` until **brand verification** (submitted 2026-12-02 in Google Cloud > Branding, project `block-it-516310`) passes. **Checked 2026-12-04: not passed** (the only issue: home page `https://blockit.cashroy.uk` "not registered to you"). Fixed the same day with the owner: `cashroy.uk` verified in Search Console (Domain property, Cloudflare DNS, owner's Google account); `blockit.dpdns.org` removed from the client's JS origins and the authorized domains; `blockit@cashroy.uk` added as project Owner. **Re-verified 2026-12-06: branding verified, not yet published.** Before publishing (owner's choice): accept the Google Cloud Owner invite for blockit@cashroy.uk (pending; that account sees "You need additional access"), then, signed in as it, pick it as the user support email (shown to users), save, and Publish on the Branding page. Or publish with the owner's Google account. **Brand verification approved (owner, 2026-12-16):** check the consent screen now shows block it. on a phone.
- **False positives in apps**: S15 raised the screen-scan thresholds for apps (`Thresholds::for_screen`: Standard needs classifier ≥ 0.97 alone or detector ≥ 0.5; Strict no longer weighs "sexy"). Measured in S16 (eval `apps` line, COCO + screens): v1 int8 Standard 0.21%, Strict 0.45%; **with the S16 checker 0.10% / 0.14%**.
- The weekly summary push was not seen live (first one is due a week after pairing).

**After S15b**
- People: a person is deleted with their last device (its quotes/picks go too). Own quotes typed on a PC stay on that PC (only partner quotes and pack choice are per person).
- Hosted RLS run not done for migrations 09–11 (PGlite only: 73 pass); the live test covered pairing to a person, people pages, quote sync and PIN unlock.
- The PC hears its new name at check-in (`device_checkin.name`) but the PC app doesn't show its own name yet; push titles read it live.
- Website PIN: checked on the phone (PBKDF2 200k in IndexedDB); a PIN changed on another phone still opens this one until the background server check (seconds when online) wipes it. The first unlock per phone goes to the server (~0.5–1.5 s on a phone: auth check + 3–4 DB calls + PBKDF2 300k; ~150 ms per call from NZ, ~350 ms cold).
- Self mode device page says "Your friend's PC" (right for a partner; reads oddly when the owner pairs their own PC to themself). Owner to decide.
- Toast fix (fade above the home bar, ×, alerts 7 s) not yet seen on the owner's iPhone.

**Not verified (S13)**
- The last upload as the service stops (shutdown/uninstall) and sleep/wake events were not tested live (no graceful stop of a background console process; needs the installed service: one UAC run). The disable path that uses the same upload code was.
- Final flush uses 3 s timeouts; Windows may give a stopping service less at shutdown.

**After S16 (accuracy)**
- **Installed (2026-12-06):** 0.1.2 (checker) then 0.1.3 (checker + word blur) on this PC. Measured: idle 0.010% CPU / 10 MB; Rainbow Six Siege + OBS 0.149% / 21 MB avg (26.5 peak); service 0.000% / 11.7 MB. `blockit.exe`'s file version still reads 0.1.1 (Tauri's own version; the MSI/registry say 0.1.3).
- **Models zip not uploaded:** `models-1` has no S16 asset yet (`gh` is on this PC now, see After S17; `models-1` is public since S17). The Surface can rebuild everything with `tools/models/setup.py` + `quantize.py` (checker included, SHA-checked), or the owner uploads a new zip of `models\` to the private release.
- **Training data (owner decision 2026-12-06):** **B (downloading an explicit dataset): no** (risk of illegal or non-consensual material). **C (LSPD, request to its authors, non-profit research only) is the path to a real recall measurement**, later. Until then the gate stays provisional: FPR measured, **recall not measured, no recall claims**; the 20 smoke screens are a proxy only. A (normal-only distillation, `tools/train`) stays as a fallback, but it lost recall in S16.
- With a positive set (C): re-run the full gate, re-tune `score::CHECK` (0.1, from 20 screens: the weakest true block scored 0.13), re-quantize with explicit images in calibration, and retry `tools/train` (the MobileNetV4-small student runs 3–4× faster than v1).
- Marqo ViT-tiny was the runner-up veto (keeps smoke to τ 0.3 but cuts fewer false blocks, 114 ms/crop); Falconsai is over budget.
- Where false blocks still come from: COCO thumbnails (Standard thumb 0.30%) and normal photos inside apps. Ideas that need no model: remember a cleared photo's hash for longer in a feed; a "false block" button that allowlists that image hash locally.
- Training/eval data is local only: `tools/eval/data/_dl/train_sub` (30k COCO train, 4.8 GB), `tools/train/out`, `tools/models/downloads/s16`; delete them if disk space matters.
- Agent private commit was 125 MB (working set 8.6 MB) after 5 h; the budget counts working set, but check it isn't growing.
- Parent mode: anyone with the password can pause (hiding Pause from a child is open).

**After S16c (app redesign)**
- The new layout reaches this PC with the 0.1.7 install (see After S17). The owner hasn't seen it live yet.
- UI test without the service: `target\s16ctest\fake.js` + `bundle.py` (git-ignored) inline the UI with a fake `__TAURI__` (password `test`) into one file for the browser pane.

**After S17 (release)**
- **Owner to check on 0.1.9:** tray menu (Open block it., Pause… asks for the password, I'm struggling, Quit; the app brings it back), the tray icon's state, Ctrl+Alt+Backspace and "Get me out" over a full-screen game (After S16b), no update panel on 0.1.7.
- **Measured without installing** (60 s idle): 0.1.6 agent 0.049% CPU / 31.5 MB working set; 0.1.7 tray 0.000% / 7.1 MB. **Not measured:** gaming and streaming with the tray (`target\s17test\measure.ps1 <label> [secs]`, git-ignored).
- **Unsigned:** SmartScreen warns. **SignPath Foundation declined the application (owner, 2026-12-16).** Options: ask why and reapply later, a paid certificate (flag cost first), or stay unsigned. **Owner decision 2026-12-17: stay unsigned for now.**
- **History rewritten (2026-12-13)** to remove a personal email: the **Surface needs a fresh clone** (or save local work, `git fetch`, `git reset --hard origin/main`). Backup bundle of the old history: owner's call to keep or delete (`blockit-before-scrub.bundle`, Claude scratchpad, may be cleared). GitHub can still show the old commits by SHA until GitHub Support purges them (optional).
- **Releasing:** bump `[workspace.package] version`, `installer\build.ps1`, then `gh release create vX.Y.Z target\installer\blockit-X.Y.Z-x64.msi --title "block it. X.Y.Z" --notes-file …` (not a prerelease: the app's update check and the site's download button follow `releases/latest`). `gh` is portable at `%LOCALAPPDATA%\Programs\gh\bin\gh.exe` (not on PATH), signed in as `cashroy` on this PC only.
- **Site:** `https://cashroy.github.io/blockit/` + a card in Apps (repo `cashroy/cashroy.github.io`). The page says "Under 1% CPU and 60 MB" and lists features: keep it in step with releases.
- `models-1` is public now (models zip + `s11test-scripts.zip`; checked: throwaway test passwords only).

**After S17b (web app feels native)**
- Not yet tried on a real phone or as an installed app (headless Chrome at phone sizes only): check tab bar, swipe back (iOS standalone only), pull-to-refresh and the lock on the owner's iPhone.
- No dark theme: the cashroy look is white, so the app says `color-scheme: light`; ask the owner if they want one.
- Splash/icons are still the red-dot placeholder until the owner's icon.

**After S16b (word blur)**
- Installed: **0.1.6** (`target\s16btest\upgrade016.ps1`, git-ignored; each upgrade needs "Allow an update" on the app's Settings → Uninstall or update first, else msiexec exits 1602). 0.1.6 cut false image blocks (unconfirmed flags need checker ≥ 0.3, OBS-type apps never pixel-blocked; apps FPR 0.10% → 0.04%) and fixed the shortcut (waits for the keys to be let go). Owner confirmed on 0.1.5: box on the word, no flashing, "Get me out", "This is wrong". **Not yet confirmed by the owner on 0.1.6:** fewer false blocks in games/Claude/OBS/YouTube, Ctrl+Alt+Backspace every time, the shortcut over a full-screen game, Parent mode.
- The service log is admin-only (`C:\ProgramData\blockit`), so which signal blocked something can't be checked without UAC: consider a counts-only "last blocks" view (app, source, time) in the settings app.
- Agent with the Claude app in front (busy, OBS on), 0.1.5: 0.33% CPU. S17c: idle with the Claude app in front it is 0.04%; UIA text costs ~0.09% (the Claude app has no document TextPattern, so the element walk stays, ~73 ms per 10 s). The rest comes from on-screen change driving the pixel/OCR pipeline while a chat streams: look there next.
- Word blur has **no settings switch** (always on, all levels) and needs pixel scanning on (the scan thread is what notices motion). Ask the owner if they want a toggle.
- While a page moves the word shows (owner's choice: hide rather than a stale box): hidden ~100 ms after the first wheel tick, back ~0.5 s after it stops (apps: OCR after 350 ms still, ~0.5–1 s).
- Only Edge was tested for the browser path (Chrome/Firefox/Brave expose a Document + TextPattern too, untested); Electron apps go through OCR. Not tested: multi-monitor, rotated screens, OCR add-only in stream mode with a real app.
- The managed agent's `%LOCALAPPDATA%lockitgent.log` held 10-day-old lines after the 0.1.3 restart (not written by the new agent?): check where a service-launched agent's stderr goes (environment block of `CreateProcessAsUser`).

**After S16d (dev mode, storage)**
- **0.1.9 installed on this PC (2026-12-15)** and released as v0.1.9 (latest, MSI built from 2e333cc; its blockit.exe file version still reads 0.1.8, fixed in `tauri.conf.json` for the next build). Upgrade script: `target\s19test\upgrade019.ps1` (git-ignored). The site home page now has "Download for Windows" (→ releases/latest).
- Not visually checked: Developer mode, Storage, Help improve pages and the "Keep my stats" tick (no service-backed preview); check after installing 0.1.8. Not hit live: the improve 429 rate-limit path; uninstall with "Keep my stats".
- No real dev frames yet: the eval dev gate ran on 5 fixture frames only. S17c will change the "This is wrong" flow; keep the strong-block rule (ARCHITECTURE).

**After S16e (image blur)**
- **MSI 0.1.9 built, not installed** (`target\installer\blockit-0.1.9-x64.msi`, rebuilt 2026-12-14 with S16e + S17c together): the lead installs it.
- **Not seen live:** an image box over a real flagged picture (nobody views explicit content); the placement, scroll hide/return and "playing → block" are covered by unit tests only. Check on the owner's PC after install: YouTube/Spotify used to block whole (owner report), and false image blocks should now be a box on one picture.
- Not measured: gaming with OBS on 0.1.9 (no game running this session; the game guard clears image boxes like word boxes). Idle and feed scroll were measured (HISTORY).
- The "very strong" bar (detector ≥ 0.8, or classifier ≥ 0.99 with checker ≥ 0.9) and "big" (≥ 25% of the window) are guesses with no explicit set to tune them: revisit with real dev frames.
- Stream mode: a clean re-read never removes an image box (the scan sees our box), so a box stays until the page moves or changes.

**After S17c ("This is wrong", parent requests)**
- Not seen live on the PC: the 20 s countdown, "Used up for today", a parent request arriving on a phone and its timed pass, the Tell me / burst pushes on a real phone, Pause hidden in Parent mode. Check after installing 0.1.9 (unit + PGlite tests only).
- The partner panel was checked at 375 px with the site's CSS (static render), not signed in against a real paired device.
- Hosted RLS run of the new S17c scenarios not done (PGlite 79/79; the migration is live and `push-send` answers).
- **A separate parent password** for Pause is deferred (owner): today Parent mode can only hide Pause so it comes from the phone.
- Chrome address bar and word blur not tested (Chrome wouldn't come to the front from a script); Firefox and Brave aren't installed on this PC. Needs the owner.

**After S25 (unblock requests)**
- **Owner decision 2026-12-17: yes**, a Parent-mode request sends the **site** (host, e.g. `example.com`) to the parents even when "include domains" is off, so they know what they approve; block events still send it only with `include_domains`.
- Not seen live: a real child PC → phone push → Approve → page let off, and Keep blocked on the card (Rust, PGlite, hosted RLS and dashboard tests only). Check with the next MSI.
- Merged into main and the site redeployed (2026-12-17, owner OK). Migration 15 is live on the hosted project. The 4 hosted RLS scenarios that count whole tables as `postgres` (leaving a pairing, S13 remove partner, S13 tamper sweep, S14b deletion cascade) fail on the hosted DB only: scope them to the test's own rows.
- Mac (`crates/blockit-service/src/mac`): requests still stop at the local log; Mac needs the cloud worker first.
- Hosted RLS run: 4 older scenarios (leaving a pairing, S13 remove partner, S13 tamper sweep, S14b deletion cascade) fail on the hosted DB because they count whole tables as `postgres` and the project now has real users; scope those counts to the test's own rows. PGlite 80/80.

**Not verified / not covered yet**
- Chrome/Firefox/Brave address bars (only Edge tested); `chrome://policy` / `edge://policy`; exclusive-fullscreen games + the minimise path; battery mode on a laptop; Game Bar recording detection; multi-monitor game checks; rotated monitors.
- Opera/Vivaldi policies, browser VPNs, VPN adapter DNS, Windows 11 system DoH. Family DNS also lands on virtual adapters (ZeroTier). UIA can't read elevated windows (needs `uiAccess` once signed).
- Ideas: skip OCR for a foreground window with > 1,000 chars of UIA text; `D3D11_MAP_FLAG_DO_NOT_WAIT` readback; check session state before relaunching the agent at log off.

## Phase 3 — Accounts & remote
All done (S12–S14b, see Done above).

## Phase 4 — Polish & extras
All done (S16–S17b, see Done above).

## Phase 5 — macOS
**Owner goal (2026-12-13): a Mac version of block it.** with the same features and budgets as Windows. Constraints:
- The owner has no Mac (home PC + Surface). Builds run on GitHub Actions macOS runners, which are free once the repo is public and limited minutes while it is private.
- A real Mac is needed to test capture, overlay and permissions: ask the owner to find one or a trusted tester.
- Signing + notarisation need the paid Apple Developer account (≈$99 USD/yr), so **flag it before buying**. Until then ship unsigned with right-click → Open instructions.
- S18 done (see Done above).
- S19 done (see Done above).
- S19b done (see Done above).
- S19c done (see Done above).
- S19d done (see Done above).
- S24 done (see Done above).

## Phase 6 — Chromebook
**Owner goal (2026-12-13):** "Can we also pencil in for chromebooks too?"
- S20 done (see Done above).
- S26 done (see Done above): Chromebook catch-up.

## Decisions (2026-11-24)
- Audience: **both** — Self mode (optional partner) and Parent mode.
- **Open source:** the repo was private until the owner opened it; **public since 2026-12-13** (AGPL-3.0, S17).
- Platforms: Windows, then macOS.
- Backend: Supabase. Website: Cloudflare Pages (free, works with a private repo).
- **Owner decision 2026-11-29: free dpdns.org domain for now.** Website at a free `*.dpdns.org` subdomain on Cloudflare Pages (DNS on Cloudflare), auth email via Resend as Supabase custom SMTP (confirmation + password reset on); alerts by **web push** (S14b). Avoid us.kg (suspended) and spam-prone TLDs (.xyz/.top/.party/.online). Later, once there are real users, move to a paid domain (`cashroy.uk`, ≈$5.30 USD/yr at Cloudflare): config change + re-add passkeys/push. Fallback if dpdns stalls: *.pages.dev + Gmail SMTP (app password). **Update 2026-12-01:** the site moved to `blockit.cashroy.uk`; the owner already owns `cashroy.uk`, so the move to a paid domain is done.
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
