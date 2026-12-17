# block it. on a Chromebook

On ChromeOS, block it. is a Manifest V3 Chrome extension (`apps/chrome-ext`). It is the same blocker as the PC app, cut down to what a browser extension may do. It works in the Chrome browser only: it cannot see Android apps or Linux apps on the Chromebook.

## What it does

| Part | How it works on a Chromebook |
|---|---|
| Pictures | `chrome.tabs.captureVisibleTab` of the tab in front, JPEG quality 85. At most one capture a second, 450 ms after the page stops changing, and only when something changed (scroll, load, resize, tab switch). The frame is halved with 2×2 box averages to at most 1024 px wide, the same scale as the PC. |
| Models | The same three int8 ONNX models (classifier, detector, checker), the same thresholds and the same cascade, all run by ONNX Runtime Web (WASM, one thread) in an offscreen page. The page closes 30 s after the last scan, which gives the memory back. |
| Text | Page text goes through the same Rust text scorer, compiled to WASM (`apps/chrome-ext/wasm`). Single words are blurred in place, and a page that is mostly explicit gets the block card. |
| Sites | The same adult-domain list. A listed site is replaced by the block card before it loads. |
| Block card | Uses `design/theme.css`, with "Get me out" and "I'm struggling", like the PC. |
| People | The same Supabase project, pairing codes and partner site. The device shows as "Chromebook". |
| Password | Changing strictness, the allow list or the mode needs the password, as on the PC. |

## Privacy

No screenshot, page text or URL ever leaves the device. A capture lives only in memory for the one scan and is then dropped. Only counts, categories, times and the word "Chrome" as the app name go to Supabase, as on the PC. JPEG at quality 85 moves model scores by about 0.01, which is well inside the margins.

## Install (unpacked, free)

The Chrome Web Store charges a **one-time $5 USD developer fee**. That has not been paid (it's an owner decision), so for now the extension ships as a zip on GitHub Releases.

1. Download `blockit-chromebook-<version>.zip` from the latest GitHub release and unzip it into a folder that will stay put (for example `My files/blockit`).
2. Open `chrome://extensions`, turn on **Developer mode** (top right) and click **Load unpacked**. Choose the unzipped folder.
3. Under **Details**, turn on **Allow in Incognito**. The extension runs as "spanning", so incognito tabs are covered too.
4. Click the block it. icon, set a password and, if wanted, pair with a person.

Updates are manual: unzip the new version over the same folder, then click the reload arrow on `chrome://extensions`. Since S21 the extension checks once a day and shows a red ↑ badge and the steps in its popup when a newer release is out; the parent's dashboard shows "Needs updating" too.

## Locking it (parents)

An unpacked extension can be removed by anyone who can open `chrome://extensions`. To lock it, use one of the two options below.

### Family Link (a child's Google account)

Family Link supervises the child's account on the Chromebook.

1. In the Family Link app, go to the child > **Controls** > **Google Chrome** (or **Content restrictions > Google Chrome**).
2. Choose **Try to block explicit sites**. That is Google's own SafeSearch filter, and it backs up block it.
3. Under **Permissions for sites, apps and extensions**, turn **off** the child's ability to add extensions without asking you.
4. Turn off **Developer mode** for the child: supervised accounts can't load unpacked extensions or open developer tools. A parent therefore has to set things up for an unpacked extension: install it from a parent-owned session, or, best, use the Web Store version once it exists (see "Still open").

Family Link can't force-install an unpacked extension, so for a supervised child the real lock comes once block it. is in the Web Store (the child then can't remove an extension a parent approved). Until then, Family Link's own explicit-site filter is the main lock and block it. is an extra layer.

### Google Admin console (school or managed Chromebooks)

For Chromebooks enrolled in a Google Workspace or Education domain:

1. Go to **Admin console > Devices > Chrome > Apps & extensions > Users & browsers**, and pick the organizational unit.
2. **Force-install** the extension. Users can't disable or remove a force-installed extension.
   - From the Web Store: add it by its store ID (once it is listed).
   - Self-hosted now (free): pack the folder as a `.crx` from `chrome://extensions` > **Pack extension**, host the `.crx` plus an update manifest XML on any HTTPS host, then add it via **Add from custom app** with the extension ID and the update URL. Keep the `.pem` key private, because it fixes the extension ID.
3. In the same policy, set **Incognito mode** to *Disallow* (or allow the extension in incognito), and set **Developer tools** to *Never allow* so the extension can't be inspected or stopped.
4. Optionally block `chrome://extensions` with the URL blocklist.

The same settings are the `ExtensionInstallForcelist`, `IncognitoModeAvailability` and `DeveloperToolsAvailability` policies if you manage Chrome with policies directly.

## What partners can and can't do on a Chromebook

Every command is signed on the partner's phone and checked by the PC's own Rust code (signature, expiry, sequence, replay) before anything changes.

- **Pause, resume, strictness, allow a site**: as on the PC. "Allow an app" has no meaning on a Chromebook.
- **Reset password** (S26): the partner's temporary password becomes the password.
- **Uninstall token** (S26): kept until it expires. "Remove block it." in the popup takes the password or the token (one use), tells the partners, then removes the extension. On a child's Chromebook the real lock is Family Link or the Admin console: an extension can't stop chrome://extensions on its own.
- **Unblock requests** (S26, same shape as the PC after S25): in Parent mode with a partner paired, "Ask a parent" on the card sends a request (the app "Chrome", the site's host and the category, never the URL or page text). While it waits the Chromebook checks in every 30 s for up to 10 min. Approve lets off that page only, for the minutes chosen or until the page changes; deny makes the card say "Kept blocked". When the card goes (closed, moved on, let off with the password, browser restart), the request is withdrawn (`device_withdraw_unblocks`, from S25).
- **"This is wrong" settings** (`set_wrong_policy`): not on Chromebook yet. The card has no wait or daily limit; Self mode lets the page off at once, Parent mode needs the password or a partner's approval.

## Accuracy and speed

- The image gate is still **provisional**: false positives are measured, recall is not (there is no explicit eval set). Never quote a recall number.
- The models are the PC's, but ONNX Runtime Web's int8 math differs a little from the native runtime, so borderline images can score slightly differently. On the S20 smoke set, Chrome blocked 12 of 20 screens where the PC blocked 15 of 20. On 60 normal photos it falsely blocked none.
- Measured on an 8-core Windows PC in headless Chrome:
  - Idle: about 0.01% of all cores, with the extension process at about 37–41 MB private memory.
  - Scrolling a picture feed: about 3% of all cores (25% of one core), and about 135 MB while the models are loaded. That drops back to about 35 MB about 30 s after the last scan.
  - One scan takes 0.3–1.3 s (one thread).
- On a low-end Chromebook (ARM or Celeron, 4 GB), expect scans to be 2–4× slower. The one-a-second limit keeps it from piling up, and nothing runs while the screen doesn't change.
