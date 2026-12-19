// "Star block it. on GitHub": the count, its cache, and where the button sits.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { formatStars, starCount, REPO_URL } from '../src/star.js';

const here = path.dirname(fileURLToPath(import.meta.url));
const pub = (f) => readFileSync(path.join(here, '..', 'public', f), 'utf8');
const memStore = () => { const m = new Map(); return { getItem: (k) => m.get(k) ?? null, setItem: (k, v) => m.set(k, String(v)) }; };

test('formatStars: hidden at 0, plain under 1000, then 1.2k', () => {
  assert.equal(formatStars(0), '');
  assert.equal(formatStars(NaN), '');
  assert.equal(formatStars(7), '7');
  assert.equal(formatStars(999), '999');
  assert.equal(formatStars(1250), '1.2k');
});

test('starCount: asks GitHub once, then uses the cache for 6 hours; no token', async () => {
  const store = memStore();
  const calls = [];
  const fetchFn = async (url, init) => { calls.push({ url, init }); return { ok: true, json: async () => ({ stargazers_count: 42 }) }; };
  assert.equal(await starCount({ store, fetchFn, now: 1000 }), 42);
  assert.equal(await starCount({ store, fetchFn, now: 1000 + 5 * 3600e3 }), 42);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, 'https://api.github.com/repos/cashroy/blockit');
  assert.ok(!JSON.stringify(calls[0].init).toLowerCase().includes('authorization'));
  await starCount({ store, fetchFn, now: 1000 + 7 * 3600e3 });
  assert.equal(calls.length, 2);
});

test('starCount: GitHub down or rate-limited gives null, never throws', async () => {
  assert.equal(await starCount({ store: memStore(), fetchFn: async () => ({ ok: false }) }), null);
  assert.equal(await starCount({ store: memStore(), fetchFn: async () => { throw new Error('offline'); } }), null);
  assert.equal(await starCount({ store: null, fetchFn: async () => ({ ok: true, json: async () => ({}) }) }), null);
});

test('star button: in every footer, after a download, after a review; links the repo', () => {
  const footers = ['index.html', 'download.html', 'privacy.html', 'support.html', 'reviews.html', 'stats.html', 'download/iphone.html', 'download/android.html'];
  for (const f of footers) {
    const footer = pub(f).split('<footer')[1];
    assert.match(footer, /class="btn star-btn on-dark" href="https:\/\/github\.com\/cashroy\/blockit"/, f);
  }
  const dl = pub('download.html');
  assert.match(dl, /<div class="star-ask" data-star-after hidden>[\s\S]*?star-btn/, 'download: hidden until a download starts');
  const rv = pub('reviews.html');
  assert.match(rv, /id="rv-thanks"[\s\S]*?class="star-ask"[\s\S]*?star-btn/, 'reviews: inside the thank-you box');
  assert.equal(REPO_URL, 'https://github.com/cashroy/blockit');
  assert.match(pub('glyphs.svg'), /<symbol id="star"/);
});

test('star prompt never nags: no dialogs or popups in star.js', () => {
  const src = readFileSync(path.join(here, '..', 'src', 'star.js'), 'utf8');
  assert.doesNotMatch(src, /alert\(|confirm\(|window\.open|showModal|<dialog/);
});
