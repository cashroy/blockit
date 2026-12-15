# block it. — Mac test pack

This is a test build, not the finished Mac app. It checks four things on a
real Mac: that it can see the screen, read text, draw its cover over a
window, and stay light while you game or stream. It does not block anything
yet. Plan on about 20 minutes.

What's in the zip:
- `blockit-agent`, the test program. It runs on both Apple silicon and Intel Macs.
- `measure.sh`, which measures how much CPU and memory it uses.
- this guide.

## 1. Download and unzip

1. Open the link you were sent, and download `blockit-mac-test.zip`.
   - If the link is a **GitHub release page**, click `blockit-mac-test.zip` under "Assets".
   - If it's an **Actions run page**, sign in to GitHub, scroll down to "Artifacts" and click `blockit-mac-test`. That download is a zip with another zip inside: open both.
2. Double-click the zip in Downloads. You get a `blockit-mac-test` folder.
3. Open **Terminal** (press Cmd+Space, type `Terminal`, press Return).
4. Type `cd ` with a space after it. Drag the `blockit-mac-test` folder into
   the Terminal window, then press Return.

## 2. Get past Gatekeeper (it isn't signed by Apple yet)

In Terminal, paste this and press Return:

```
xattr -dr com.apple.quarantine . && chmod +x blockit-agent measure.sh
```

If macOS still says "blockit-agent can't be opened":
1. Open System Settings → Privacy & Security.
2. Scroll down to "blockit-agent was blocked" and click **Allow Anyway**.
3. Run the command again and click **Open**.

(For an app you'd use right-click → Open, but `blockit-agent` is a Terminal program, so this is the way.)

## 3. Grant Screen Recording and Accessibility

The permissions go to **Terminal**, because Terminal runs the test.

1. Open System Settings → Privacy & Security → **Screen & System Audio Recording**
   (called "Screen Recording" on older macOS). Turn **Terminal** on. If it isn't listed,
   click +, then Applications → Utilities → Terminal.
2. Do the same under Privacy & Security → **Accessibility** (on newer macOS it is called **Device Control and Data Access**). If you can't find it, run `open "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"` in Terminal to open it directly.
3. **Quit Terminal completely** (Cmd+Q) and open it again, so the permissions take
   effect. Then `cd` into the folder again, as in step 1.4.

To remove these after testing, turn Terminal off in both lists.

## 4. Run the four checks

Paste each line, press Return and wait for it to finish. Keep a normal
desktop showing (a web page with text, or Finder). Nothing explicit needed.

| Command | What happens | How long |
|---|---|---|
| `./blockit-agent --capture-check` | A small box flashes. Last line should say PASS. | a few seconds |
| `./blockit-agent --capture-bench 30` | Captures the screen quietly, then prints timings. | 30 s |
| `./blockit-agent --ocr-bench 30` | Reads the text on screen, then prints counts and timings. It never prints the text itself. | 30 s |
| `./blockit-agent --demo 20` | After 2 s the red **block it.** card covers the window in front (Terminal), with a blurred box in the top-left corner, for 20 s. Click **This is wrong**: a line should appear in Terminal afterwards. **Close** really closes the window underneath (with Accessibility on, that's the Terminal window), so try it last, then reopen Terminal. | 22 s |

Also, while `--demo` is showing, take a screenshot (Cmd+Shift+3) and look at it yourself. The card should **not** appear in it. That is on purpose, so screen capture and OBS don't record the card. Don't send the screenshot.

## 5. Measure the cost (idle, then gaming or streaming)

1. **Idle:** close other apps, then run:
   ```
   ./measure.sh 60
   ```
   It takes about 4 minutes and prints one line per mode.
2. **Under load:** start a game, or a full-screen video, plus **OBS** recording or
   streaming. Run `./measure.sh 60` again from Terminal and go back to the
   game or video while it runs. When it finishes, check whether the game or
   recording stuttered, and say so.

## 6. Try it for real (everyday use, 10 minutes)

The agent now runs on its own. It isn't installed, and it checks window titles, web addresses and the text apps expose. It doesn't scan the screen's pixels yet. This step checks that it stays out of the way.

1. In Terminal, run:
   ```
   ./blockit-agent --verbose
   ```
2. Leave it running and use the Mac normally for about 10 minutes: Safari or Chrome, Mail, Finder, YouTube, a game. Every minute a `usage:` line shows its CPU and memory.
3. A red card should **not** appear on ordinary pages. If one appears on something harmless, click **This is wrong** and note which app it was (the app only, not the page).
4. Press Ctrl+C in Terminal to stop it.

## 7. What to send back

Copy and paste **only the text** Terminal printed, for steps 4, 5 and 6. Also send:
- your Mac model and chip (Apple menu → About This Mac) and the macOS version;
- whether the card showed and its buttons worked;
- whether the card stayed out of your screenshot;
- whether anything stuttered under load;
- for step 6, whether a card ever showed on something harmless, and in which app.

Never send screenshots or screen recordings, and nothing explicit. Only the text output.
