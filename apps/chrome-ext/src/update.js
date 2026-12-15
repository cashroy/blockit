// block it. for Chromebook: is a newer extension release out? (S21)
//
// An unpacked extension can't update itself, so once a day the service
// worker reads the public list of releases on GitHub (one small GET, nothing
// about this device is sent) and the popup shows the steps when there is a
// newer `vX.Y.Z-chromebook` release.

export const RELEASES_API = 'https://api.github.com/repos/cashroy/blockit/releases?per_page=20';
const PAGE_PREFIX = 'https://github.com/cashroy/blockit/releases/';
export const CHECK_EVERY_MS = 24 * 60 * 60 * 1000;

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
 * The newest Chromebook release in GitHub's releases list, or null.
 * Chromebook releases are tagged `vX.Y.Z-chromebook` (they may be marked
 * pre-release); drafts and links outside cashroy/blockit are ignored.
 */
export function newestChromebook(releases) {
  let best = null;
  for (const r of Array.isArray(releases) ? releases : []) {
    if (!r || r.draft) continue;
    const m = /^v(\d+\.\d+\.\d+)-chromebook$/.exec(r.tag_name ?? '');
    if (!m || typeof r.html_url !== 'string' || !r.html_url.startsWith(PAGE_PREFIX)) continue;
    if (!best || isNewer(m[1], best.version)) best = { version: m[1], url: r.html_url };
  }
  return best;
}

/** Fetch and compare. Throws when GitHub can't be reached (try later). */
export async function checkChromebook(current, fetchFn = fetch) {
  const r = await fetchFn(RELEASES_API, { headers: { Accept: 'application/vnd.github+json' }, credentials: 'omit', cache: 'no-store' });
  if (!r.ok) throw new Error('HTTP ' + r.status);
  const latest = newestChromebook(await r.json());
  return latest && isNewer(latest.version, current) ? latest : null;
}
