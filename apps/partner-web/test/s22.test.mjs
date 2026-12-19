// S22: the public pages (home, download, privacy) stay CSP-clean, honest
// and complete.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const pub = (f) => readFileSync(path.join(here, '..', 'public', f), 'utf8');
const PAGES = ['index.html', 'download.html', 'privacy.html', 'download/iphone.html', 'download/android.html', 'support.html', 'reviews.html', 'stats.html'];

test('public pages: no inline scripts or styles, nothing from other hosts', () => {
  for (const f of PAGES) {
    const h = pub(f);
    assert.ok(!/<script(?![^>]*\bsrc=)/.test(h), `${f}: inline script`);
    assert.ok(!/<style|\sstyle=/.test(h), `${f}: inline style`);
    assert.ok(!/\s(?:src|href)="(?:https?:)?\/\/(?!github\.com\/cashroy\/blockit|buymeacoffee\.com\/cashroy")/.test(h), `${f}: other host`);
    assert.ok(!/\son[a-z]+=/.test(h), `${f}: inline handler`);
    assert.match(h, /href="\/site\.css"/);
    assert.match(h, /class="site-header"/);
    assert.match(h, /class="site-footer"/);
  }
});

test('public pages: no claims we can\'t back', () => {
  for (const f of PAGES) {
    const h = pub(f);
    assert.ok(!/99\s*%/.test(h), `${f}: 99%`);
    assert.ok(!/before you see/i.test(h), `${f}: "before you see it"`);
  }
});

test('download page: every platform has a card and install steps', () => {
  const h = pub('download.html');
  const glyphs = pub('glyphs.svg');
  for (const p of ['windows', 'mac', 'chromebook', 'iphone', 'android']) {
    assert.match(h, new RegExp(`id="card-${p}"`), p);
    assert.match(h, new RegExp(`<details class="guide" id="${p}"`), p);
  }
  for (const [, id] of h.matchAll(/glyphs\.svg#([a-z]+)/g)) assert.match(glyphs, new RegExp(`<symbol id="${id}"`), id);
  // The instructions people rely on.
  for (const s of ['More info', 'Run anyway', 'Load unpacked', 'Allow in Incognito', 'Screen Time', 'Limit Adult Websites', 'family.cloudflare-dns.com', 'Allow an update']) {
    assert.ok(h.includes(s), s);
  }
  // Hero and card offer the same Windows installer.
  const msi = [...h.matchAll(/href="(https:\/\/github\.com\/cashroy\/blockit\/releases\/download\/v[^"]+\.msi)"/g)].map((m) => m[1]);
  assert.equal(msi.length, 2);
  assert.equal(msi[0], msi[1]);
  // The Android robot (CC BY 3.0) needs its attribution.
  assert.match(h, /Creative Commons 3\.0 Attribution License/);
});

test('glyphs.svg: every symbol is outside comments and the file ends once', () => {
  const g = readFileSync(new URL('../public/glyphs.svg', import.meta.url), 'utf8');
  const noComments = g.replace(/<!--[\s\S]*?-->/g, '');
  assert.equal((noComments.match(/<\/svg>/g) || []).length, 1);
  assert.equal((g.match(/<symbol /g) || []).length, (noComments.match(/<symbol /g) || []).length);
  assert.match(noComments, /<symbol id="apple"/);
});

test('phone pages: Download goes to numbered install steps, then the protect steps', () => {
  const dl = pub('download.html');
  for (const [p, must] of [['iphone', ['Add to Home Screen', 'Screen Time', 'Limit Adult Websites']],
    ['android', ['Install app', 'Private DNS', 'family.cloudflare-dns.com', 'Family Link']]]) {
    assert.match(dl, new RegExp(`<a class="btn" href="/download/${p}">Download</a>`), `${p}: card button`);
    const h = pub(`download/${p}.html`);
    assert.match(h, /href="\/app\/"/, `${p}: opens the web app`);
    assert.equal((h.match(/<div class="art"><svg class="ill"/g) ?? []).length, 4, `${p}: four illustrated steps`);
    assert.ok(h.indexOf('class="install-steps"') < h.indexOf('id="protect"'), `${p}: install first`);
    for (const m of must) assert.ok(h.includes(m), `${p}: ${m}`);
  }
});

test('every public page links Support in the nav and the footer', () => {
  for (const f of PAGES) {
    const html = pub(f);
    const nav = html.slice(html.indexOf('class="site-nav"'), html.indexOf('</nav>'));
    const foot = html.slice(html.indexOf('class="site-footer"'));
    assert.match(nav, /href="\/support"/, `${f} nav`);
    assert.match(foot, /href="\/support"/, `${f} footer`);
  }
});

test('Buy me a coffee: one address, in every footer and on /support, new tab', async () => {
  const { BMC_URL } = await import('../src/support-config.js');
  const { coffeeUrl } = await import('../src/support.js');
  assert.equal(coffeeUrl(BMC_URL), BMC_URL, 'config holds a real BMC page');
  const link = `<a href="${BMC_URL}" target="_blank" rel="noopener">Buy me a coffee</a>`;
  for (const f of PAGES) {
    const html = pub(f);
    const foot = html.slice(html.indexOf('class="site-footer"'));
    assert.ok(foot.includes(link), `${f}: footer coffee link`);
    for (const m of html.matchAll(/href="(https:\/\/[^"]*buymeacoffee[^"]*)"/g)) assert.equal(m[1], BMC_URL, `${f}: same address`);
    for (const m of html.matchAll(/<a [^>]*target="_blank"[^>]*>/g)) assert.match(m[0], /rel="noopener"/, `${f}: noopener`);
  }
  const sup = pub('support.html');
  assert.match(sup, /<div class="coffee" id="coffee">/);
  assert.match(sup, new RegExp(`id="coffee-link" href="${BMC_URL}" target="_blank" rel="noopener"`));
  assert.ok(!/<script[^>]*buymeacoffee/i.test(sup), 'no BMC widget script');
  assert.equal(coffeeUrl(''), null);
  assert.equal(coffeeUrl('https://evil.example/cashroy'), null);
  assert.equal(coffeeUrl('http://buymeacoffee.com/cashroy'), null);
  assert.equal(coffeeUrl('https://buymeacoffee.com.evil.example/x'), null);
});
