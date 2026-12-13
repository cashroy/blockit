# block it — Architecture

## Stack decision

| Part | Choice | Why |
|------|--------|-----|
| Core (service + agent) | **Rust** | Native, no runtime/GC, ~10–30 MB RAM, direct Win32/WinRT access via the `windows` crate. |
| ML inference | **ONNX Runtime** (`ort` crate, loaded at run time from our own `onnxruntime.dll`), CPU by default + optional DirectML | Fast int8 inference, any GPU vendor. On an RX 560 DirectML was slower than 1 CPU thread for our small models, so it's a toggle. |
| Settings / dashboard UI | **Tauri 2** (Rust + HTML/CSS) | Lets us reuse the cashroy.github.io CSS directly. Uses the system WebView2, ~5 MB installer. Fully closed when not open. |
| Accounts / remote | **Supabase** (Auth + Postgres + Realtime + Edge Functions) | Free tier, no server to run. |
| Website + partner dashboard | Static site (plain HTML/CSS/JS + supabase-js) on **Cloudflare Pages** | Free, deploys from a private GitHub repo, unlimited bandwidth. |
| Installer | WiX 5 (MSI) + a small Rust custom-action DLL | Registers service, ACLs, uninstall gate (S11). |

**Platforms**: Windows first, then macOS (ScreenCaptureKit for capture, Vision for OCR, a launch daemon + agent for the service). Keep OS-specific code behind traits in `blockit-capture` / `blockit-agent` so macOS is a new backend, not a rewrite.

## Who it's for (both)
Chosen at setup:
- **Self mode**: I'm protecting myself. Optional accountability partner, who gets remote controls + alerts.
- **Parent mode**: I'm protecting my child's device. The parent account holds the remote controls; the child gets no password and can only send unblock requests.

Same engine. The difference is wording, defaults (parent mode = Strict, and incognito lockdown on) and who holds the keys.

## Hosting, all free
| Piece | Where | Free limits / notes |
|-------|-------|---------------------|
| Source code | **Private GitHub repo** (made public later) | Free. |
| Website + partner dashboard | **Cloudflare Pages** from the private repo | GitHub Pages needs a public repo on a free account, so we only move there (or to cashroy.github.io/blockit) once the project is open. |
| Accounts, DB, remote commands | **Supabase** free | 50k MAU, 500 MB DB. Pauses after 7 days with no activity; device heartbeats prevent this. |
| Tamper-alert check | Supabase cron + Edge Function | Free tier. |
| Alert emails | Supabase Auth emails + **Resend** free (3k/mo), or web push | Free. |
| Builds | GitHub Actions | 2,000 min/mo for private repos (Windows minutes count 2×); build locally until public. |
| Code signing | **SignPath Foundation** (free for open-source) once public | Until then, unsigned builds show a SmartScreen warning. |

The Supabase anon key is safe to ship in the website and the app because all access is controlled by Row-Level Security policies. The service-role key never leaves Supabase.

## Processes

```
┌──────────────────────── Windows ────────────────────────┐
│                                                          │
│  blockit-service.exe   (Windows Service, SYSTEM, session 0)
│   • owns config + password hash (DPAPI-encrypted)        │
│   • DNS / hosts / browser-policy enforcement             │
│   • Supabase sync: heartbeats, remote commands, reports  │
│   • launches + watches the agent in each user session    │
│   • uninstall gate                                       │
│        ▲  named pipe (ACL'd, authenticated)              │
│        ▼                                                 │
│  blockit-agent.exe     (user session, no window)         │
│   • context watcher (window title, process, browser URL) │
│   • UI Automation text reader                            │
│   • DXGI capture → change gate → OCR / classifier        │
│   • overlay (blur / block card), excluded from capture   │
│   • watches the service                                  │
│   • starts the tray (closes it on uninstall/update)      │
│                                                          │
│  blockit-tray.exe      (user session, tray icon, S17)    │
│   • red dot / ring / grey = protecting / paused / off    │
│                                                          │
│  "block it." app       (Tauri UI, only when opened)      │
│   • password-gated settings, stats, streaks, account     │
└──────────────────────────────────────────────────────────┘
          │ HTTPS
          ▼
   Supabase  ◄──── Partner dashboard (web, phone-friendly)
```

## Service ↔ agent (S8)

