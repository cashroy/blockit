// Builds the static site into dist/ for Cloudflare Pages (upload dist/ only:
// the repo is private and the source must not be deployed).
//
//   npm run build

import { build } from 'esbuild';
import { createHash } from 'node:crypto';
import { cpSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { deflateSync, crc32 } from 'node:zlib';
import { execFileSync } from 'node:child_process';
import { SITE } from './src/site.gen.js';

const here = path.dirname(fileURLToPath(import.meta.url));
const repo = path.join(here, '..', '..');
const dist = path.join(here, 'dist');

// The site address must be current (config/site.json).
execFileSync(process.execPath, [path.join(repo, 'tools', 'site-config.mjs'), '--check'], { stdio: 'inherit' });

rmSync(dist, { recursive: true, force: true });
mkdirSync(dist, { recursive: true });
cpSync(path.join(here, 'public'), dist, { recursive: true });
cpSync(path.join(repo, 'design', 'theme.css'), path.join(dist, 'theme.css'));
cpSync(path.join(here, 'src', 'app.css'), path.join(dist, 'app.css'));
cpSync(path.join(here, 'src', 'site.css'), path.join(dist, 'site.css')); // S22: public pages only
cpSync(path.join(here, 'src', 'reviews.css'), path.join(dist, 'reviews.css')); // /reviews and /stats
const fonts = path.join(repo, 'design', 'fonts');
if (existsSync(fonts) && readdirSync(fonts).some((f) => /\.(ttf|woff2)$/.test(f))) {
  cpSync(fonts, path.join(dist, 'fonts'), { recursive: true, filter: (p) => statSync(p).isDirectory() || /\.(ttf|woff2)$/.test(p) });
}

await build({
  entryPoints: { app: path.join(here, 'src', 'app.js'), landing: path.join(here, 'src', 'landing.js'), download: path.join(here, 'src', 'download.js'), support: path.join(here, 'src', 'support.js'),
    reviews: path.join(here, 'src', 'reviews.js'), stats: path.join(here, 'src', 'stats.js') },
  outdir: dist,
  bundle: true,
  format: 'esm',
  splitting: true, // jsQR loads only when the scanner opens
  chunkNames: 'chunks/[name]-[hash]',
  minify: true,
  target: ['es2022', 'safari16'],
  legalComments: 'none',
  logLevel: 'warning',
});

// -------------------------------------------------------- Bible (S15)
// The World English Bible, one book per file (the picker loads one book at
// a time; the service worker keeps what was opened), plus the curated
// "Suggested" set with its text. Same pack the PC reads.
{
  const { readPack, verseText, VERSE_MAX } = await import(pathToFileURL(path.join(repo, 'tools', 'bible-pack.mjs')).href);
  const pack = readPack();
  const out = path.join(dist, 'bible');
  mkdirSync(out, { recursive: true });
  writeFileSync(path.join(out, 'index.json'), JSON.stringify({
    t: pack.translation, max: VERSE_MAX,
    books: pack.books.map((b) => [b.code, b.name, b.chapters.map((c) => c[2])]),
  }));
  for (const b of pack.books) {
    const chapters = b.chapters.map((_, i) => pack.chapter(b.code, i + 1));
    writeFileSync(path.join(out, `${b.code}.json`), JSON.stringify(chapters));
  }
  const index = JSON.parse(readFileSync(path.join(repo, 'data', 'verses', 'index.json'), 'utf8'));
  writeFileSync(path.join(out, 'suggested.json'), JSON.stringify(index.verses.map(([book, ch, s, e, topics]) =>
    [book, ch, s, e, topics, verseText(pack, book, ch, s, e)])));
}

// ------------------------------------------------- quote pack (S15b)
// The built-in quotes the PC embeds, with the same key (FNV-1a 32 of the
// text), so a parent can hide some or turn the pack off from the phone.
{
  const { packKey, parsePack } = await import(pathToFileURL(path.join(here, 'src', 'pack.js')).href);
  const pack = parsePack(readFileSync(path.join(repo, 'crates', 'blockit-core', 'data', 'quotes.txt'), 'utf8'));
  mkdirSync(path.join(dist, 'pack'), { recursive: true });
  writeFileSync(path.join(dist, 'pack', 'quotes.json'), JSON.stringify(pack.map((q) => [packKey(q.text), q.text, q.author])));
}

// ------------------------------------------------- versions (S21)
// The newest release per platform, for the dashboard's "Needs updating".
// Read from GitHub's public releases list here, at build time, so the
// dashboard never calls GitHub. Rebuild and deploy after each release.
// Offline: the last deployed file is kept if it can be read, else nulls.
{
  const { newestByPlatform } = await import(pathToFileURL(path.join(here, 'src', 'versions.js')).href);
  let versions = null;
  try {
    const r = await fetch('https://api.github.com/repos/cashroy/blockit/releases?per_page=30', {
      headers: { Accept: 'application/vnd.github+json', 'User-Agent': 'blockit-site-build' },
      signal: AbortSignal.timeout(10_000),
    });
    if (!r.ok) throw new Error(`HTTP ${r.status}`);
    versions = newestByPlatform(await r.json());
  } catch (e) {
    try {
      const r = await fetch(new URL('/versions.json', SITE.siteUrl), { signal: AbortSignal.timeout(10_000) });
      versions = r.ok ? await r.json() : null;
    } catch { /* offline */ }
    console.warn(`versions.json: GitHub not reachable (${e.message}); ${versions ? 'kept the live file' : 'no versions'}`);
  }
  writeFileSync(path.join(dist, 'versions.json'), JSON.stringify(versions ?? { windows: null, chromeos: null, macos: null }));
}

// ------------------------------------------------------------- icons
// Placeholder until the owner supplies the icon: the red dot.
function png(size, { pad = 0.18 } = {}) {
  const raw = Buffer.alloc((size * 4 + 1) * size);
  const r = size * (0.5 - pad);
  const c = size / 2;
  for (let y = 0; y < size; y++) {
    raw[y * (size * 4 + 1)] = 0;
    for (let x = 0; x < size; x++) {
      const d = Math.hypot(x + 0.5 - c, y + 0.5 - c);
      const a = Math.max(0, Math.min(1, r - d + 0.5)); // anti-aliased edge
      const o = y * (size * 4 + 1) + 1 + x * 4;
      raw[o] = Math.round(255 + (0xe1 - 255) * a);
      raw[o + 1] = Math.round(255 + (0x06 - 255) * a);
      raw[o + 2] = Math.round(255 + (0x00 - 255) * a);
      raw[o + 3] = 255;
    }
  }
  const chunk = (type, data) => {
    const len = Buffer.alloc(4);
    len.writeUInt32BE(data.length);
    const td = Buffer.concat([Buffer.from(type), data]);
    const crc = Buffer.alloc(4);
    crc.writeUInt32BE(crc32(td) >>> 0);
    return Buffer.concat([len, td, crc]);
  };
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(size, 0);
  ihdr.writeUInt32BE(size, 4);
  ihdr[8] = 8; ihdr[9] = 6; ihdr[10] = 0; ihdr[11] = 0; ihdr[12] = 0;
  return Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), chunk('IHDR', ihdr),
    chunk('IDAT', deflateSync(raw, { level: 9 })), chunk('IEND', Buffer.alloc(0))]);
}
// S15b: iOS launch screens (white with the red dot) for the installed app,
// so opening it shows no blank flash before the page's own splash.
function splashPng(w, h) {
  const row = w * 4 + 1;
  const raw = Buffer.alloc(row * h, 255);
  const r = w * 0.045;
  const cx = w / 2;
  const cy = h / 2;
  for (let y = Math.floor(cy - r - 2); y <= Math.ceil(cy + r + 2); y++) {
    for (let x = Math.floor(cx - r - 2); x <= Math.ceil(cx + r + 2); x++) {
      const a = Math.max(0, Math.min(1, r - Math.hypot(x + 0.5 - cx, y + 0.5 - cy) + 0.5));
      const o = y * row + 1 + x * 4;
      raw[o] = Math.round(255 + (0xe1 - 255) * a);
      raw[o + 1] = Math.round(255 + (0x06 - 255) * a);
      raw[o + 2] = Math.round(255 * (1 - a));
    }
  }
  for (let y = 0; y < h; y++) raw[y * row] = 0;
  const chunk = (type, data) => {
    const len = Buffer.alloc(4);
    len.writeUInt32BE(data.length);
    const td = Buffer.concat([Buffer.from(type), data]);
    const crc = Buffer.alloc(4);
    crc.writeUInt32BE(crc32(td) >>> 0);
    return Buffer.concat([len, td, crc]);
  };
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(w, 0);
  ihdr.writeUInt32BE(h, 4);
  ihdr[8] = 8; ihdr[9] = 6;
  return Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), chunk('IHDR', ihdr),
    chunk('IDAT', deflateSync(raw, { level: 9 })), chunk('IEND', Buffer.alloc(0))]);
}
// [CSS width, CSS height, pixel ratio] of iPhones (portrait).
const IPHONES = [[440, 956, 3], [402, 874, 3], [430, 932, 3], [393, 852, 3], [428, 926, 3], [390, 844, 3],
  [375, 812, 3], [414, 896, 3], [414, 896, 2], [414, 736, 3], [375, 667, 2], [320, 568, 2]];
