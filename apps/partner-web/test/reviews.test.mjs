// Site stats + reviews: what track.js counts, the review form's checks, the
// owner page's sums, and the pages/headers that carry them.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { countedPath, downloadOf, startCounting } from '../src/track.js';
import { readForm } from '../src/reviews.js';
import { starText, summary } from '../src/stars.js';
import { visitSummary, clickSummary, githubSummary } from '../src/stats.js';
import { SITE } from '../src/site.gen.js';

const here = path.dirname(fileURLToPath(import.meta.url));
const pub = (f) => readFileSync(path.join(here, '..', 'public', f), 'utf8');

test('countedPath: one name per page, matching the DB allow-list', () => {
  const sql = readFileSync(path.join(here, '..', '..', '..', 'supabase', 'migrations', '20261219000016_site_stats_reviews.sql'), 'utf8');
  for (const [p, want] of [['/', '/'], ['/index.html', '/'], ['/download', '/download'], ['/download.html', '/download'],
    ['/download/', '/download'], ['/download/iphone.html', '/download/iphone'], ['/Privacy', '/privacy'],
    ['/reviews.html', '/reviews'], ['/support', '/support'], ['/app', '/app/'], ['/app/', '/app/'], ['/app/index.html', '/app/'], ['', '/']]) {
    assert.equal(countedPath(p), want, p);
  }
  for (const p of ['/', '/download', '/download/iphone', '/download/android', '/privacy', '/support', '/reviews', '/app/']) {
    assert.ok(sql.includes(`'${p}'`), `DB counts ${p}`);
  }
});

test('downloadOf: release installers only, with platform and version', () => {
  const rel = 'https://github.com/cashroy/blockit/releases/download';
  assert.deepEqual(downloadOf(`${rel}/v1.0.0/blockit-1.0.0-x64.msi`), { platform: 'windows', version: '1.0.0' });
  assert.deepEqual(downloadOf(`${rel}/v1.0.0-mac/blockit-1.0.0.pkg`), { platform: 'mac', version: '1.0.0' });
  assert.deepEqual(downloadOf(`${rel}/v1.0.0-chromebook/blockit-chromebook-1.0.0.zip`), { platform: 'chromebook', version: '1.0.0' });
  assert.equal(downloadOf(`${rel}/models-1/models-1.zip`), null);
  assert.equal(downloadOf(`${rel}/v0.1.0-mac-test/blockit-mac-test.zip`), null);
  assert.equal(downloadOf('https://github.com/cashroy/blockit/releases'), null);
  assert.equal(downloadOf('https://evil.example/releases/download/v1/blockit-1.0.0-x64.msi'), null);
  assert.equal(downloadOf('/download'), null);
});

test('startCounting: only on the live address, never on /stats', () => {
  assert.equal(startCounting({ hostname: 'localhost', pathname: '/' }, null), false);
  assert.equal(startCounting({ hostname: SITE.host, pathname: '/stats' }, null), false);
});

test('readForm: checks like the Edge Function', () => {
  const ok = { stars: '4', body: '  Works well.  ', name: ' Sam ', vis: 'public' };
  assert.deepEqual(readForm(ok).review, { stars: 4, body: 'Works well.', name: 'Sam', public: true });
  assert.equal(readForm({ ...ok, vis: 'private' }).review.public, false);
  assert.match(readForm({ ...ok, stars: undefined }).error, /rating/);
  assert.match(readForm({ ...ok, stars: '6' }).error, /rating/);
  assert.match(readForm({ ...ok, body: '   ' }).error, /few words/);
  assert.match(readForm({ ...ok, body: 'x'.repeat(1001) }).error, /1000/);
  assert.match(readForm({ ...ok, name: 'x'.repeat(41) }).error, /40/);
  assert.match(readForm({ ...ok, vis: undefined }).error, /public or private/);
  assert.equal(starText(3), '★★★☆☆');
  assert.deepEqual(summary([{ stars: 5 }, { stars: 4 }, { stars: 4 }]), { avg: 4.3, count: 3 });
  assert.equal(summary([]), null);
});

