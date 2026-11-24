# block it — Research Notes

_Compiled 2026-11-24. These are the findings behind the decisions in [ARCHITECTURE.md](ARCHITECTURE.md)._

## 1. The gap we're filling

Free tools mostly block **URLs and DNS** (LeechBlock, Cloudflare 1.1.1.3, CleanBrowsing, hosts lists). They miss:
- explicit content inside apps (Discord, Reddit app, Telegram, games, image viewers, video players)
- content on "clean" domains (social media, image hosts, search image results)
- anything offline (downloaded files)

Paid accountability tools (Covenant Eyes etc.) do screen analysis, but they upload screenshots to the cloud and cost money. **Nothing free, local, and screen-based exists for Windows** that we could find. That's the gap.

## 2. Ways to detect explicit content (cheapest first)

| # | Signal | Cost | Catches | Notes |
|---|--------|------|---------|-------|
| A | Foreground **process name + window title** | ~0 | Titles of sites/videos/files | `GetForegroundWindow` + `GetWindowText`. Event driven (`SetWinEventHook`), no polling. |
| B | **Browser URL** via UI Automation | very low | Domain-level | Read the address bar of Chrome/Edge/Firefox/Brave/Opera. Match against a compressed domain blocklist. |
| C | **On-screen text via UI Automation** | low | Page text, chat text, captions | Many apps expose their text through the accessibility tree. No pixels needed. |
| D | **DNS / hosts layer** | ~0 | Whole domains, system-wide | Point DNS at a family resolver, force SafeSearch via hosts (`forcesafesearch.google.com`, `restrict.youtube.com`, `strict.bing.com`), disable browser DoH via policy so it can't be bypassed. |
| E | **OCR** of changed screen regions | medium | Text inside images, games, video | `Windows.Media.Ocr` is built into Windows, offline, free. **Verified S6 (2026-11-25): works from our unpackaged exe, no package identity** (Win10 19045, en-GB engine). ~17 ms for a 600×300 crop, ~50 ms for a full 1080p screen, +10.5 MB on first use. Needs full-res text: at the 2× DXGI mip, text under ~20 px is lost. Fallback (tiny ONNX text detector + recognizer) not needed on Windows. |
| F | **Image classifier** (SFW/NSFW) on screen frames | medium | Explicit images/video | Tiny CNN, runs only when the screen actually changed. |
| G | **Object detector** (body-part localisation) | higher | Tells us *where* to blur | Only runs after F says "suspicious". |

Running these as a **cascade** (A→B→C→D always-on, E/F only when the screen changes, G only when F fires) is what keeps it light.

## 3. Models

| Model | Size | Input | License | Use |
|-------|------|-------|---------|-----|
| GantMan `nsfw_model` (MobileNetV2) | ~2.5–3.5 MB int8 ONNX | 224² | MIT | v1 classifier (5 classes: drawings / hentai / neutral / porn / sexy). Convert Keras → ONNX → int8. |
| MobileNetV4-conv-small (timm) fine-tuned | ~1 MB int8 | 160² | Apache-2 backbone | v2 classifier we train ourselves. One public write-up got ~65 ms in WASM; native ORT will be much faster. |
| NudeNet 320n (YOLOv8n) | ~12 MB ONNX | 320² | ⚠ **AGPL-3.0** (Ultralytics base) | Localising exposed body parts for region-blur. License affects how we ship. |
| ViT NSFW (Falconsai / AdamCodd) | 50–350 MB | 224² | Apache-2 | Too heavy for always-on. Useful as a **teacher** to label data for our small model. |

Runtime: **ONNX Runtime** (`ort` crate) with CPU + optional **DirectML** (works on any DX12 GPU incl. your RX 560, AMD/Intel/NVIDIA).

## 4. Screen capture on Windows

- **DXGI Desktop Duplication**: gives **dirty rects** and **move rects** per frame, so we know exactly what changed and can skip unchanged frames for free. GPU-side texture, we downscale on GPU before copying to CPU. Best fit.
- **Windows.Graphics.Capture**: simpler, per-window capture, reportedly very low overhead, but no documented dirty rects. Fallback path.
- Capture **must run in the user's session**, not in a Windows service (session 0 can't see the desktop). → two-process design.

## 5. Showing the block

- Topmost, click-through, layered overlay window.
- `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` (Win10 2004+) so **our own overlay isn't captured** by our scanner (otherwise we'd scan our blur and loop). Microsoft notes it isn't a security feature; fine for our use.
- Actions by strictness: blur region → black out window → full-screen block card → close tab (`Ctrl+W`) / minimise app.

