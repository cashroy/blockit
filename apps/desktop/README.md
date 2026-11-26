# apps/desktop — block it. app (Tauri 2)

Password-gated settings (S9). Later: stats, streaks, account (S12–S15).

- `src/main.rs`: one Tauri command, `service`: a `UiToService` request (JSON)
  in, the service's `ServiceToUi` answer out.
- `src/link.rs`: the named-pipe client. Only talks to a pipe server in
  session 0 (the real service) or, in dev, `blockit-service.exe` next to
  `blockit.exe`, so a fake server can't collect the password.
- `ui/`: plain HTML/CSS/JS, no npm, no bundler. `build.rs` copies
  `design/theme.css` (and `design/fonts/` if the font files are there) into
  `ui/` before Tauri embeds it; those copies are git-ignored.
- `icons/`: placeholder red dot until the owner's icon arrives.

Build: `cargo build -p blockit-app --release` → `target\release\blockit.exe`.
No Tauri CLI needed (`custom-protocol` is on, so `ui/` is embedded).

Run it next to a service: `blockit-service --console` (dev) or the installed
service. The app stores nothing and has no tray or autostart: closing the
window ends it. WebView2 costs ~300 MB across its processes **while open**,
nothing after.

Design preview without the service: serve `ui/` plus a fake
`window.__TAURI__.core.invoke` (see ROADMAP S9 notes); opened as a plain page
the app shows "Can't connect".