- **Pipe** `\\.\pipe\blockit` (`blockit_core::pipe`): byte mode, frames = `u32` LE length + JSON (`ipc.rs`, protocol 2), **overlapped** handles so one thread reads while any thread writes (writes time out: a hung peer never blocks the agent's UI thread). DACL: deny network, SYSTEM/Administrators/owner full, interactive users read/write data only (no `FILE_CREATE_PIPE_INSTANCE`), remote clients rejected, first instance created with `FILE_FLAG_FIRST_PIPE_INSTANCE` (squatting is logged). Clients connect with `SECURITY_IDENTIFICATION`.
- **Who talks to whom**: the service only accepts agents **it launched** (pid recorded while the agent is still suspended) or adopted (a running copy of its own `blockit-agent.exe` that outlived an earlier service process). The agent only trusts a pipe server in **session 0**, read from the pipe with `GetNamedPipeServerSessionId` (a user can't open the SYSTEM service's process, so `ProcessIdToSessionId` fails), or, in `--console` dev mode, `blockit-service.exe` next to it.
- **Launch**: one agent per logged-on session (`WTSEnumerateSessions` + `WTSQueryUserToken` + `CreateProcessAsUser` on `winsta0\default`, `--managed`), rescanned on session-change notifications and every 15 s.
- **Mutual watchdog**: service waits on every agent's process handle → restart after 1, 2, 4 … 30 s (reset after 2 min alive; exit code 3 = "restart me", immediate); a connected agent silent for 45 s or one that never connects within 60 s is killed (`0xB10C`) and restarted. Agent: heartbeat every 10 s (answered by a ping), reconnect every 2 s, **starts a stopped service** every 10 s (service DACL grants interactive users `SERVICE_START`, not stop), keeps protecting with its last config meanwhile, and reports `ServiceGap {from, to}` when back. A plain service stop leaves agents running; the dev `uninstall` sends control 128 first so they exit.
- **What flows**: service → agent: `Welcome`, `Config` (without secrets; pushed again when `config.json` changes), `Ping`, `Shutdown`. Agent → service: `Hello`, `Heartbeat`, `Blocked` (category/source/action/app), `RecallSample`, `RecallImport` (old local counts, once), `ServiceGap`, `Usage` (CPU ppm, working set).
- **Service data** (`%ProgramData%\blockit`, SYSTEM + Administrators only, owner SYSTEM, protected DACL): `config.dat` (S9, see "Settings app"), `recall.json`, `events.jsonl` (blocks, gaps, agent exits, start/stop; rotated at 1 MB), `service.log` (512 KB). `--console` uses `%LOCALAPPDATA%\blockit\service`.
- **Agent log**: a `--managed` agent has no console, so its stderr goes to `%LOCALAPPDATA%\blockit\agent.log` (fresh each start, previous kept as `agent.old.log`; same content as the console, never titles/URLs/screen text). An `agent.verbose` file in that folder turns on `--verbose`.
- **Capture refused** (access denied at logon or under the lock screen): the agent starts anyway and the scan thread retries every second, logging once and then `capture back`.
- **RAM rules in the agent**: one heavy lazy model at a time (before the OCR engine loads, a detector unused for 5 s is freed, and vice versa); the block card's Direct2D/DirectWrite objects are trimmed after they're created (~13 MB of start-up pages) and freed with the last card.

## Settings app + password (S9)

- **App** `blockit.exe` (`apps/desktop`, Tauri 2 over WebView2, plain HTML/CSS/JS in `ui/` styled by `design/theme.css`). No autostart (the tray is its own process, below), stores nothing: every read/write is a pipe request to the service, and closing the window ends the process. It only trusts a pipe server in session 0 (or the dev `blockit-service.exe` next to it), so a squatted pipe can't collect the password.
- **Layout (S16c)**: 5 tabs named for what you want to do, rarely used parts one level down (a "← Tab" link goes back). **Home** (status, pause, resume, "I'm struggling", streak + small week bars → *Your numbers*). **Blocking** (how strict, close the tab → *Stricter at set times*, *Never scanned*, *Browser and DNS locks*). **People** (online features, pairing, the list, *What they see*). **Block card** (own quotes, quotes and verses from your people, built-in pack, verses). **Settings** (who it's for, password → *Games and speed*, *Uninstall or update*). Same words in self and parent mode. Locking returns to Home. Password gates are unchanged (they live in the service). **Tray words (S17) must match**: "Open block it.", "Pause…", "I'm struggling", "Quit".
- **Tray (S17)** `blockit-tray.exe` (`crates/blockit-tray`): plain Win32, no WebView, ~8 MB working set. One per session (mutex `Local\blockit-tray`). Started by a `--managed` agent at start, unless the user chose **Quit** (volatile HKCU key `Software\blockit-tray-quit`, gone at sign-out); opening the app clears Quit and starts it. On `Shutdown` the agent posts `WM_CLOSE` to window class `blockit.tray` so the installer finds the exe free. Icon drawn at run time: red dot = protecting, red ring = paused, grey dot = not running (no agent connected). One pipe connection (`GetStatus` every 15 s and when the menu opens; trusts only a session-0 server). Menu: status line, **Open block it.** (default, also left click), **Pause…**/**Resume…** (`blockit.exe --pause`: the unlock screen says why), **I'm struggling** (`--struggling`), **Quit**. Open/Pause bring an open app window forward instead of a second copy.
- **Update check (S17)** (`apps/desktop/src/update.rs`): once per app start, a GET to `api.github.com/repos/cashroy/blockit/releases/latest` (WinHttp, 8 s timeout, no user data sent). A newer, non-draft, non-prerelease version shows a Home panel with **Get the update** (opens the release page; only `https://github.com/cashroy/blockit/releases/…` links are opened) and **Allow an update** (the uninstall gate). Nothing downloads or installs by itself: the gate still needs the password.
- **Protocol 3** (now 6, S15): the service tells agents from the app by the first message (`AgentToService::Hello` vs `UiToService::Hello`). Any interactive user may connect as the app (pipe ACL); the **password is the gate**, checked in the service (`blockit-service/src/ui.rs`). At most 4 app connections; idle ones close after 30 min.
- **Rules**: until a password exists only `GetStatus` and `SetupPassword` work; `SetupPassword` is refused once one exists, **and when the stored config can't be read** (so corrupting `config.dat` never re-opens first-run setup). Config/pause/password changes need an unlocked connection; it relocks after 5 min without a request (the app also locks itself after 5 idle minutes), on `Lock`, or when it closes. Wrong passwords: 5 free tries shared by all connections, then 30 s doubling to 15 min. `SetConfig` keeps the service's own `security` (hash) and `remote` (pairing). Pause: 1–60 min, sent to agents (and to agents that connect later); agents drop every cover and verdict while paused and expire it themselves; a service restart ends a pause.
- **Password**: Argon2id (m = 19 MiB, t = 2, p = 1), ~25 ms per hash; only the hash is stored, it never leaves the service.
- **Config at rest**: `config.dat` = `BLOCKIT1` + a DPAPI blob sealed with the **service account's** key (SYSTEM), plus a fixed entropy, so only SYSTEM can unseal it (a machine-scope blob could be unsealed by any process that can read the file). The previous good copy is kept as `config.dat.bak`; an unreadable current file falls back to it. A plain `config.json` in the data folder is imported (then deleted) only when no sealed config exists yet (S8 upgrade) or in `--console` dev mode; otherwise it is ignored and logged.
- **Logged** (`events.jsonl`): `password_set`, `password_changed`, `unlock_failed` (with the miss count), `settings_changed` (section names only), `paused`, `resumed`. S13 sends these to partners.
- **Admins**: an administrator can still stop/replace the service or become SYSTEM; that's S11's job (uninstall gate, service DACL) plus S13's tamper alerts, not the password's.

## System protections (S10)

The service keeps three things on the system the way the config's `protection` section says, and puts them back when they're changed. Pure plan in `blockit-service/src/protect.rs` (tested); Windows side in `win/enforce.rs`.

- **SafeSearch via hosts** (`safe_search`): one marked block at the **top** of `%SystemRoot%\System32\drivers\etc\hosts` (`# >>> block it. SafeSearch … >>>` … `# <<< block it. <<<`): `google.X` + `www.google.X` for every Google search domain (`lists/google_domains.txt`, from google.com/supported_domains) → `forcesafesearch.google.com`; `www/m.youtube.com`, `youtubei/youtube.googleapis.com`, `www.youtube-nocookie.com` → `restrict.youtube.com` on Strict, `restrictmoderate` otherwise (effective strictness, so schedules count); `www.bing.com` → `strict.bing.com`; `duckduckgo.com` (+ `www.`, `start.`) → `safe.duckduckgo.com`. IPv4 + IPv6 lines. Addresses are resolved at run time (daily; retry in 10 min on failure), **per family**: Windows returns no AAAA answers on a PC without an IPv6 route, so a family with no answer keeps the last/built-in addresses (`Target::fallback`, resolved 2026-11-26; Bing's moved from the long-published 204.79.197.220). DNS answers that are private/loopback/0.0.0.0 are ignored. Someone's own lines that map a managed name are commented out (`# block it. disabled: …`) and given back when SafeSearch is turned off; turning it off leaves the file byte for byte as it was. Written in place (keeps its ACL), read-only cleared and set again.
- **Browser policies** (`HKLM\SOFTWARE\Policies`): `disable_browser_doh` → Chrome/Edge/Brave `DnsOverHttpsMode=off`, Firefox `DNSOverHTTPS\Enabled=0, Locked=1`. `block_incognito` → Chrome/Brave `IncognitoModeAvailability=1`, Brave `TorDisabled=1`, Edge `InPrivateModeAvailability=1`, Firefox `DisablePrivateBrowsing=1`. `safe_search` also sets Chrome/Edge/Brave `ForceGoogleSafeSearch=1`, `ForceYouTubeRestrict` (2 on Strict, else 1), Edge `ForceBingSafeSearch=2`. A value we no longer want is deleted only if it still holds a value we would set (a policy someone set themselves stays). Browsers show "managed by your organization". Not covered: Opera, Vivaldi, other Chromium forks (they read their own policy keys), and browsers' built-in VPNs.
- **Family DNS** (`family_dns`): Cloudflare for Families (`1.1.1.3, 1.0.0.3` / `2606:4700:4700::1113, ::1003`) on every Ethernet, Wi-Fi and mobile adapter (`GetAdaptersAddresses` + `SetInterfaceDnsSettings`, Windows 10 2004+). Each adapter's previous servers (empty = automatic) go to `dns_backup.json` in the data folder **before** it's changed; turning it off puts them back (only where the servers are still ours). A new adapter getting family DNS isn't counted as tampering. The resolver cache is flushed after a change (`DnsFlushResolverCache`).
- **Re-applied if changed**: one `protect` thread asleep in `WaitForMultipleObjects` on: stop, config changed (`Ctx::protect_wake`, set when the app saves or a `config.json` is imported), the `etc` folder (`FindFirstChangeNotification`), `HKLM\SOFTWARE\Policies` and both `Tcpip(6)\Parameters\Interfaces` subtrees (`RegNotifyChangeKeyValue`), else every 60 s. After a wake it waits 0.5 s for the burst to settle, reads all three parts and writes only what differs (its own writes wake it once more and find nothing). A part that drifted while the wanted state didn't change is logged and recorded as `protection_restored {part}` in `events.jsonl` (S13 alerts on it). A part undone 6 times in 10 min rests until the window has passed (no fight with an antivirus that "cleans" hosts).
- **Stays on** when the service is stopped or the filter is paused (pause is for the screen filter). Removed on the dev `uninstall` (control 128) and when leaving `--console --enforce`. `--console` without `--enforce` is a **preview**: nothing on the system changes; `hosts.preview`, `policies.preview.txt`, `dns.preview.txt` in the data folder show what would be written.

## Installer + uninstall gate (S11)

- **MSI** (`installer/blockit.wxs`, WiX 5.0.2 as a repo-local .NET tool; `installer\build.ps1` → `target\installer\blockit-<ver>-x64.msi`, ~23 MB). Per-machine, x64. `Program Files\block it\`: service, agent, `blockit.exe`, app-local VC++ runtime (onnxruntime.dll needs it), `models\` (ORT + DirectML + int8 models). ACL **protected**: SYSTEM + Administrators full, Users read/execute. `%ProgramData%\blockit`: owner SYSTEM, SYSTEM + Administrators only, protected. Service `blockit`: LocalSystem, auto start, DACL = the dev install's `SERVICE_SDDL` (interactive users may start, never stop). Restart-on-failure 1/5/30 s is set **by the service itself at every start** (`set_recovery`; MSI's failure-actions table is unreliable; needs `SERVICE_CHANGE_CONFIG | SERVICE_START`). Start menu "block it.". `HKLM\SOFTWARE\blockit`: InstallDir, DataDir, ProductCode, Version. ARP: Windows Installer's own Apps entry is hidden (`ARPSYSTEMCOMPONENT`); the MSI writes its own `Uninstalllockit` entry whose Uninstall runs `blockit.exe --uninstall` (the app's "Remove block it." password form, then `msiexec /x /passive` elevated). A direct `msiexec /x` is still gated. **Restart Manager detect-only** (`MSIRESTARTMANAGERCONTROL=DisableShutdown`): full RM stopped the service + agents in `InstallValidate`, before the gate; `Disable` falls back to the legacy files-in-use check, which matches app-local `msvcp140.dll` against every process using System32's copy (~14 s, false "close these apps").
- **Approval** (`gate.rs`, `UiToService::ApproveUninstall`, protocol 4): the password typed again, or a partner's one-time **uninstall token** (`remote.uninstall_token`: Argon2id hash + expiry; S13 delivers it; used up on success; works while locked = the forgot-password path). Same throttle as unlock. The service writes `uninstall.ok` (DPAPI-sealed for SYSTEM, valid 10 min; deleted at every service start). Before a password is ever set, uninstall is free. Unreadable settings never open the gate.
- **Gate**: any MSI removal (`REMOVE`, incl. the old version during an update) runs `blockit_msica.dll!BlockitGate` (deferred, SYSTEM, right after `InstallInitialize`) → `blockit-service.exe msi-gate [--upgrade]`. No valid approval → exit 10, `uninstall_refused {by: installer}`, message box, the MSI cancels (1602) and nothing changed. Approved → control **128** (uninstall: agents exit, protections removed) or **129** (update: agents exit, protections stay), then (uninstall) the same clear again in case the service wasn't running, plus empty policy keys removed. The service log lines from the stop are copied into the MSI log. A commit action (`BlockitPurge`) deletes `%ProgramData%\blockit` and each profile's `%LOCALAPPDATA%\blockit`. Controls 128/129 without approval are ignored and logged (`uninstall_refused {by: service_control}`). A faked `UPGRADINGPRODUCTCODE` still needs approval. The dev `uninstall` goes through the same gate.
- **App**: Settings → "Uninstall or update": password → approve → `msiexec /x {ProductCode}` (UAC) and the app closes; "Allow an update" only approves. Lock screen → "Uninstall with a token from your partner".
- **Admins** can still force their way (delete the service, become SYSTEM): that's tamper (S13 alerts on the gap), not the gate's job. The gate stops the ordinary routes and every clean one.

## Detection cascade (agent)

```
focus/title change ─► [A] title+process rules ─► [B] browser URL vs blocklist ─► [C] UIA text scorer
                                                                                     │
DXGI frame (only if dirty rects) ─► GPU downscale ─► change gate (skip if <x% changed)
        ├─► [F] classifier 224² (changed image regions + image-like boxes found inside big ones (feed
        │        thumbnails at their own scale); whole-screen squares when ≥ 40% changed; ≤ 8 crops per scan,
        │        leftovers on the next idle ticks; clean crops cached by content while scrolling)
        │        ├─ score ≥ sure ─► block
        │        └─ score ≥ flag ─► [G] detector 320² (lazy-loaded) ─► confirmed: block · else "weak" (2 of 3 scans block)
        │        [H] checker (S16, OpenNSFW2 224², lazy-loaded): any crop that would block or vote "weak" is
        │            cleared if the checker's NSFW score < 0.1 (a second, independent opinion; no file = no veto)
        └─► [E] OCR on changed regions (rate-limited; needs full-res pixels, not the 2× mip) ─► text scorer
                                                     │
                         decision engine (strictness, allowlist, schedule, hysteresis)
                                                     │
                     overlay blur / block card / close tab  +  log event
                     (S16b: a few explicit words → word boxes instead of the card)
```

- **Word blur (S16b)**: see "Word blur" below. Text that would block but has at most 3 matches, all of them blurrable words, gets small boxes over those words instead of the card.
- **Text scorer**: normalised (lowercase, de-leet `p0rn→porn`, strip spacing tricks), weighted term list + phrase list, context negatives (medical/education terms) to cut false positives. Lists shipped as compressed files, updatable.
- **Hysteresis**: need N positive frames to block, M clean frames to unblock → no flicker.
- **Scan scheduler** (S7, `win/pixels.rs`): poll every 500 ms; **motion deferral** (while ≥ 25% of the screen keeps changing, only the latest frame is kept and classified when motion pauses, or every 2 s); **battery mode** doubles the interval; **self-throttle** doubles it again (≤ 4×) while the scan thread uses > 0.6% of all cores; the thread runs at below-normal priority.
- **Game mode** (S7, `game.rs`): only for a *recognised* game (Game Bar's known games, store library folders, the user's list) that is fullscreen in front; browsers and video/photo apps never count, so fullscreen video keeps full scanning. Duplication is released (it can stop independent flip), one frame of the game's monitor is checked every 20/10/4 s (Relaxed/Standard/Strict), title/process checks keep running, and a game blocked by its title/process is minimised (screen-only blocks never minimise a game: owner decision, S8). **The pixel model never blocks a game alone** (owner decision, S11: Fortnite frames scored up to 1.0): the agent ignores pixel verdicts for the game window (and lifts a pixel block made before game mode was known); a flagged game frame is read by OCR instead and only explicit text blocks it (re-read every 2 s while covered). So in a game only blocked sites, the title/process and on-screen text block. OCR costs nothing unless the model flags a frame.
- **Stream mode** (S7, owner decision): while a streaming/recording app runs, the card and veil are visible to capture, so a stream shows the card, not what it covers. The scan then can't see under the card, so screen blocks clear on a title/URL change or when the window is closed/hidden.
- **OCR** (S7): settled changed regions (still for 1 s), ≤ 1 pass/s, ≤ 3 regions, full-res tiles read back for those rects only, browsers skipped (URL + UIA text cover them), engine freed after 20 s idle.

## Word blur (S16b)

Owner request (2026-12-06): blur the word, not the screen. When text has only a few explicit words (an article that mentions one), cover just those words and leave the rest readable; heavier text is still blocked.

- **Which words** (`blockit-detect/lists/blur.txt`, `blur.rs`): clearly explicit words only, normalised like the term list (leet, look-alikes, stretched letters). Owner decision 2026-12-06: site names, act words, porno/pornstar/hentai/milf/dildo/masturbat*/orgy/slut/boobs/titties/horny, **plus** the borderline groups porn/pornography, OnlyFans/Fansly, pussy/cock/tits/dick, whore/xxx. Never: sex, nude, naked, penis, vagina, nipple, breast, anal, erotic, escort (medical/neutral). Whole words only (`cockpit`, `Dickens`, `Essex` stay).
- **Blur or block** (`blur::decide`): term-scorer verdict Clean + blurrable words → boxes; verdict explicit/suggestive but **few matches (≤ 3, or one per 40 words in longer text: `blur::few`; a listicle naming a few such sites gets boxes, the sites themselves stay blocked by domain) and every match is a blurrable word** → boxes; otherwise the full block as before. (The per-length allowance came from a long Claude-app chat about the list being blocked whole.) Titles, URLs and domains are unchanged (a blocklisted site is still blocked).
- **Where the words are**: browsers (UIA): `WinContext::visible_words` finds the page's Document + `TextPattern`, builds the **viewport range from ~10 hit tests** (`RangeFromPoint` on a grid, earliest start to latest end; Chromium's `GetVisibleRanges` took 0.4–5 s on big pages, this takes 20–50 ms incl. ~14 ms to find the document), reads its text, then `FindText` per word (≤ 16 distinct), keeps whole words and boxes the **enclosing word range** (`ExpandToEnclosingUnit(Word)`, looked for at the found start ±3 characters), clipped to the viewport. Edge's `FindText` ranges themselves reported rects 2 letters right of the match. Only in the window the agent judged, and only while it's in front. Apps: OCR word boxes (`OcrLine.words`) of the regions OCR read; boxes only when the pass's text decides Blur.
- **Boxes** (`agent/words.rs`, `WordBoxes`): screen rects per window, ≤ 64, drawn 3 px larger as rounded `Cover::Blur` rects (the existing tint "blur" window, never showing pixels underneath). Not over a blocked window, a game, while paused; off when pixel scanning is off (nothing would notice motion).
- **Following scrolling** (never a stale box): the scan thread watches every box (plus the foreground browser window) and reports changed gate regions there (`ScanMsg::Moved`); **every box a change touches is hidden at once**. While boxes are up the scan polls every **120 ms** (`BLUR_POLL`; classification still at most every 500 ms: an early changed frame waits like motion does). Then the words come back once still: browsers re-locate **300 ms after the last change** (at least every 2 s while something keeps moving); apps: the changed region is "hot" and OCR re-reads it after **350 ms** still (instead of 1 s). Measured (Edge, wheel scroll): box hidden ~100 ms after the first wheel tick, back on the word's new position ~0.5 s after the page stops. A page/title change drops that window's boxes. A heavy part scrolled into view asks for a text re-read (which blocks).
- **Capture**: boxes are excluded from capture like the card, except in stream mode. In stream mode OCR sees our box, not the word, so a re-read only adds boxes; changes inside a box shown/hidden in the last 700 ms, grown by 40 px (more than one 32 px gate cell), are ours and don't count as motion (24 px was too little: our own box counted as motion, hid itself and came back, so boxes flashed). A re-locate that finds a word within 2 px of its box keeps the box (no redraw).
- **Budget** (dev agent, 2026-12-06, 8 cores): long Wikipedia article scrolled 3 notches every 2 s for 60 s: **0.40% CPU** (stream mode 0.42%), working set 25–26 MB avg, 31 MB peak, vs. 0.395% / 23 MB for the agent without word blur in the same scroll; 35 locates/min, 63 ms avg. One box up on a still page: 0.020% CPU.
- **False blurs** (real pages, 3 screens each, Standard): none on BBC News, the Guardian, NHS breast cancer + STI pages, Genesis 1 and Song of Songs 7 (WEB). Boxes only where the owner's list says: Wikipedia "Sex education" ("pornography") and KJV Revelation 17 ("whore").
- **Privacy**: logs and `--probe` give box/word counts only, never the words.

## Escape hatch (S16b)

Owner report (2026-12-06): stuck on a card with no way out, even on a false block (the card covered the tabs and title bar; a full-screen game held the mouse). Every card now has a way out that always works, with no password.

- **Get me out** (the card's primary button, all modes): browsers close the tab (Ctrl+W) when the window can be brought in front, else the window is minimised; apps are minimised with `ShowWindowAsync` (no request the app can ignore, `SW_FORCEMINIMIZE` as a fallback). A minimised window shows no card; it comes back covered if restored and still explicit.
- **Ctrl+Alt+Backspace** (`RegisterHotKey` on the watcher thread, `agent::GET_OUT_KEYS`): does "Get me out" for the covered window in front, else the topmost covered one. Works while a game holds the mouse. The card's hint line says so.
- **This is wrong** (false block; hidden on blocklisted adult domains): sends a counts-only `FalseBlockReport` (app name, no title/URL/text). **Self mode** (owner decision: no password): the card goes and the window is let off until its page changes (URL for browsers, else the title); a remembered site is forgotten. **Parent mode** (owner decision): the card stays, the button says "Request sent", and an `UnblockRequest` goes to the service (the cloud side of requests is still open, see ROADMAP).
- **Explicit sites remembered** (owner decision): page text heavy enough to block (not word boxes) remembers the site (host without `www.`) until the agent restarts; every page on it is then blocked as "This site is blocked." Search engines and big platforms (Google, Bing, YouTube, Reddit, X, Facebook, Wikipedia, …, `NEVER_REMEMBER`) are never remembered whole.

## Accuracy target: ≥ 99%

**Definition** (so we can prove it): on our held-out eval set,
- **≥ 99% of explicit incidents blocked** (recall), where an incident is an explicit image, or ≥ 1 s of explicit video, on screen;
- **≤ 1% of normal screens wrongly blocked** (false-positive rate), measured on everyday content: games, social feeds, swimwear/beach, medical, art, memes.

A single tiny model alone gets roughly 90–95%. We reach 99% without heavy models by stacking cheap, independent checks:
1. **Cascade agreement**: classifier flags → detector confirms → block. Cuts false positives without much cost (the detector only runs on the few frames that are flagged).
2. **Multiple signals**: URL/domain, title, page text, OCR text and pixels each give a score; the decision engine fuses them. Explicit content almost always trips more than one.
3. **Temporal voting**: video is checked over several frames, so one missed frame doesn't miss the incident.
4. **Tiling**: small thumbnails in a feed are classified at their own scale, not lost in a whole-screen downscale.
5. **Distillation**: train our ~1–3 MB model with a big accurate ViT as the teacher, so the small model inherits most of its accuracy. **S16:** the pipeline exists (`tools/train`: teacher labels, v1 fine-tune or MobileNetV4-small student, same I/O as v1), but without explicit training examples every candidate lost the recall proxy; it needs a positive set first (ROADMAP "After S16").
7. **Independent second opinion (S16)**: a different pretrained model (OpenNSFW2) must agree before a flagged crop counts. Two models with different training data rarely make the same mistake on a normal photo: Standard FPR 0.45% → 0.14% with the smoke screens unchanged (models/MODELS.md).
6. **Thresholds tuned on the eval set** for each strictness level (Strict leans toward recall, Relaxed leans toward precision).

**Eval harness first** (`tools/eval`): before any model ships, it must pass recall ≥ 99% and FPR ≤ 1% within the CPU/RAM budget. Each model change reruns it. If a cheap stack can't hit 99%, we spend more GPU (DirectML) before we lower the bar.

**Provisional gate (2026-11-25, owner decision):** there is no explicit eval set yet, so `tools/eval run` with no `explicit/` items checks FPR only and never lowers the built-in thresholds. Pixel scanning is on by default on that basis; recall is unmeasured until an explicit set exists.

## macOS (S18, S19)
Same OS traits as Windows (`blockit-core::platform`: `ScreenCapture`, `Ocr`, `Overlay`); the shared agent logic doesn't change. Minimum macOS 14.
- **Capture** `blockit-capture::mac::SckCapture`: one ScreenCaptureKit stream per display, scaled to the thumbnail size on the GPU (BGRA), then the same change gate. The content filter excludes our own app's windows (`exclude_own_windows`), because macOS 15+ may still capture windows marked `sharingType = None`. Needs Screen Recording permission (`screen_access` / `request_screen_access`). `quartz.rs`: pure Quartz ↔ Cocoa coordinate helpers (top-left vs bottom-left origin), tested on every platform.
- **OCR** `blockit-agent::mac::ocr::VisionOcr`: `VNRecognizeTextRequest` at the **Fast** level (Accurate measured 188 MB RSS and ~650 ms a page on the CI Mac vs 52 MB and ~32 ms for Fast; `--accurate` for checks), language correction off; word boxes from `boundingBoxForRange:` using UTF-16 ranges (`words::utf16_words`). Runs only on the gated crop, as on Windows.
- **Overlay** `blockit-agent::mac::overlay::MacOverlay`: borderless click-through veil windows (level above normal, all Spaces, full-screen auxiliary) for blur; cards are a veil plus a non-activating `NSPanel` (theme colours, 20 px radius, 1.5 px ink border, pill buttons). `sharingType = None` keeps them out of capture (ReadOnly in stream mode). Card buttons report through `take_events`. "Close tab" sends Cmd+W to a front browser when Accessibility is trusted, otherwise hides the app.
- **Dev modes** (`blockit-agent` on macOS): `--capture-bench`, `--capture-check` (proves our windows don't appear in capture), `--ocr-file`, `--ocr-bench`, `--demo`. Counts only in output, never screen text. With no mode it exits 1 (the full mac agent loop and `ContextSource` are S19).
- **Budgets** (same as Windows): SCK `minimumFrameInterval` caps the stream at 2 fps with a small queue; frames arrive already scaled down on the GPU, so the CPU only runs the gate on a ~1/2-size thumbnail; Vision runs only on changed regions (biggest 4, at most once a second) and picks the Neural Engine / GPU itself (we never set CPU-only). Measure on a real Mac with `tools/mac/measure.sh`.
- **Agent loop (S19)** `blockit-agent::mac::watcher`: one main thread (AppKit), sleeps in the overlay's run loop; `MacContext` gives front app, window title, browser URL and window text via Accessibility; the shared `Agent` decides. `--managed` when launchd runs it. Pixel scanning (SCK + classifier + OCR) is not in the loop yet.
- **Service (S19)** `blockit-service` on macOS is a root launch daemon (`/Library/LaunchDaemons/uk.cashroy.blockit.service.plist`). IPC is the same framed JSON over a Unix socket `/var/run/blockit.sock`; the kernel gives each peer's uid and pid, so agents are checked by exe path and UI requests share `ui::handle` (same password gate). Data in `/Library/Application Support/blockit/data` (root-only folder). The per-user agent is a LaunchAgent (Aqua sessions); the daemon re-bootstraps it if it's unloaded.
- **Installer (S19)** `installer/mac/build-pkg.sh` → unsigned `blockit-<ver>.pkg`; upgrades and `uninstall.sh` must pass `blockit-service pkg-gate` (approval ticket or no password). Unsigned until there is an Apple Developer account.
- **CI** `.github/workflows/ci.yml`: Windows and macOS (Apple silicon) runners build, clippy and test the workspace (tests that need no screen), then log the gate's per-frame cost (`blockit-capture` example `gate_bench`) and, on macOS, Vision's per-call cost on a page rendered by `tools/mac/text-image.swift`.

## Crate layout

```
crates/
  blockit-core/      shared types, config schema, IPC messages, crypto (Argon2id, DPAPI)
  blockit-detect/    text scorer, blur list (S16b), blocklists, ONNX wrappers, decision engine (pure, testable)
  blockit-capture/   DXGI duplication (Windows) / ScreenCaptureKit (macOS), GPU downscale, change gate
  blockit-agent/     binary: watchers, UIA, OCR, overlay (win/ and mac/ backends)
  blockit-service/   binary: service, enforcement, sync, watchdog, uninstall gate
  blockit-cloud/     Supabase client (auth, heartbeat, commands, reports)
apps/
  desktop/           Tauri settings app, blockit.exe (uses design/theme.css)
  partner-web/       static partner dashboard (GitHub Pages)
models/              ONNX models + MODELS.md (source, license, hash)
tools/               model conversion / eval scripts (Python)
design/              theme tokens from cashroy.github.io
```

## Accounts & remote model

- **Owner account** (the person being protected, or a parent) and **Partner accounts** (accountability partner / parent). A device belongs to one owner; partners are invited by code.
- **Local password** gates settings, pause, uninstall. Works fully offline.
- **Remote actions** (partner, from the web dashboard): pause filter for N min, approve an unblock request, change strictness, add allowlist entry, issue a one-time **uninstall token**, reset local password.
- Commands are written to a `commands` table, delivered by Realtime (fallback: poll every 60 s), **signed** on the partner's phone (Ed25519, S14b), single-use, expiring.
- **Offline-first**: device applies the last known config; command queue syncs when online.
- **Tamper alert**: device heartbeat every 5 min; a scheduled function flags devices silent for >30 min (while previously online) and notifies partners.

## Supabase schema (S12)

`supabase/migrations/` (3 files), tests in `supabase/tests` (PGlite, no Docker; see `supabase/README.md`).

- **Principals.** A **device** signs in with Supabase **anonymous sign-in** and owns exactly one `devices` row (`auth_user_id`); it's the "owner" of its data, so Self mode needs no human account. A **partner** (accountability or parent) is an email account linked by `partnerships(device_id, partner_id, role, display_name)`. A user is never both (checked by the RPCs). Config `remote.owner_user_id` = the device's auth user.
- **Pairing.** Device: `create_pairing_code()` → `XXXX-XXXX` (8 chars from 31, no 0/O/1/I/L, CSPRNG via `gen_random_uuid`), 10 min, one live code per device, only its SHA-256 stored. Partner: `claim_pairing_code(code, display_name)` → device id or NULL; single use; 10 wrong codes/hour per partner; max 5 partners per device; role = `parent` for parent-mode devices. A partner can leave (their quotes + verse picks go with it); a device can't drop a partner silently (S13: audited path).
- **Visibility.** A partner sees only their **own** partnership row, the devices they're paired with, and their own quotes/verse picks/commands; all of a device's partners see its events and unblock requests. A device sees only its own row and everything addressed to it. `anon` has no table or function grants at all. Helpers in schema `private` (not exposed by the API), `SECURITY DEFINER` with `search_path = ''`. Column-level grants stop devices editing `last_seen_at`, keys or ids, and partners editing devices.
- **Content to the device.** `quotes` (text ≤200, author ≤60, ≤200 per partner per device). `verse_picks` stores **references only** (USFM book code + chapter + verse or a range of ≤6), checked against `bible_books` (66 books, chapter counts); only while `devices.verses_enabled` (off by default, set on the device). No verse text column exists.
- **Remote (S13).** `commands(device_id, seq, kind, payload ≤2 KB, expires_at ≤7 d, signature, status)`: only via `issue_command()` (paired, non-anonymous, seq = per-device +1 under a row lock); device acks once via `ack_command()`. `uninstall_token` / `reset_password` payloads may hold only `{hash: $argon2id$…, expires_at_ms}`: the secret is made on the partner's phone and never reaches the server. `device_heartbeat()` sets `last_seen_at`. `device_events` is append-only (kind, category, exe name without path, domain, count, timestamp; no update/delete). `unblock_requests` created by the device (always pending), decided by a partner with `decide_unblock_request()`, which also queues `approve_unblock`/`deny_unblock`.

## Remote sync (S13)

`blockit-cloud` (client, OS-independent; WinHTTP transport on Windows: OS TLS + proxy, no extra crates) + the service's `cloud` thread (`blockit-service/src/cloud.rs` rules, `win/cloud.rs` thread). Migration `20261128000004_s13_sync.sql`.

- **Opt-in.** Nothing goes online until the owner turns on "online features" in the app's People page (password-unlocked). Registering = Supabase **anonymous sign-in** + a fresh **Ed25519 key** (seed from `BCryptGenRandom`) + `register_device`. Refresh token, device id, key seed and the upload cursor live in `cloud.dat` (`BLOCKITC` + DPAPI blob sealed for SYSTEM, like `config.dat`); the access token only in memory. Refresh tokens rotate: the new one is sealed to disk before it's used. A refused refresh marks the sign-in **lost** (the app says to turn online features off/on and pair again). Events are uploaded only from the moment it's turned on.
- **Pairing code on screen**: People page → `create_pairing_code` → shown big (`XXXX-XXXX`, 10 min, single use); while a code is up the device checks in every 20 s so the partner appears quickly. Partners can be **removed** from the device (`device_remove_partner`: audited `partner_removed` event for the others + a `partner_notices` row for the removed one).
- **Check-in** (`device_checkin`) every `remote.heartbeat_secs` (5 min): sets `last_seen_at`, returns the server clock, the partner list (mirrored into `remote.partners`) and the pending-command count. Failures back off 1 → 8 min (≤ heartbeat).
- **Commands**: a Realtime socket (Phoenix v1 over WinHTTP WebSocket, its own reader thread, heartbeat every 25 s from the cloud thread, dropped if silent 70 s) listens for `INSERT` on its own `commands` rows: only a **wake-up**. Commands are always read with `device_pending_commands()` (server clock + expiry in ms) and checked in `blockit_cloud::command::decide`: `seq > remote.last_command_seq` (else re-ack "already applied"), not expired by the **server** clock, payload parsed strictly, and (S14b) the Ed25519 signature required: one of the issuing partner's keys (sent with the pending commands) must verify `blockit-command-v2\n<device>\n<nonce>\n<kind>\n<canonical payload>\n<expires_ms>`; nonces of handled commands are kept until they expire (`remote.used_nonces`), so a replayed row is refused. Applying and storing the new `last_command_seq` is one sealed write; then `ack_command`. Without a live socket: poll every 60 s (live: every 5 min as a safety net). Retry the socket after 30 s doubling to 10 min.
- **What commands do**: `pause` (1–240 min) / `resume` (same path as the app's pause), `set_strictness`, `add_allow` (exe name or domain), `uninstall_token` → `remote.uninstall_token` (S11's gate checks it), `reset_password` → the new Argon2id hash becomes the password (lockout cleared, `password_reset` event). `approve_unblock` is rejected while the device sends no unblock requests (S15 turns the card button on); `deny_unblock` is a no-op.
- **Events** (`device_events`): new `events.jsonl` records mapped by `cloud::to_event` (blocks only with `reporting.send_block_counts`, domains only with `include_domains`, folded into counts per app/category/domain), at most once a minute, plus a last upload with 3 s timeouts as the service stops (after `ServiceStop` is recorded, so an approved uninstall's `uninstall_started` gets out before the MSI deletes the data folder). `detail` words: `service_stop` {shutdown, sleep, stop}, `service_start` {clean, unclean, wake}, `tamper` {service_gap, silent}, `protection_off` {hosts, browser_policies, dns}, `settings_changed` {sections}. Sleep/wake come from `SERVICE_CONTROL_POWEREVENT` (flushed at once). Rows the server refuses (4xx) are skipped, not retried forever.
- **Tamper cron**: `private.tamper_sweep()` every 5 min (pg_cron): a device last seen > 30 min ago whose last lifecycle event isn't a clean goodbye (`service_stop` shutdown/sleep, `uninstall_started`, `remote_off`) gets one `tamper/silent` event per silence (`devices.silent_flagged_at`, re-armed by the next check-in). A plain `service_stop/stop` (someone stopped the service) and agent-reported `service_gap`s are tamper signals themselves. Partners see these rows; push notifications come with S14b.
- **Budget**: nothing runs while online features are off. On: one thread asleep in `WaitForMultipleObjects` (wakes every 25 s for the socket heartbeat), one reader thread blocked in a WinHTTP receive, a check-in every 5 min.

## Web app (manage from your phone)

The website at `apps/partner-web` is a **Progressive Web App**: it uses a manifest and a service worker so it can be installed with "Add to Home Screen" (iOS Safari, Android Chrome, desktop). It opens full-screen with the block it. icon and works on a bad connection; commands queue until the phone is back online.

**App lock (every time it opens, or after 5 min in the background):**
1. **Face ID / Touch ID / fingerprint / Windows Hello** via **WebAuthn passkeys** (platform authenticator). Works in installed web apps on iOS 16+ and Android.
2. **PIN fallback** (6 digits). The PIN is never stored in plain text: it's checked server-side by a Supabase Edge Function against an Argon2id/PBKDF2 hash, with a lockout after 5 wrong tries.
3. Options: biometrics, PIN, or both; set during first login.

**Security model:** the passkey isn't just a screen lock. Its public key is stored in Supabase, and **sensitive actions** (pause filter, issue uninstall token, reset device password, change strictness) need a **fresh WebAuthn assertion verified by an Edge Function**, so a stolen login session alone can't turn the filter off. Routine viewing only needs the app lock.

Extras: push notifications for unblock requests and tamper alerts (Web Push; iOS supports it for home-screen web apps on 16.4+).

**Built in S14** (`apps/partner-web`, `supabase/functions/auth-extra`, migration `…05_s14_partner_auth.sql`; hosting/email steps in `docs/SITE.md`):
- **Accounts**: Supabase email + password (partners stay `auth.users`, so S12/S13 RLS is unchanged). Optional **passkeys** (`public.passkeys`: partners list/rename/remove their own; only the Edge Function inserts). `auth-extra` (Deno, `@simplewebauthn/server`, logic in `handler.ts` so Node tests run it) does register/login with one-use challenges (`private.passkey_challenges`, 5 min), user verification required, counter check, then issues a normal session (admin magic-link token verified on the spot, no email). RP ID = the calling origin's hostname, origins from `config/site.json`.
- **Recovery code** (24 chars, ≈119 bits) shown once after the first sign-in; only its SHA-256 is stored (`private.recovery_codes`); `recover` resets the password and is single use. **Lockout**: `private.auth_failures`, 5 per key (passkey / account) or 30 per IP hash in 15 min; password sign-in: Supabase's per-IP limit + 5 wrong tries per email on the phone (Supabase's password hook is a paid feature).
- **Site address** in `config/site.json` only; `tools/site-config.mjs` generates the copies (web, function, desktop pairing hint). Old addresses redirect client-side.
- **Secrets for the PC** (uninstall token, temporary password: 12 chars) are made on the phone and sent as Argon2id PHC (m=19456, t=2, p=1, same as `blockit-core::crypto`; a fixture test proves the device accepts them).
- **PWA**: manifest, service worker (shell only; Supabase never cached), offline queue in localStorage, Realtime refresh on `device_events`, `commands`, `unblock_requests`. CSP in `_headers` (`'wasm-unsafe-eval'` for the Argon2 WASM).
- **QR pairing + co-parents**: the PC's pairing QR / invites carry `<site>/app/#/pair/XXXX-XXXX` (QR drawn locally on PC and phone; scanned by the phone camera app or the in-app scanner, BarcodeDetector or jsQR, nothing uploaded). A parent can invite another parent to their Parent-mode devices (`create_partner_invite`, 24 h, single use, claimed through `claim_pairing_code`); co-parents see each other (`device_partners`), Self-mode partners don't and are only added from the PC.
**Built in S14b** (migration `…07_s14b_lock_sign_push.sql`, `auth-extra` actions, new function `push-send`):
- **Fresh check ("step-up")**: `private.stepup_grants`, 5 min. Opened by a passkey assertion for one of the account's own passkeys (`stepup-options/verify`, also unlocks the app lock) or by a sign-in in the last 5 min (`stepup_from_signin()` reads the JWT `amr` timestamps; the site calls it after every sign-in; password accounts can re-enter the password in the "Confirm it's you" dialog). Needed for: pause, set_strictness, add_allow, uninstall_token, reset_password, approve_unblock (`private.command_is_sensitive`), adding a passkey, adding a signing key, setting the PIN, deleting the account. Sensitive commands are never queued offline.
- **Signed commands**: each phone makes a non-extractable WebCrypto Ed25519 key (IndexedDB, per account) and registers its public half in `partner_keys` (`add_signing_key`, needs a fresh check; partners list/remove their own on Account). `issue_command(device, kind, payload, expires_ms, nonce, signature)` and `decide_unblock_request(…)` take the phone's nonce, expiry and signature; the old unsigned versions are gone. Canonical JSON = compact, keys sorted (`sign.js` / `keys.rs canonical_json`, shared test vector).
- **App lock** (`lock.js`): per account on the phone; on open and after 5 min hidden; passkey (server-checked online, local WebAuthn check offline) or a 6-digit PIN checked by `pin-verify` (PBKDF2-SHA256 300k, salted, `private.app_pins`; trivial PINs refused; 5 wrong tries delete it and sign out). Offered after the first sign-in (`#/lock-setup`).
- **Web Push**: `push_subscriptions` (own only, ≤10), triggers fill `private.push_outbox` on unblock requests and alert events (tamper, service_stop/stop, uninstall_*, protection_off, remote_off, partner_removed, partner_left) and wake `push-send` with pg_net; pg_cron catches up each minute. `push-send` (no caller secret: it only sends what is queued) encrypts per RFC 8291 and signs VAPID (RFC 8292) with WebCrypto; 404/410 subscriptions are removed. Text: PC name + what kind of thing happened, never screen content. VAPID public key in `config/site.json`, private key only in the function secret `VAPID_PRIVATE_KEY` (`tools/vapid-keys.mjs`).
- **Delete my account**: Account page, retype the email + fresh check → `delete-account` deletes the auth user; everything cascades; the devices' other partners get a `partner_left` event (also logged when a partner leaves a device).

## Streaks, quotes, verses, support screen (S15)

- **Streak + stats** (`blockit-core::stats::Streaks`, service `stats.json`): local calendar days (`GetLocalTime` → day number). Every `Record` the service logs is tallied (blocks by kind, pauses, "I'm struggling"); 120 days kept. **Streak = whole days since the last block of a blocklisted adult site or explicit text**; pixel-only blocks don't end it (model false positives, S5), pauses and "I'm struggling" never do. Counting starts at the first service start. The app's **Stats** page (`GetStats`, works locked): streak, best, 14-day bars, week/30-day counts, the in-use recall counter (S6).
- **Quotes** (`blockit-core::quotes`): built-in pack `crates/blockit-core/data/quotes.txt` (≈240, `text|author`, empty author = our own line, ≤200 chars, ~15 KB, embedded). Personal pool = partner quotes + own quotes (+ partner and own verse picks while verses are on); built-in pool = the pack (+ the Suggested verses while verses are on). **50% personal** when the personal pool has anything; the last 8 are never repeated. The agent picks one per covered window when its card first shows (kept across redraws); the service picks for the support screen. Partner content is cached in the sealed config (`content.partner_quotes/partner_verses`, read from `quotes` / `verse_picks` every 30 min and when the Block card page asks), so it works offline.
- **Bible (WEB, public domain)**: `data/bible/web.pack` (1.6 MB) made by `tools/bible-pack.mjs` from eBible.org's `engwebp_vpl.zip`; installed as `bible-web.pack` next to the exes. Header (~21 KB JSON: book/chapter offsets) + one raw-DEFLATE chunk per chapter, so a verse costs one seek + one small inflate (`blockit-core::bible`, `miniz_oxide`). Nothing is opened until verses are on and a card or the support screen needs one. Curated **Suggested** set: `data/verses/index.json` (323 references with topics, all ≤240 chars: `node tools/bible-pack.mjs --check`). Verse cap on the card: **240** chars (1 Corinthians 10:13 is 229); quotes 200. Longer verses show in the pickers marked "Too long for the card" and can't be added. The website gets `dist/bible/<BOOK>.json` (one book per file, cached by the service worker when opened), `index.json` and `suggested.json`, built from the same pack.
- **Verse switch**: asked in first-run setup ("Show Bible verses?", Yes/No of equal weight, nothing pre-chosen), and changeable later **without the password** (`SetVerses`, works locked: lock screen link + Block card page). The service pushes `devices.verses_enabled` (partners may only pick verses while it's on).
- **Pickers** (app `ui/verses.js`, website `src/verses.js`): list-based, our theme, no `<select>`/`confirm()`/`prompt()`: search (a reference like "1 cor 10:13" / "Psalm 46", a topic, or words of a Suggested verse), "Suggested" / "Browse the Bible" pills, topic pills or Book → Chapter pills, rows (reference in 900 + text + pill Add/Added), picked list with Remove. Own picks (app) are saved with the other settings; partner picks are stored as references (`verse_picks`).
- **"I'm struggling"**: on Home, the lock screen and every block card (card button → `blockit.exe --struggling`, which opens straight on the support screen, no password). Support screen: a slow breathing guide, one quote ("Another quote"), a few ideas, "I'm OK now". `Struggling` is recorded (`Record::Struggling`); with `content.struggling_notice` (default on, People → "What they see") it becomes a `struggling` event → a gentle push to partners ("They pressed "I'm struggling". A kind message could help."). Nothing else is sent. No tray (the app has none by design).
- **Weekly summary** (`reporting.weekly_summary`): 7 local days, sent once a week after counting started (`cloud::weekly_summary`), via `device_weekly_summary(...)` (migration 08: `weekly_summaries`, counts only; partners read them; one push per summary). Skipped (and marked done) with no partner or the switch off. Dashboard: "This week" panel.
- **First-run setup** (app `ui/setup.js`, works before a password exists: the service treats a fresh install as unlocked until `SetupPassword`): (1) one screen, sign-in form (email + password, "Continue with Google", "Create account") beside a **live pairing QR** ("or scan with your phone", the code under it, refreshed every 9 min) and "Use on my own (Self mode)" under both; showing it turns online features on (`enable_remote` with the PC's name) and makes a code. Sign-in uses the parent's session **once** in the app process (`account.rs`: password grant or Google PKCE via the system browser + a `127.0.0.1` loopback redirect) to `claim_pairing_code` this PC's code, then signs that session out; nothing is stored. Self mode turns online features off again (nothing paired). (2) Who it's for (sign-in preselects My child). (3) Verses. (4) The password. Mode changes reach the server through `device_set_mode` (migration 08: partner roles follow the mode).
- **Budget**: nothing runs until used: the pack is text in the binaries, the Bible pack is opened on the first verse (header only in memory), the picker loads on the Block card page, the support screen only when pressed. The cloud thread adds two small reads per 30 min while online.

## Data that leaves the device
Counts, category, timestamp, app name, (optionally) domain; S15 adds the weekly summary (counts + streak days), the verse switch and the mode. **Never** screenshots or screen text. The app's update check (S17) asks GitHub for the newest release and sends nothing about the user.
