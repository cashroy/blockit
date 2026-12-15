// The built site: what Cloudflare Pages will serve from dist/.
import { test, before } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const dist = path.join(here, '..', 'dist');

before(() => {
  execFileSync(process.execPath, [path.join(here, '..', 'build.mjs')], { stdio: 'pipe' });
});

function walk(dir) {
  return readdirSync(dir, { withFileTypes: true }).flatMap((e) =>
    e.isDirectory() ? walk(path.join(dir, e.name)) : [path.join(dir, e.name)]);
}

test('dist has the pages, the PWA bits and the headers', () => {
  for (const f of ['index.html', 'app/index.html', 'privacy.html', 'app.js', 'landing.js', 'app.css', 'theme.css', 'sw.js',
    'manifest.webmanifest', '_headers', 'icons/icon-192.png', 'icons/icon-512.png', 'icons/icon-512-maskable.png',
    'icons/icon-180.png', 'icons/icon.svg']) {
    assert.ok(existsSync(path.join(dist, f)), f);
  }
  const m = JSON.parse(readFileSync(path.join(dist, 'manifest.webmanifest'), 'utf8'));
  assert.equal(m.display, 'standalone');
  assert.equal(m.start_url, '/app/');
  assert.ok(m.icons.some((i) => i.sizes === '512x512' && i.purpose === 'maskable'));
  const png = readFileSync(path.join(dist, 'icons', 'icon-192.png'));
  assert.deepEqual([...png.subarray(0, 8)], [137, 80, 78, 71, 13, 10, 26, 10]);
  assert.equal(png.readUInt32BE(16), 192);
  const headers = readFileSync(path.join(dist, '_headers'), 'utf8');
  assert.match(headers, /Content-Security-Policy: default-src 'self'/);
  assert.match(headers, /frame-ancestors 'none'/);
  assert.match(headers, /connect-src 'self' https:\/\/[a-z0-9]+\.supabase\.co wss:/);
});

test('S15 Bible: one file per book, the index and the suggested set with text', () => {
  const bible = path.join(dist, 'bible');
  const idx = JSON.parse(readFileSync(path.join(bible, 'index.json'), 'utf8'));
  assert.equal(idx.t, 'WEB');
  assert.equal(idx.books.length, 66);
  for (const [code, , verses] of idx.books) {
    const chs = JSON.parse(readFileSync(path.join(bible, `${code}.json`), 'utf8'));
    assert.equal(chs.length, verses.length, code);
  }
  const ps = JSON.parse(readFileSync(path.join(bible, 'PSA.json'), 'utf8'));
  assert.ok(ps[22][0].includes('The LORD is my shepherd'));
  const sug = JSON.parse(readFileSync(path.join(bible, 'suggested.json'), 'utf8'));
  assert.ok(sug.length >= 300 && sug.every((v) => typeof v[5] === 'string' && [...v[5]].length <= idx.max));
});

test('the worker precaches the shell and never Supabase', () => {
  const sw = readFileSync(path.join(dist, 'sw.js'), 'utf8');
  assert.match(sw, /blockit-[0-9a-f]{12}/);
  assert.ok(sw.includes('"/app/"') && sw.includes('"/app.js"'));
  assert.ok(!sw.includes('supabase'));
  // The shell must bypass the HTTP cache on install (Cloudflare zones send max-age=14400).
  assert.match(sw, /cache:\s*['"]reload['"]/);
  for (const f of readdirSync(path.join(dist, 'chunks'))) assert.ok(sw.includes(`/chunks/${f}`), `shell has ${f}`);
  const headers = readFileSync(path.join(dist, '_headers'), 'utf8');
  assert.match(headers, /camera=\(self\)/, 'scanner may use the camera, nothing else may');
});

test('no source, maps or secrets in what gets deployed', () => {
  const files = walk(dist).map((f) => path.relative(dist, f).replace(/\\/g, '/'));
  assert.ok(!files.some((f) => /\.(map|ts|mjs)$|^src\/|node_modules|package/.test(f)), files.join(', '));
  const all = files.map((f) => readFileSync(path.join(dist, f), 'latin1')).join('\n');
  // (supabase-js mentions the "sb_secret_" prefix itself; a real key has a body.)
  assert.ok(!/sb_secret_[A-Za-z0-9_-]{10,}|SUPABASE_SERVICE_ROLE_KEY|\bre_[A-Za-z0-9]{8,}_[A-Za-z0-9]{8,}/.test(all), 'no secret keys');
});

test('S22: public pages load this build\'s CSS/JS, and those files are re-checked each visit', () => {
  const headers = readFileSync(path.join(dist, '_headers'), 'utf8');
  for (const f of ['/site.css', '/app.css', '/theme.css', '/landing.js', '/download.js', '/support.js']) {
    assert.match(headers, new RegExp(`^${f.replace('.', '\\.')}\\n  Cache-Control: no-cache$`, 'm'), f);
  }
  for (const p of ['index.html', 'download.html', 'privacy.html', 'support.html', 'download/iphone.html', 'download/android.html']) {
    const html = readFileSync(path.join(dist, p), 'utf8');
    assert.match(html, /href="\/site\.css\?v=[0-9a-f]{12}"/, p);
    assert.ok(!/(?:href|src)="\/(?:theme|app|site)\.css"|src="\/(?:landing|download|support)\.js"/.test(html), `${p}: unstamped link`);
  }
});