mkdirSync(path.join(dist, 'splash'), { recursive: true });
const startup = IPHONES.map(([w, h, r]) => {
  const f = `/splash/${w * r}x${h * r}.png`;
  writeFileSync(path.join(dist, f), splashPng(w * r, h * r));
  return `<link rel="apple-touch-startup-image" href="${f}" media="(device-width: ${w}px) and (device-height: ${h}px) and (-webkit-device-pixel-ratio: ${r}) and (orientation: portrait)">`;
});
{
  const f = path.join(dist, 'app', 'index.html');
  writeFileSync(f, readFileSync(f, 'utf8').replace('<!-- STARTUP-IMAGES -->', startup.join('\n  ')));
}

mkdirSync(path.join(dist, 'icons'), { recursive: true });
for (const s of [180, 192, 512]) writeFileSync(path.join(dist, 'icons', `icon-${s}.png`), png(s));
writeFileSync(path.join(dist, 'icons', 'icon-512-maskable.png'), png(512, { pad: 0.28 }));
writeFileSync(path.join(dist, 'icons', 'icon.svg'),
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect width="64" height="64" rx="14" fill="#fff"/><circle cx="32" cy="32" r="20" fill="#e10600"/></svg>\n');

// ------------------------------------------------- headers + worker
const supa = new URL(SITE.supabaseUrl).host;
const csp = [
  "default-src 'self'",
  // Turnstile (the reviews form, once its key is set) and GitHub's release
  // counts (the owner's /stats page).
  "script-src 'self' 'wasm-unsafe-eval' https://challenges.cloudflare.com",
  "frame-src https://challenges.cloudflare.com",
  `connect-src 'self' https://${supa} wss://${supa} https://api.github.com`,
  "img-src 'self' data:",
  "style-src 'self'",
  "font-src 'self'",
  "manifest-src 'self'",
  "worker-src 'self'",
  "object-src 'none'",
  "base-uri 'self'",
  "form-action 'self'",
  "frame-ancestors 'none'",
].join('; ');
writeFileSync(path.join(dist, '_headers'), `/*
  Content-Security-Policy: ${csp}
  X-Content-Type-Options: nosniff
  Referrer-Policy: no-referrer
  Permissions-Policy: camera=(self), microphone=(), geolocation=(), interest-cohort=()
  Cross-Origin-Opener-Policy: same-origin
  X-Frame-Options: DENY
  Strict-Transport-Security: max-age=31536000

/sw.js
  Cache-Control: no-cache

# Root files the public pages load: check every visit (cheap, ETags), so a
# deploy never pairs new pages with an old stylesheet (S22).
/site.css
  Cache-Control: no-cache

/app.css
  Cache-Control: no-cache

/theme.css
  Cache-Control: no-cache

/glyphs.svg
  Cache-Control: no-cache

/landing.js
  Cache-Control: no-cache

/download.js
  Cache-Control: no-cache

/support.js
  Cache-Control: no-cache

/reviews.js
  Cache-Control: no-cache

/reviews.css
  Cache-Control: no-cache

/stats.js
  Cache-Control: no-cache

# The owner's page: never cached, never indexed.
/stats
  Cache-Control: no-store
  X-Robots-Tag: noindex, nofollow

/stats.html
  Cache-Control: no-store
  X-Robots-Tag: noindex, nofollow

/app.js
  Cache-Control: no-cache

/manifest.webmanifest
  Cache-Control: no-cache

/versions.json
  Cache-Control: no-cache

/app/*
  Cache-Control: no-cache

/chunks/*
  Cache-Control: public, max-age=31536000, immutable

/splash/*
  Cache-Control: public, max-age=604800
`);

const shell = ['/', '/app/', '/privacy.html', '/download.html', '/download/iphone.html', '/download/android.html', '/support.html', '/reviews.html', '/app.js', '/landing.js', '/download.js', '/support.js', '/reviews.js', '/app.css', '/site.css', '/reviews.css', '/glyphs.svg', '/theme.css', '/manifest.webmanifest',
  '/icons/icon.svg', '/icons/icon-180.png', '/icons/icon-192.png', '/icons/icon-512.png',
  // Shared chunks the pages import (and jsQR, so scanning works offline too).
  ...readdirSync(path.join(dist, 'chunks')).map((f) => `/chunks/${f}`)];
const hash = createHash('sha256');
for (const p of shell) {
  const f = path.join(dist, p.endsWith('/') ? `${p}index.html` : p);
  hash.update(readFileSync(f));
}
const version = hash.digest('hex').slice(0, 12);
await build({
  entryPoints: [path.join(here, 'src', 'sw.js')],
  outfile: path.join(dist, 'sw.js'),
  bundle: false,
  minify: true,
  define: { __VERSION__: JSON.stringify(version), __SHELL__: JSON.stringify(shell) },
  logLevel: 'warning',
});

// Public pages: stamp this build's version on their CSS/JS links, so a
// browser (or an older service worker) holding last deploy's copy fetches
// the new one at once. Source HTML keeps plain links.
const PUBLIC = ['index.html', 'download.html', 'privacy.html', 'support.html', 'download/iphone.html', 'download/android.html', 'reviews.html', 'stats.html'];
for (const p of PUBLIC) {
  const f = path.join(dist, p);
  const html = readFileSync(f, 'utf8').replace(/((?:href|src)="\/(?:theme|app|site|reviews)\.css|src="\/(?:landing|download|support|reviews|stats)\.js)"/g, `$1?v=${version}"`);
  writeFileSync(f, html);
}

const size = (f) => (statSync(path.join(dist, f)).size / 1024).toFixed(0);
console.log(`built dist/ for ${SITE.siteUrl} (app.js ${size('app.js')} KB, version ${version})`);
