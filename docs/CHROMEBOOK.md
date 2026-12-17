# block it. on a Chromebook

On ChromeOS, block it. is a Manifest V3 Chrome extension (`apps/chrome-ext`). It is the same blocker as the PC app, cut down to what a browser extension may do. It works in the Chrome browser only: it cannot see Android apps or Linux apps on the Chromebook.

## What it does

| Part | How it works on a Chromebook |
|---|---|
| Pictures | `chrome.tabs.captureVisibleTab` of the tab in front, JPEG quality 85. At most one capture a second, 450 ms after the page stops changing, and only when something changed (scroll, load, resize, tab switch). The frame is halved with 2×2 box averages to at most 1024 px wide, the same scale as the PC. |
| Models | The same three int8 ONNX models (classifier, detector, checker), the same thresholds and the same cascade, all run by ONNX Runtime Web (WASM, one thread) in a worker inside an offscreen page. The worker stops 5 s after the last picture crop and the page closes 30 s after the last scan, which gives the memory back. |
| Text | Page text goes through the same Rust text scorer, compiled to WASM (`apps/chrome-ext/wasm`). Single words are blurred in place, and a page that is mostly explicit gets the block card. |
| Sites | The same adult-domain list. A listed site is replaced by the block card before it loads. |
| Block card | Uses `design/theme.css`, with "Get me out" and "I'm struggling", like the PC. |
| People | The same Supabase project, pairing codes and partner site. The device shows as "Chromebook". |
| Password | Changing strictness, the allow list or the mode needs the password, as on the PC. |

## Privacy

No screenshot, page text or full URL ever leaves the device. A capture lives only in memory for the one scan and is then dropped. Only counts, categories, times and the word "Chrome" as the app name go to Supabase, as on the PC. The one exception is the site's host name (for example `example.com`) in an unblock request, which a Parent-mode user sends by pressing "Ask a parent", the same as the PC sends since S25. JPEG at quality 85 moves model scores by about 0.01, which is well inside the margins.

## Install (unpacked, free)