test('stats sums: visits by window and page, clicks and GitHub by platform', () => {
  const v = visitSummary([['2026-11-01', '/', 5], ['2026-12-13', '/', 2], ['2026-12-19', '/', 3], ['2026-12-19', '/app/', 1]], '2026-12-19');
  assert.deepEqual([v.today, v.d7, v.d30, v.all], [4, 6, 6, 11]);
  assert.deepEqual(v.byPath['/'], { today: 3, d7: 5, d30: 5, all: 10 });
  assert.equal(v.byDay['2026-12-19'], 4);
  const c = clickSummary([['2026-12-19', 'windows', '1.0.0', 2], ['2026-12-18', 'windows', '1.0.0', 1], ['2026-12-19', 'mac', '1.0.0', 1]]);
  assert.deepEqual(c.windows, { total: 3, versions: { '1.0.0': 3 } });
  assert.equal(c.mac.total, 1);
  const rel = 'https://github.com/cashroy/blockit/releases/download';
  const g = githubSummary([
    { assets: [{ browser_download_url: `${rel}/v1.0.0/blockit-1.0.0-x64.msi`, download_count: 7 }] },
    { assets: [{ browser_download_url: `${rel}/v0.1.8/blockit-0.1.8-x64.msi`, download_count: 3 },
      { browser_download_url: `${rel}/models-1/models-1.zip`, download_count: 99 }] },
    { assets: [{ browser_download_url: `${rel}/v1.0.0-chromebook/blockit-chromebook-1.0.0.zip`, download_count: 2 }] },
  ]);
  assert.deepEqual(g.windows, { total: 10, versions: { '1.0.0': 7, '0.1.8': 3 } });
  assert.equal(g.chromebook.total, 2);
  assert.equal(g.mac, undefined);
  assert.deepEqual(githubSummary(null), {});
});

test('every public page links Reviews in the nav and the footer; /stats is linked nowhere', () => {
  for (const f of ['index.html', 'download.html', 'privacy.html', 'support.html', 'download/iphone.html', 'download/android.html', 'reviews.html']) {
    const html = pub(f);
    const nav = html.slice(html.indexOf('class="site-nav"'), html.indexOf('</nav>'));
    const foot = html.slice(html.indexOf('class="site-footer"'));
    assert.match(nav, /href="\/reviews"/, `${f} nav`);
    assert.match(foot, /href="\/reviews"/, `${f} footer`);
    assert.ok(!/href="\/stats/.test(html), `${f}: links /stats`);
  }
  assert.match(pub('stats.html'), /<meta name="robots" content="noindex, nofollow">/);
});

test('reviews form: no email field, honeypot off screen, visibility has no default', () => {
  const h = pub('reviews.html');
  assert.ok(!/type="email"|name="email"/i.test(h), 'never asks for an email');
  assert.match(h, /class="rv-hp" aria-hidden="true"/);
  assert.match(h, /name="website" tabindex="-1"/);
  assert.equal((h.match(/name="vis"/g) ?? []).length, 2);
  assert.ok(!/name="vis"[^>]*checked/.test(h), 'reviewer must choose');
  assert.equal((h.match(/name="stars"/g) ?? []).length, 5);
});

test('build: reviews/stats pages, CSP for Turnstile and GitHub, /stats never cached', { skip: !existsSync(path.join(here, '..', 'dist', '_headers')) }, () => {
  const dist = path.join(here, '..', 'dist');
  for (const f of ['reviews.html', 'reviews.js', 'reviews.css', 'stats.html', 'stats.js']) assert.ok(existsSync(path.join(dist, f)), f);
  const headers = readFileSync(path.join(dist, '_headers'), 'utf8');
  assert.match(headers, /script-src 'self' 'wasm-unsafe-eval' https:\/\/challenges\.cloudflare\.com;/);
  assert.match(headers, /frame-src https:\/\/challenges\.cloudflare\.com;/);
  assert.match(headers, /connect-src [^;]* https:\/\/api\.github\.com;/);
  assert.match(headers, /^\/stats\n  Cache-Control: no-store\n  X-Robots-Tag: noindex, nofollow$/m);
  for (const p of ['reviews.html', 'stats.html']) {
    const html = readFileSync(path.join(dist, p), 'utf8');
    assert.match(html, /href="\/reviews\.css\?v=[0-9a-f]{12}"/, p);
    assert.match(html, /src="\/(?:reviews|stats)\.js\?v=[0-9a-f]{12}"/, p);
  }
  const sw = readFileSync(path.join(dist, 'sw.js'), 'utf8');
  assert.ok(sw.includes('"/reviews.html"') && !sw.includes('stats'), 'reviews offline, stats never cached');
});
