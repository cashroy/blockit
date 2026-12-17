# Testing the Mac app (S24)

For Claude Code on the Mac. Branch `claude/mac-app-08c365` (needs `mac-fixes`
merged first, as on that branch). Report **text only**: PASS/FAIL, numbers,
error lines, and block it.'s own labels. Never take or send screenshots or
recordings, and never copy other text from the screen.

Rules for Claude: ask before `sudo`, installing anything, or changing system
settings; the owner clicks the permission switches. Don't commit, push or post.

## 1. Build and install

```sh
git fetch origin && git checkout claude/mac-app-08c365
cargo build --release --locked -p blockit-service -p blockit-agent -p blockit-app
mkdir -p /tmp/bins && cp target/release/{blockit-service,blockit-agent,blockit} /tmp/bins/
sh installer/mac/build-pkg.sh /tmp/bins /tmp/pkg
```

(Or take `blockit-mac-pkg` from the branch's CI run: universal, same thing.)
If an older test build is installed, remove it first:
`sudo "/Library/Application Support/blockit/uninstall.sh"`.
Then the owner double-clicks `/tmp/pkg/blockit-<version>.pkg` (so the
Installer's last step runs as a person would see it).

## 2. What to check (owner clicks, Claude asks and notes)

1. **After install** the app opens by itself. Report: did it open, and on which
   screen (should be the setup welcome).
2. **Setup**: go through it (mode, password, partner step can be skipped).
   After the password, a **permissions** step lists Screen Recording and
   Accessibility with "Open settings". Each button should open the right
   System Settings page. Turn on **blockit-agent** in both. Report: did each
   row turn to the red-dot "on" state within a few seconds, without restarting
   anything? Then Home should not show "Two permissions left".
3. **Wording**: anything that still says PC, Windows, tray or Program Files?
   Quote block it.'s label and say which page.
4. **Menu bar** (red dot): "Open block it." opens the app (or brings it
   forward). "Pause" and "I'm struggling" behave as before. Report each.
5. **Status page**: shows the service and agent as running, and both
   permissions. Report any red rows.
6. **Partner / dashboard** (needs a phone or second browser): Settings ›
   partners › pair; open the code or QR on blockit's website; the device shows
   as **Mac** in the dashboard, "last seen" updates within a minute, and a
   paused/resumed command from the dashboard arrives on the Mac. Report each.
7. **Unblock request** (Parent mode, if paired): on a block card press "Ask"
   (or the app's unblock request); does it reach the dashboard? Report.
8. **Update notice**: Home shows no update error (no newer `vX.Y.Z-mac`
   release exists yet, so "up to date" or nothing is a PASS).
9. **Cost**, with the app **closed** for 60 s:
   `ps -o rss=,%cpu= -p $(pgrep -x blockit-service)` and the same for
   `blockit-agent` (budget: under 60 MB and under 1% CPU each). Then open the
   app, leave it on Home 30 s, and run it for `blockit` (a measurement only:
   the app isn't a background part). Close the app and check `pgrep -x
   blockit` prints nothing (no window process left behind).
10. **Uninstall from the app**: Settings › Uninstall or update › Uninstall.
    It asks the block it. password, then the Mac's administrator password.
    Afterwards report: `ls "/Applications/block it.app"` (should fail),
    `launchctl print system/uk.cashroy.blockit.service` (should fail), and
    whether the menu bar dot is gone.

## 3. Report

One plain-text block: macOS version and chip, each numbered item PASS/FAIL
with a short note, the numbers from 9, and any error lines the app or the
installer printed (`log show --last 10m --predicate 'process == "blockit"'
--style compact | tail -50` if something failed; strip anything that isn't
block it.'s own text).
