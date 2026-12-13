# block it.

A free blocker for explicit content on Windows. It reads what is on the screen and covers it, in any app, browser or game, online or offline. It stays light enough to leave running while you play or stream.

**Your screen never leaves your PC.** All scanning happens on the device. If you add a partner or a parent, they see only counts, categories, times and app names. They never see screenshots or screen text.

## What it does

- **Covers explicit content** on screen with a block card, in any app. A few explicit words get small boxes instead of a full block.
- **Locks the setup behind a password.** Pausing, changing settings and uninstalling all need the password, or a partner's OK.
- **Locks the browser and DNS.** It turns on SafeSearch, family DNS and browser policies, and puts them back if they're changed.
- **People** (optional): pair a partner or parent at [blockit.cashroy.uk](https://blockit.cashroy.uk). They can pause, resume or approve an uninstall from their phone.
- **Help when it's hard**: streaks, your own quotes or verses on the block card, and an "I'm struggling" screen.
- **Escape hatch**: every block card has "Get me out" and Ctrl+Alt+Backspace, which closes the tab.
- **Tray icon**: a red dot means it's protecting, a red ring means it's paused, and grey means it's not running.

## Install

Download the latest `blockit-<version>-x64.msi` from [Releases](../../releases) and run it. Then open **block it.** from the Start menu to set a password.

To update or uninstall later, first go to **Settings → Uninstall or update** in the app. This is by design: without it the installer refuses to run.

## Resource use

These are budgets, and each release is measured against them. Background parts use under 1% CPU on average and under 60 MB RAM, and must be fine while gaming. The image models are small int8 ONNX models (ONNX Runtime with DirectML). Text is read with Windows OCR and UI Automation.

## How it's built

| Part | Where |
|---|---|
| Windows service (SYSTEM): settings, password, DNS/browser locks, sync | `crates/blockit-service` |
| Per-session agent: screen scan, block card, word boxes | `crates/blockit-agent`, `crates/blockit-detect` |
| Tray icon | `crates/blockit-tray` |
| Settings app (Tauri) | `apps/desktop` |
| Partner website + dashboard (PWA) | `apps/partner-web` |
| Backend (Supabase: Postgres + RLS, one Edge Function) | `supabase/` |
| Installer (WiX) | `installer/` |

More detail: [Architecture](docs/ARCHITECTURE.md) · [Research](docs/RESEARCH.md) · [Roadmap](docs/ROADMAP.md).

### Build from source

You need Rust (MSVC), VS 2022 Build Tools, the .NET SDK (for WiX) and Python (to fetch the models).

```powershell
python tools\models\setup.py          # downloads + quantizes the models into models\
cargo build --release
cargo test
powershell -ExecutionPolicy Bypass -File installer\build.ps1   # -> target\installer\*.msi
```

## Accuracy

No model ships without passing the false-positive gate in `tools/eval`, which allows at most 1% of normal images to be blocked. Recall on explicit images is not yet measured against a real test set, so no recall figure is claimed.

## Licence

AGPL-3.0 (see [LICENSE](LICENSE)), the same licence as the NudeNet detector it ships. You may use, change and share it, but changed versions you share or run as a service must stay open under the same licence. The models in `models\` keep their own licences (`models/MODELS.md`).