## 6. Staying light while gaming

- Event-driven (window focus change), not a busy loop.
- Adaptive scan rate: idle 0 fps, normal ~1–2 scans/sec only on change, burst briefly on big changes, back off when nothing changes.
- **Game mode**: detect fullscreen / known game exe → drop to context-only + a scan every few seconds; optionally rely on DirectML on GPU.
- Downscale to 224² on the GPU before readback (a few KB instead of 8 MB per 1080p frame).
- Pause on battery saver, locked screen, screen off.
- Settings UI is a separate app that is **closed** (0 MB) when you aren't looking at it.

Target budget: **< 1% CPU average, < 60 MB RAM** total for background parts.

## 7. Tamper / uninstall protection (honest limits)

What works:
- Core runs as a **Windows service under SYSTEM**; service DACL denies stop/delete to normal admins' easy paths; install folder ACL'd.
- Agent (user session) and service **watch each other** and restart each other.
- Uninstaller requires the **password or a remote unlock** from the partner.
- Config encrypted with DPAPI (machine scope) + Argon2id password hash.
- **Tamper alerts**: if a device stops sending heartbeats, the partner gets notified. This is the strongest protection — you can't silently remove it.

What can't be fully stopped: a determined admin (safe mode, reinstall Windows). Best practice we'll recommend in-app: the protected person uses a **standard (non-admin) Windows account**; the admin password is held by the partner.

## 8. Accounts & remote control backend

| Option | Free tier | Notes |
|--------|-----------|-------|
| **Supabase** | 50k MAU, 500 MB DB, 2 projects, Realtime | Auth + Postgres + Realtime out of the box. Free projects pause after 1 week inactivity (device heartbeats keep it active). |
| Cloudflare Workers + D1 | 100k req/day, no pausing | More DIY auth. Good plan B. |
| Firebase | Generous | Google lock-in, heavier SDK. |

Decision: **Supabase** for v1 (fastest to build), keep the API behind our own thin layer so we can swap to Cloudflare later.

## 9. Privacy principle

**No screen image ever leaves the device.** Reports to partners contain only counts, categories, times, and app names (configurable). This is the main differentiator vs. paid tools and must be stated loudly.

## Sources
- [Desktop Duplication API (Microsoft)](https://learn.microsoft.com/en-us/windows/win32/direct3ddxgi/desktop-dup-api) · [GetFrameDirtyRects](https://msdn.microsoft.com/fi-fi/library/hh404619.aspx) · [dxgi-capture-rs](https://docs.rs/dxgi-capture-rs/) · [Magpie capture comparison](https://github.com/Blinue/Magpie/wiki/Comparison-of-capture-methods)
- [SetWindowDisplayAffinity](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setwindowdisplayaffinity) · [WINDOWCOMPOSITIONATTRIB](https://learn.microsoft.com/en-us/windows/win32/dwm/windowcompositionattrib) · [IOActive on the flag](https://www.ioactive.com/the-drm-flag-that-isnt-drm/)
- [OcrEngine](https://learn.microsoft.com/uwp/api/windows.media.ocr.ocrengine) · [Windows.Media.Ocr namespace](https://learn.microsoft.com/uwp/api/windows.media.ocr) · [windows-rs OcrEngine](https://microsoft.github.io/windows-docs-rs/doc/windows/Media/Ocr/struct.OcrEngine.html)
- [NudeNet (PyPI)](https://pypi.org/project/nudenet) · [NudeNet ONNX on HF](https://huggingface.co/deepghs/nudenet_onnx) · [MobileNetV4 NSFW classifier](https://huggingface.co/taufiqdp/mobilenetv4_conv_small.e2400_r224_in1k_nsfw_classifier) · [1 MB NSFWJS alternative write-up](https://dev.to/matias_affolter/how-i-built-a-nsfwjs-alternative-thats-25x-lighter-1-mb-gzipped-and-runs-in-65-ms-wasm-23o3) · [nsfwpy-onnx](https://pypi.org/project/nsfwpy-onnx/) · [On-Device Content Moderation paper](https://arxiv.org/abs/2107.11845)
- [Supabase pricing](https://supabase.com/pricing) · [Supabase project pausing](https://supabase.com/kb/faqs/platform/free-project-pausing)
- [AlternativeTo: anti-porn apps](https://alternativeto.net/feature/anti-porn/)
