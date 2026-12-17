// S21: is a device's block it. older than the newest release?
//
// The site build reads GitHub's public releases list once and writes
// /versions.json (see build.mjs), so the dashboard never calls GitHub and
// nothing about the partner or the device is sent anywhere. A release only
// shows up here after the site is built and deployed again.

const PAGE_PREFIX = 'https://github.com/cashroy/blockit/releases/';

/** "0.1.8" or "v0.1.8" → [0, 1, 8]; anything else → null. */
export function parseVersion(v) {
  const m = /^v?(\d{1,6})\.(\d{1,6})\.(\d{1,6})$/.exec(String(v ?? '').trim());
  return m ? m.slice(1).map(Number) : null;
}

/** True when `candidate` is a higher version than `current`. */
export function isNewer(candidate, current) {
  const a = parseVersion(candidate);
  const b = parseVersion(current);
  if (!a || !b) return false;
  for (let i = 0; i < 3; i++) if (a[i] !== b[i]) return a[i] > b[i];
  return false;
}

/**
 * Newest release per device platform (the `devices.platform` values) from
 * GitHub's releases list. Windows: plain `vX.Y.Z` full releases. Chromebook:
 * `vX.Y.Z-chromebook` (may be marked pre-release). Mac: `vX.Y.Z-mac` full
 * releases (S24; its test packs don't count).
 */
export function newestByPlatform(releases) {
  const out = { windows: null, chromeos: null, macos: null };
  const keep = (k, version, url) => {
    if (!out[k] || isNewer(version, out[k].version)) out[k] = { version, url };
  };
  for (const r of Array.isArray(releases) ? releases : []) {
    if (!r || r.draft || typeof r.html_url !== 'string' || !r.html_url.startsWith(PAGE_PREFIX)) continue;
    const tag = String(r.tag_name ?? '');
    let m;
    if (!r.prerelease && (m = /^v(\d+\.\d+\.\d+)$/.exec(tag))) keep('windows', m[1], r.html_url);
    else if ((m = /^v(\d+\.\d+\.\d+)-chromebook$/.exec(tag))) keep('chromeos', m[1], r.html_url);
    else if (!r.prerelease && (m = /^v(\d+\.\d+\.\d+)-mac$/.exec(tag))) keep('macos', m[1], r.html_url);
  }
  return out;
}

/** What the person with the device has to do, per platform. */
const STEPS = {
  windows: () => "Open block it. on the PC: its home page shows the update. Press Update (older versions: follow the steps there). It asks for the block it. password.",
  chromeos: (v) => `On the Chromebook, download blockit-chromebook-${v}.zip from the release page, unzip it over the same folder and press the reload arrow on chrome://extensions. Settings and partners stay.`,
  macos: () => "Open block it. on the Mac: its home page shows the update. Press Update, type the block it. password, then finish in the macOS Installer that opens.",
};

/**
 * The update a device needs, or null when it is current (or its version or
 * the newest release isn't known).
 */
export function needsUpdate(device, versions) {
  const latest = versions?.[device?.platform];
  if (!latest || !device.app_version || !isNewer(latest.version, device.app_version)) return null;
  const steps = STEPS[device.platform];
  return { version: latest.version, url: latest.url, steps: steps ? steps(latest.version) : '' };
}

let loaded = null;
/** /versions.json, once per page load; null when it can't be read. */
export function loadVersions(fetchFn = globalThis.fetch) {
  loaded ??= fetchFn('/versions.json', { cache: 'no-cache' })
    .then((r) => (r.ok ? r.json() : null))
    .catch(() => null)
    .then((v) => {
      if (!v) loaded = null; // try again next time
      return v;
    });
  return loaded;
}
