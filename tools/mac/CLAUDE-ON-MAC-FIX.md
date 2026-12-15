# Fixing block it. on the Mac with Claude Code

The test pack showed four Mac problems (ROADMAP "After S18"). This prompt lets
Claude Code on the owner's Mac pull the repo, fix them, test them on the real
Mac and push a branch. The lead session on the PC reviews the branch and merges
it into `main`.

Paste everything in the box below into Claude Code on the Mac (in an empty
folder, e.g. `~/code`).

```text
You are fixing the macOS side of block it. (always written lowercase with the
period), a free, local blocker for explicit content. The repo is public:
https://github.com/cashroy/blockit. Read CLAUDE.md, docs/ARCHITECTURE.md and the
"After S18" / "After S19" parts of docs/ROADMAP.md first.

Rules (these are strict):
- Privacy: no real screen content may leave this Mac. Don't take screenshots of
  my real screen, and don't read screen text out of apps. The only exception is
  the --demo card started with --show-in-capture on a desktop that shows only
  Terminal and the card: you may capture just that card's area with
  `screencapture -R` to check how it draws. Ask me each time first.
- Never commit personal details (my name, my Mac username, emails, paths
  under /Users/<name>) or secrets. Check `git diff --cached` before each commit.
- No sudo, no system setting changes, no installs, unless you ask me first and I
  say yes. Installing Rust with rustup is fine once I say yes.
- Work on a branch called `mac-fixes`, never on main. Commit each fix on its
  own with a clear message. Don't force-push and don't touch other branches.
- Keep the Windows build working: Mac code lives behind `cfg(target_os =
  "macos")` in crates/*/src/mac/. Don't change Windows files unless a shared
  file needs a small cfg change.
- Budgets are requirements: under 1% average CPU (of all cores) and under
  60 MB memory, and no stutter while I game or record. Measure, don't guess
  (tools/mac/measure.sh).

Setup:
1. Check for Rust (`cargo -V`). If it's missing, ask me, then install with
   rustup. Run `xcode-select -p` too; if the command line tools are missing,
   tell me (I'll run the installer myself).
2. `git clone https://github.com/cashroy/blockit && cd blockit` (or `git pull`
   if it is already here), then `git switch -c mac-fixes`.
3. `cargo build --release -p blockit-agent`. Terminal (or this app) needs
   Screen Recording and Accessibility (on newer macOS that's called Device
   Control and Data Access). Ask me to turn them on if a command says so.

Fix these, in this order. After each one, tell me in a few lines what changed
and what you measured, then go on.

A. The block card is blank. With `./target/release/blockit-agent --demo 20`
   every card is a plain white panel: no red "block it." heading, no text, no
   Close / "This is wrong" buttons, no rounded corners, and there is a second
   white box at the top left. It may stay up after switching apps. Code:
   crates/blockit-agent/src/mac/overlay.rs. The veil is an NSWindow filled with
   TINT (#fff4f3, almost white), so the "white panel" may be the veil with the
   card NSPanel missing, behind it, off screen or drawn at size 0. The top-left
   box should be the blurred box (INK coloured); check its colour and
   coordinates too (Quartz top-left vs Cocoa bottom-left, see main_height()).
   The app pumps events by hand (nextEventMatchingMask), so also check that
   windows get displayed. Done when: --demo shows the white rounded card with
   the ink border in the middle of the front window, the red heading, the text
   and working Close / "This is wrong" buttons (This is wrong prints a line);
   the blur box is dark; the card goes away when the window behind it closes;
   --capture-check still passes; a Cmd+Shift+3 screenshot still doesn't show
   the card (I'll check that one by eye).

B. OCR memory. `measure.sh 60` showed ocr-bench at 88–95 MB average (101 MB
   max) on a MacBook Air M2 (budget: under 60 MB). Code:
   crates/blockit-agent/src/mac/ocr.rs. Ideas: wrap each Vision pass in an
   autoreleasepool, release the CGImage / pixel buffers and the request
   handler after each pass, read smaller regions (--max-width), keep one
   VNRecognizeTextRequest. Done when: `measure.sh 60` with ocr-bench averages
   under 60 MB and under 1% of all cores, and still reads the same text
   (compare lines/words with before).

C. Pixel scanning on the Mac. The Mac agent only protects by window title, URL
   and accessibility text; the picture classifier isn't wired. Copy the shape of
   crates/blockit-agent/src/win/pixels.rs (500 ms poll, change gate, motion
   deferral, self-throttle above 0.6% of all cores, battery mode) using
   SckCapture + the existing ORT classifier (models from the `models-1`
   release, see tools/models) + Vision OCR on changed regions, feeding Agent.
   Done when: harmless browsing and a game give no false cards; `measure.sh 60`
   idle and under a game + OBS stays within budget. Ask me before downloading
   model files.

D. Only if A–C are done and I'm still here: the .pkg installer has never been
   installed. Build it with installer/mac/build-pkg.sh, then give me the exact
   commands to install it (I'll type the password myself) and check
   launchd, the agent and uninstall.sh (pkg-gate) with me.

Before each push: `cargo build --release -p blockit-agent`, `cargo test -p
blockit-agent`, and `cargo clippy -p blockit-agent` must pass on this Mac.
Then `git push -u origin mac-fixes`. If the push asks for a login, tell me and
stop; I'll sort it out (I can use `gh auth login`).

At the end give me one short text report to send back: what you fixed (commit
list), the numbers before and after (CPU, memory), what still fails, and
anything you weren't sure about. No screenshots, and no screen text.
```

## After the run

The owner tells the lead session "mac-fixes is pushed" and pastes the report.
The lead reviews `origin/mac-fixes`, checks the Windows build and CI still
pass, merges into `main` and records the numbers in ROADMAP/HISTORY.
