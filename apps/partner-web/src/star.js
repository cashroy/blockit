// "Star block it. on GitHub" (owner request 2026-12-19): fills the live star
// count into [data-star-count] and, on the download page, shows the inline
// [data-star-after] note once a download starts. No popups, nothing blocks.
// The count comes from GitHub's public API (no token), cached for 6 hours so a
// visitor's browser asks GitHub at most a few times a day.
import { downloadOf } from './track.js';

export const REPO_URL = 'https://github.com/cashroy/blockit';
const API = 'https://api.github.com/repos/cashroy/blockit';
const KEY = 'blockit.stars';
const MAX_AGE = 6 * 60 * 60 * 1000;

export function formatStars(n) {
  if (!Number.isFinite(n) || n < 1) return '';
  return n >= 1000 ? `${(Math.floor(n / 100) / 10).toLocaleString('en-GB')}k` : n.toLocaleString('en-GB');
}

export async function starCount({ store = globalThis.localStorage, fetchFn = globalThis.fetch, now = Date.now() } = {}) {
  try {
    const c = JSON.parse(store?.getItem(KEY) ?? 'null');
    if (c && Number.isFinite(c.n) && now - c.t < MAX_AGE) return c.n;
  } catch { /* bad cache: ask again */ }
  try {
    const r = await fetchFn(API, { headers: { accept: 'application/vnd.github+json' } });
    if (!r.ok) return null;
    const n = (await r.json())?.stargazers_count;
    if (!Number.isFinite(n)) return null;
    try { store?.setItem(KEY, JSON.stringify({ n, t: now })); } catch { /* storage off */ }
    return n;
  } catch { return null; }
}

export async function fillStarCounts(doc = globalThis.document, opts) {
  const els = [...(doc?.querySelectorAll('[data-star-count]') ?? [])];
  if (!els.length) return;
  const text = formatStars(await starCount(opts));
  for (const el of els) {
    el.textContent = text;
    el.hidden = !text;
    if (text) el.setAttribute('aria-label', `${text} stars`);
  }
}

export function showAfterDownload(doc = globalThis.document) {
  doc?.addEventListener('click', (e) => {
    const a = e.target instanceof Element ? e.target.closest('a[href]') : null;
    if (!a || !downloadOf(a.href)) return;
    for (const el of doc.querySelectorAll('[data-star-after]')) el.hidden = false;
  });
}

if (typeof window !== 'undefined') { fillStarCounts(); showAfterDownload(); }
