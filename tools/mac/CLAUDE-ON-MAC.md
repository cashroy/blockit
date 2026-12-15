# Running the Mac tests with Claude on the Mac

Paste the prompt below into Claude Code on the Mac (the Code tab of the Claude
desktop app, or `claude` in Terminal). Start it in the folder that holds
`blockit-mac-test` (usually Downloads).

**Permissions go to the app that runs the commands.** If Claude runs them from
the Claude desktop app, turn the Claude app on (not Terminal) under System
Settings → Privacy & Security → Screen & System Audio Recording, and under
Accessibility (called Device Control and Data Access on newer macOS). Then
quit and reopen the Claude app. If you use `claude` in Terminal, Terminal
needs them, as in MAC-TEST.md.

```text
You are helping test "block it." (a free screen-based blocker; repo
github.com/cashroy/blockit, public). I've unzipped the Mac test pack into
~/Downloads/blockit-mac-test. Read MAC-TEST.md in that folder first.

Run the tests and give me one plain-text report to send back to the Windows
side. Rules:
- Never take, keep or send screenshots or screen recordings, and never print
  or copy screen text. Only numbers, PASS/FAIL, app names and macOS settings.
- Don't change system settings yourself, don't use sudo, and don't install
  anything without asking me first. If a permission is missing, tell me exactly
  where to turn it on (Accessibility is called "Device Control and Data Access"
  on newer macOS) and wait.
- Don't push, commit or post anything anywhere.

Steps (from the blockit-mac-test folder):
1. `sw_vers` and `sysctl -n machdep.cpu.brand_string hw.memsize` (Mac model,
   chip, RAM, macOS version).
2. `xattr -dr com.apple.quarantine . && chmod +x blockit-agent measure.sh`
3. `./blockit-agent --capture-check`
4. `./blockit-agent --capture-bench 30`
5. `./blockit-agent --ocr-bench 30`
6. Tell me to look at the screen, then run `./blockit-agent --demo 20`. Ask me
   afterwards: did a card show, was it blank white or did it have the red
   "block it." text and Close / "This is wrong" buttons, where on screen was
   it, and did clicking "This is wrong" print a line? Don't click Close
   unless I'm ready: it closes the window underneath.
7. Idle cost: ask me to close other apps, then run `./measure.sh 60`
   (about 4 minutes).
8. Load cost: ask me to start a game or full-screen video plus OBS recording,
   then run `./measure.sh 60` in the background, tell me to go back to the
   game until it finishes, and afterwards ask whether the game or recording
   stuttered.
9. Optional, only if I say yes: install Rust with rustup (ask me first),
   `git clone https://github.com/cashroy/blockit`, run
   `cargo build --release -p blockit-agent`, and look into why the --demo card
   draws as a blank white panel (code: crates/blockit-agent/src/mac/overlay.rs;
   labels and buttons are subviews of a layer-backed NSView in an NSPanel).
   Try a fix locally and test it with
   `./target/release/blockit-agent --demo 20`. Don't commit or push: put the
   fix as a `git diff` in the report.

Budgets to check against: under 1% average CPU and under 60 MB memory, and
nothing may stutter while gaming or streaming. Finish with one report: the
Mac details, every command's printed output (it prints numbers only), my
answers to your questions, which budgets passed or failed, and the diff from
step 9 if you did it.
```