The Chrome Web Store charges a **one-time $5 USD developer fee**. That has not been paid (it's an owner decision), so for now the extension ships as a zip on GitHub Releases.

1. Download `blockit-chromebook-<version>.zip` from the latest GitHub release and unzip it into a folder that will stay put (for example `My files/blockit`).
2. Open `chrome://extensions`, turn on **Developer mode** (top right) and click **Load unpacked**. Choose the unzipped folder.
3. Under **Details**, turn on **Allow in Incognito**. The extension runs as "spanning", so incognito tabs are covered too.
4. Click the block it. icon, set a password and, if wanted, pair with a person.

Updates are manual: unzip the new version over the same folder, then click the reload arrow on `chrome://extensions`. Since S21 the extension checks once a day and shows a red ↑ badge and the steps in its popup when a newer release is out; the parent's dashboard shows "Needs updating" too.

## Chrome Web Store listing (prepared, not submitted)

Everything below is ready to paste in. **Nothing has been registered or paid**: a developer account costs a one-time US$5, and that needs the owner's yes. Once it's there, the store copy is the real lock for a Family Link child (a parent approves it and the child can't remove it) and for schools (force-install by ID).

### When the owner says yes
1. Register a developer account at the Chrome Web Store Developer Dashboard with the project's Google account (US$5, one time), and verify the contact email.
2. Build: `node build.mjs` in `apps/chrome-ext`, then zip the **contents** of `dist/` (`manifest.json` at the root of the zip). The release zip already is this.
3. New item → upload the zip → fill in the tabs below → submit for review. Review usually takes a few days; `<all_urls>` plus `tabs` can mean a longer, manual review.
4. After it's live: put the store ID into "Locking it (parents)" below, the download page and the Admin console steps. Keep the GitHub zip for people who load it unpacked.

### The manifest
`src/manifest.json` is already store-ready: Manifest V3, no remote code (ONNX Runtime, the models and the Rust WASM are all in the package; `'wasm-unsafe-eval'` only runs that bundled WASM), no `key` and no `update_url` (the store adds its own). Chrome adds `update_url` to a copy installed from the store, and the extension then skips its own GitHub update check (S26), since the store updates it.

The store icon is the 128 px placeholder red dot until the owner's icon arrives.

### Store listing tab
- **Name**: block it.
- **Summary** (132 characters at most; the manifest description): Free content blocker for explicit pictures, video and text. It runs on this Chromebook: only counts leave it.
- **Category**: Lifestyle → Well-being.
- **Language**: English.
- **Description**:

  > block it. is a free content blocker for explicit pictures, video and text in Chrome.
  >
  > It looks at the tab in front the way you see it. Explicit pictures and video get covered with a block card, explicit words get a small blur, and known adult sites are stopped before they load. The block card has "Get me out" and "I'm struggling", and it never shames you.
  >
  > Everything is checked on this Chromebook. Screenshots and page text never leave it. It keeps counts of what it blocked, and nothing else.
  >
  > If you want, pair it with a partner or a parent. They see counts and times on their dashboard, never what was on screen. They can pause it, reset the password, or answer an "Ask a parent" request from the block card.
  >
  > What it can't do yet:
  > - It works in Chrome only, not in Android or Linux apps on the Chromebook.
  > - Recall isn't measured yet: there's no explicit test set, so no promise that it catches everything. False blocks are measured: none on 60 normal photos.
  > - Scanning a busy picture feed uses about 140 MB of memory while it runs, and gives it back seconds after you stop.
  >
  > It's open source (AGPL-3.0): github.com/cashroy/blockit. The Windows app is at blockit.cashroy.uk.
- **Mature content**: no. The listing and screenshots show no explicit material.

### Privacy practices tab
- **Single purpose**: Blocks sexually explicit pictures, video, text and sites in Chrome, on the device.
- **Permission justifications**:

  | Permission | Why |
  |---|---|
  | `tabs` | To capture the visible tab (`captureVisibleTab`) for the on-device picture check, to see when a tab changes page, and to put the block card on a blocked tab. |
  | `storage` | Settings, the password hash, counts and pairing state, on the device. |
  | `alarms` | Pause timers, timed unblocks, the partner check-in and the once-a-day release check. |
  | `offscreen` | The picture models need a page with WebAssembly and workers; a service worker can't run them. |
  | `scripting` | Puts the content script into tabs that were open before install or an update, so they're covered without a reload. |
  | Host permission `<all_urls>` | The text check and word blur run on every page, and `captureVisibleTab` needs access to the page in front. Nothing is read from pages that isn't checked on the device. |

- **Remote code**: No. All code, WASM and models are in the package.
- **Data usage** (tick these): **Web history**, only the host name of a blocked site when a Parent-mode user presses "Ask a parent". Counts, categories and times of blocks also go to a paired partner; they don't fit another category, so describe them in the privacy policy. Don't tick website content, user activity, location, personal communications, authentication information or the others: screenshots, page text and keystrokes never leave the device, and the password stays on it as a hash.
- **Certify**: not sold to third parties; not used or transferred for purposes unrelated to the single purpose; not used for creditworthiness or lending.
- **Privacy policy URL**: `https://blockit.cashroy.uk/privacy` (it already covers counts, "the app name or website domain" and unblock requests).

### Screenshots (to make, 1280 × 800, PNG, 1 to 5)
Made from the real extension on a test page with no explicit content; the "blocked" content is a test text or a plain coloured box, never a real image.
1. The block card over a page, at full size: "Get me out", "I'm struggling", a quote.
2. A news page with one word blurred in place.
3. The popup open over a normal page: "Protection is on." and the settings rows.
4. The partner dashboard (a test device) showing counts by day, with no names or emails.
5. The card in Parent mode after "Ask a parent", saying "Request sent".

Promo tile 440 × 280: the wordmark "block it." in ink with the red full stop on white. The marquee tile isn't needed.

## Locking it (parents)

An unpacked extension can be removed by anyone who can open `chrome://extensions`. To lock it, use one of the two options below.

### Family Link (a child's Google account)

Family Link supervises the child's account on the Chromebook.

1. In the Family Link app, go to the child > **Controls** > **Google Chrome** (or **Content restrictions > Google Chrome**).
2. Choose **Try to block explicit sites**. That is Google's own SafeSearch filter, and it backs up block it.
3. Under **Permissions for sites, apps and extensions**, turn **off** the child's ability to add extensions without asking you.
4. Turn off **Developer mode** for the child: supervised accounts can't load unpacked extensions or open developer tools. A parent therefore has to set things up for an unpacked extension: install it from a parent-owned session, or, best, use the Web Store version once it exists (see "Chrome Web Store listing").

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

Every command is signed on the partner's phone and checked by the PC's own Rust code (compiled to WASM here) (signature, expiry, sequence, replay) before anything changes.

- **Pause, resume, strictness, allow a site**: as on the PC. "Allow an app" has no meaning on a Chromebook.
- **Reset password** (S26): the partner's temporary password becomes the password.
- **Uninstall token** (S26): kept until it expires. "Remove block it." in the popup takes the password or the token (one use), tells the partners, then removes the extension. On a child's Chromebook the real lock is Family Link or the Admin console: an extension can't stop chrome://extensions on its own.
- **Unblock requests** (S26, same shape as the PC after S25): in Parent mode with a partner paired, "Ask a parent" on the card sends a request (the app "Chrome", the site's host and the category, never the URL or page text). While it waits the Chromebook checks in every 30 s for up to 10 min. Approve lets off that page only, for the minutes chosen or until the page changes; deny makes the card say "Kept blocked". When the card goes (closed, moved on, let off with the password, browser restart), the request is withdrawn (`device_withdraw_unblocks`, from S25).
- **"This is wrong" settings** (`set_wrong_policy`): not on Chromebook yet. The card has no wait or daily limit; Self mode lets the page off at once, Parent mode needs the password or a partner's approval.

## Accuracy and speed

- The image gate is still **provisional**: false positives are measured, recall is not (there is no explicit eval set). Never quote a recall number.
- The models are the PC's, but ONNX Runtime Web's int8 math differs a little from the native runtime, so borderline images can score slightly differently. On the S20 smoke set, Chrome blocked 12 of 20 screens where the PC blocked 15 of 20. On 60 normal photos it falsely blocked none.
- Measured on an 8-core Windows PC in headless Chrome (S20; memory again in S26, private memory of the extension's process, peak / average / end of each phase):
  - Idle: about 0.01% of all cores.
  - Since S26 the models run in a worker that stops 5 s after the last picture crop, so their memory goes back to the system between bursts:

    | Phase | Before S26 | S26 |
    |---|---|---|
    | Reading text pages, no pictures | 115 / 115 / 112 MB | 64 / 59 / 48 MB |
    | Reading, one scroll every ~20 s | 146 / 122 / 113 MB | 145 / 79 / 60 MB |
    | Scrolling a picture feed non-stop | 127–134 / 121–128 / 119–122 MB | ~153 / 140 / 130 MB |
    | After the last scan | ~110 MB | ~50 MB within seconds |

    Non-stop scrolling still goes over the 60 MB budget: ONNX Runtime Web alone takes about 75 MB with the models loaded, and the worker adds about 15 MB at the peak. Getting under 60 MB while scanning would need another runtime or smaller models.
  - Scrolling a picture feed: about 2–3% of all cores (one thread).
  - One scan takes 0.3–1.3 s.
- On a low-end Chromebook (ARM or Celeron, 4 GB), expect scans to be 2–4× slower. The one-a-second limit keeps it from piling up, and nothing runs while the screen doesn't change.
