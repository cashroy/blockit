// Visit and download counts for the owner's /stats page. No cookies, no
// identifiers, nothing about the visitor: one +1 per page per tab session
// (sessionStorage, so reloads don't count again) and one +1 per click on a
// release download. Supabase keeps only path + day, or platform + version +
// day (migration ...16_site_stats_reviews.sql). Counts only on the live
// address, so local builds and old addresses never add to them.
import { SITE } from './site.gen.js';

// '/download.html' -> '/download'; '/index.html' -> '/'; '/app/#/x' -> '/app/'.
export function countedPath(pathname) {
  let p = String(pathname || '/').toLowerCase();
  if (p === '/app' || p.startsWith('/app/')) return '/app/';
  p = p.replace(/\/index\.html$/, '/').replace(/\.html$/, '');
  if (p.length > 1) p = p.replace(/\/+$/, '');
  return p || '/';
}

// A GitHub release asset link -> { platform, version }, else null.
export function downloadOf(href) {
  let u;
  try {
    u = new URL(String(href));
  } catch {
    return null;
  }
  if (u.hostname !== 'github.com') return null;
  const m = u.pathname.match(/\/releases\/download\/[^/]+\/([^/]+)$/);
  if (!m) return null;
  const file = m[1].toLowerCase();
  const v = file.match(/(\d{1,3}\.\d{1,3}\.\d{1,3})/);
  if (!v) return null;
  const platform = file.endsWith('.msi') ? 'windows'
    : file.endsWith('.pkg') || file.endsWith('.dmg') ? 'mac'
      : file.includes('chromebook') ? 'chromebook' : null;
  return platform ? { platform, version: v[1] } : null;
}

function rpc(name, args) {
  return fetch(`${SITE.supabaseUrl}/rest/v1/rpc/${name}`, {
    method: 'POST',
    keepalive: true, // a download click may leave the page at once
    headers: { apikey: SITE.supabasePublishableKey, 'content-type': 'application/json' },
    body: JSON.stringify(args),
  }).catch(() => {});
}

export function startCounting(loc = globalThis.location, doc = globalThis.document) {
  if (!loc || loc.hostname !== SITE.host) return false;
  const path = countedPath(loc.pathname);
  if (path === '/stats') return false; // the owner's own page
  let seen = false;
  try {
    const k = `blockit.v.${path}`;
    seen = sessionStorage.getItem(k) === '1';
    sessionStorage.setItem(k, '1');
  } catch { /* storage off: count it */ }
  if (!seen) rpc('count_visit', { p_path: path });
  doc?.addEventListener('click', (e) => {
    const a = e.target instanceof Element ? e.target.closest('a[href]') : null;
    const d = a && downloadOf(a.href);
    if (d) rpc('count_download', { p_platform: d.platform, p_version: d.version });
  }, { capture: true });
  return true;
}

if (typeof window !== 'undefined') startCounting();
