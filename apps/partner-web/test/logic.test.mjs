import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { argon2id, argon2Verify } from 'hash-wasm';
import { ALPHABET, randomCode, normaliseCode, makeRecoveryCode, makeUninstallToken, recoveryHash, argon2idPhc } from '../src/secrets.js';
import * as fn from '../../../supabase/functions/auth-extra/handler.ts';
import { describe, deviceStatus, timeAgo, pauseState } from '../src/events.js';
import { createQueue, memoryStorage, isNetworkError } from '../src/queue.js';
import { signinGuard } from '../src/guard.js';
import { VERSES, BOOKS, TOPICS, formatRef, searchVerses, parseReference } from '../src/verses.js';
import { wording, KINDS, kindMode } from '../src/wording.js';
import { SITE } from '../src/site.gen.js';
import { pairLink, codeFromText, qrMatrix } from '../src/qr.js';
import jsQR from 'jsqr';

const here = path.dirname(fileURLToPath(import.meta.url));
const repo = path.join(here, '..', '..', '..');

test('codes: 31-letter alphabet, grouped, unbiased draw', () => {
  const rc = makeRecoveryCode();
  assert.match(rc, /^([A-HJKMNP-Z2-9]{4}-){5}[A-HJKMNP-Z2-9]{4}$/);
  assert.match(makeUninstallToken(), /^[A-HJKMNP-Z2-9]{4}-[A-HJKMNP-Z2-9]{4}-[A-HJKMNP-Z2-9]{4}$/);
  assert.equal(ALPHABET.length, 31);
  // Bytes >= 248 are skipped (else the first 8 letters would be favoured).
  let calls = 0;
  const code = randomCode(1, 4, (n) => {
    calls++;
    return calls === 1 ? new Uint8Array(n).fill(250) : new Uint8Array(n).fill(31 + 2);
  });
  assert.equal(code, 'CCCC');
  assert.equal(calls, 2);
});

test('recovery code hashing matches the Edge Function exactly', async () => {
  const code = 'abcd-efgh jkmn';
  assert.equal(normaliseCode(code), fn.normaliseCode(code));
  assert.equal(await recoveryHash(code), await fn.sha256Hex(fn.normaliseCode(code)));
  assert.match(await recoveryHash(code), /^[0-9a-f]{64}$/);
});

test('Argon2id hashes use the device parameters and verify', async () => {
  const phc = await argon2idPhc('ABCD-EFGH-JKMN', argon2id);
  assert.match(phc, /^\$argon2id\$v=19\$m=19456,t=2,p=1\$[A-Za-z0-9+/]{22}\$[A-Za-z0-9+/]{43}$/);
  assert.equal(await argon2Verify({ password: 'ABCD-EFGH-JKMN', hash: phc }), true);
  assert.equal(await argon2Verify({ password: 'abcd-efgh-jkmn', hash: phc }), false);
  assert.ok(phc.length <= 256, 'device limit');
  assert.notEqual(phc, await argon2idPhc('ABCD-EFGH-JKMN', argon2id), 'fresh salt');
});

test('events read well and never need screen content', () => {
  assert.equal(describe({ kind: 'block', category: 'explicit_image', app_name: 'chrome.exe', count: 3 }).text,
    'Blocked 3×: explicit image in chrome.exe');
  assert.equal(describe({ kind: 'block', category: 'adult_domain', domain: 'x.example', count: 1 }).text,
    'Blocked: adult site on x.example');
  assert.equal(describe({ kind: 'tamper', detail: 'silent' }).tone, 'alert');
  assert.equal(describe({ kind: 'service_stop', detail: 'shutdown' }).tone, 'info');
  assert.equal(describe({ kind: 'service_stop', detail: 'stop' }).tone, 'alert');
  assert.equal(describe({ kind: 'protection_off', detail: 'hosts,dns' }).text, 'Turned off: SafeSearch, family DNS');
  assert.equal(describe({ kind: 'settings_changed', detail: 'schedule' }).text, 'Settings changed: schedule');
  assert.equal(describe({ kind: 'marked_wrong', app_name: 'chrome.exe', count: 2 }).text, 'Marked a block wrong in chrome.exe, 2nd today');
  assert.equal(describe({ kind: 'marked_wrong', app_name: 'chrome.exe', count: 2 }).tone, 'alert');
  assert.equal(describe({ kind: 'marked_wrong', detail: 'ask', count: 1 }).text, 'Said a block was wrong and asked you, 1st today');
  assert.equal(describe({ kind: 'marked_wrong', count: 13 }).text, 'Marked a block wrong, 13th today');
  for (const k of ['block', 'unblock_request', 'service_start', 'service_stop', 'uninstall_started', 'uninstall_refused',
    'paused', 'resumed', 'protection_off', 'password_reset', 'struggling', 'tamper', 'settings_changed',
    'password_changed', 'remote_off', 'partner_removed', 'marked_wrong']) {
    const d = describe({ kind: k, count: 1 });
    assert.ok(d.text && d.text !== k, k);
  }
  const now = Date.parse('2026-11-30T12:00:00Z');
  assert.equal(deviceStatus({ last_seen_at: '2026-11-30T11:55:00Z' }, now).online, true);
  assert.equal(deviceStatus({ last_seen_at: '2026-11-30T10:00:00Z' }, now).text, 'Last seen 2 h ago');
  assert.equal(deviceStatus({ last_seen_at: null }, now).online, false);
  assert.equal(timeAgo(3 * 86400000), '3 days ago');
  assert.equal(pauseState([{ kind: 'block' }, { kind: 'paused' }, { kind: 'resumed' }]), true);
  assert.equal(pauseState([{ kind: 'resumed' }, { kind: 'paused' }]), false);
});

test('offline queue: keeps order, waits while offline, drops refused items', async () => {
  const storage = memoryStorage();
  const sent = [];
  let online = false;
  const q = createQueue({
    storage,
    send: async (op) => {
      if (!online) throw new TypeError('Failed to fetch');
      if (op.bad) throw Object.assign(new Error('not a partner of this device'), { code: '42501' });
      sent.push(op.n);
    },
  });
  q.add({ n: 1 }, 'one');
  q.add({ n: 2, bad: true }, 'two');
  q.add({ n: 3 }, 'three');
  assert.equal(await q.flush(), 0);
  assert.equal(q.items().length, 3, 'nothing lost while offline');
  online = true;
  const refused = [];
  assert.equal(await q.flush((item) => refused.push(item.label)), 2);
  assert.deepEqual(sent, [1, 3]);
  assert.deepEqual(refused, ['two']);
  assert.equal(q.items().length, 0);
  // Survives a reload (same storage).
  q.add({ n: 4 }, 'four');
  const again = createQueue({ storage, send: async () => {} });
  assert.equal(again.items()[0].label, 'four');
  assert.equal(isNetworkError(new Error('duplicate key')), false);
  assert.equal(isNetworkError(new TypeError('Load failed')), true);
});

test('password lockout on this phone: 5 wrong in 15 min', () => {
  let t = 1_000_000;
  const g = signinGuard(memoryStorage(), () => t);
  for (let i = 0; i < 4; i++) g.failed('A@x.com');
  assert.equal(g.waitMs('a@x.com'), 0);
  g.failed('a@x.com');
  assert.ok(g.waitMs('a@x.com') > 14 * 60000);
  t += 15 * 60000 + 1;
  assert.equal(g.waitMs('a@x.com'), 0);
  g.failed('a@x.com');
  g.succeeded('a@x.com');
  assert.equal(g.waitMs('a@x.com'), 0);
});

test('verse index: every reference is valid for the server', () => {
  const sql = readFileSync(path.join(repo, 'supabase', 'migrations', '20261128000002_quotes_verses.sql'), 'utf8');
  const chapters = Object.fromEntries([...sql.matchAll(/\('([1-3A-Z][A-Z0-9]{2})',\s*\d+,'[^']+',(\d+)\)/g)].map((m) => [m[1], Number(m[2])]));
  assert.equal(Object.keys(chapters).length, 66);
  assert.deepEqual(Object.keys(BOOKS).sort(), Object.keys(chapters).sort());
  const seen = new Set();
  for (const v of VERSES) {
    const ref = formatRef(v);
    assert.ok(chapters[v.book], ref);
    assert.ok(v.chapter >= 1 && v.chapter <= chapters[v.book], ref);
    assert.ok(v.verse_start >= 1 && v.verse_start <= 176, ref);
    if (v.verse_end !== null) assert.ok(v.verse_end > v.verse_start && v.verse_end <= v.verse_start + 5, ref);
    assert.ok(v.topics.length >= 1, ref);
    assert.ok(!seen.has(ref), `duplicate ${ref}`);
    seen.add(ref);
  }
  assert.equal(formatRef({ book: '1CO', chapter: 10, verse_start: 13, verse_end: null }), '1 Corinthians 10:13');
  assert.ok(searchVerses('temptation').some((v) => v.book === '1CO'));
  assert.ok(searchVerses('1 cor').every((v) => v.book === '1CO'));
  assert.ok(searchVerses('psalm').length > 3);
  assert.ok(TOPICS.includes('hope'));
  assert.ok(VERSES.length >= 300, 'a few hundred suggested verses');
});

test('S15 verse references typed in the picker', () => {
  const r = (q) => parseReference(q);
  assert.deepEqual(r('1 Corinthians 10:13'), { book: '1CO', chapter: 10, verse_start: 13, verse_end: null });
  assert.deepEqual(r('1 cor 10:13-14'), { book: '1CO', chapter: 10, verse_start: 13, verse_end: 14 });
  assert.deepEqual(r('Psalm 46'), { book: 'PSA', chapter: 46, verse_start: null, verse_end: null });
  assert.equal(r('john 3:16').book, 'JHN');
  assert.equal(r('1 john 4:18').book, '1JN');
  assert.equal(r('phil 4:13').book, 'PHP');
  assert.equal(r('Song of Songs 2').book, 'SNG');
  assert.equal(r('PSA 23').book, 'PSA');
  assert.equal(r('psalms').chapter, null);
  assert.equal(r('temptation'), null);
  assert.equal(r('x'), null);
});

test('Self and Parent wording differ where it matters', () => {
  assert.equal(wording('parent').them, 'your child');
  assert.equal(wording('self').them, 'your friend');
  assert.notEqual(wording('parent').pairHint, wording('self').pairHint);
  assert.deepEqual(KINDS.map((k) => k.value), ['parent', 'partner']);
  assert.equal(kindMode('parent'), 'parent');
  assert.equal(kindMode('partner'), 'self');
  assert.equal(kindMode(undefined), 'self');
});

test('site address comes from config/site.json (one place)', () => {
  execFileSync(process.execPath, [path.join(repo, 'tools', 'site-config.mjs'), '--check']);
  const cfg = JSON.parse(readFileSync(path.join(repo, 'config', 'site.json'), 'utf8'));
  assert.equal(SITE.siteUrl, new URL(cfg.site_url).origin);
  assert.ok(SITE.origins.includes(SITE.siteUrl));
  assert.equal(typeof SITE.googleSignIn, 'boolean');
  assert.equal(SITE.googleSignIn, !!cfg.google_sign_in);
  const project = JSON.parse(readFileSync(path.join(repo, 'supabase', 'project.json'), 'utf8'));
  assert.equal(SITE.supabasePublishableKey, project.publishable_key);
  assert.match(SITE.supabasePublishableKey, /^sb_publishable_/, 'never a secret key');
  // No other source file hard-codes an address.
  for (const f of ['src/app.js', 'src/api.js', 'public/index.html', 'public/app/index.html', 'public/manifest.webmanifest']) {
    const text = readFileSync(path.join(here, '..', f), 'utf8');
    assert.ok(!/pages\.dev|dpdns|cashroy\.uk/.test(text), f);
  }
});

test('QR pairing: deep link round-trips through a real QR encode + decode', () => {
  const link = pairLink('abcd efgh');
  assert.equal(link, `${SITE.siteUrl}/app/#/pair/ABCD-EFGH`);
  assert.equal(codeFromText(link), 'ABCD-EFGH');
  assert.equal(codeFromText('abcd-efgh'), 'ABCD-EFGH');
  assert.equal(codeFromText('ABCD EFGH'), 'ABCD-EFGH');
  assert.equal(codeFromText('https://evil.example/app/#/pair/ABCD-EFGH'), null, "someone else's site");
  assert.equal(codeFromText('ABCD-EFG0'), null, 'not in the alphabet');
  assert.equal(codeFromText('hello'), null);
  // Render the matrix to pixels and read it back with jsQR (what the phone does).
  const m = qrMatrix(link);
  const scale = 4;
  const n = (m.length + 8) * scale;
  const px = new Uint8ClampedArray(n * n * 4).fill(255);
  m.forEach((row, r) => row.forEach((on, c) => {
    if (!on) return;
    for (let y = 0; y < scale; y++) for (let x = 0; x < scale; x++) {
      const i = (((r + 4) * scale + y) * n + (c + 4) * scale + x) * 4;
      px[i] = px[i + 1] = px[i + 2] = 0;
    }
  }));
  assert.equal(jsQR(px, n, n)?.data, link);
});

test('S15b pack keys match the PC (FNV-1a 32 of UTF-8) and the pack parses like the PC', async () => {
  const { packKey, parsePack, searchPack } = await import('../src/pack.js');
  assert.equal(packKey(''), '811c9dc5');
  assert.equal(packKey('a'), 'e40c292c');
  assert.equal(packKey('é'), packKey('\u00e9'));
  const pack = parsePack(readFileSync(path.join(repo, 'crates', 'blockit-core', 'data', 'quotes.txt'), 'utf8'));
  assert.ok(pack.length >= 200);
  assert.equal(new Set(pack.map((q) => packKey(q.text))).size, pack.length, 'keys are unique');
  assert.deepEqual(parsePack('# c\nHi|Me\n\nNo bar\nOurs|\n'), [{ text: 'Hi', author: 'Me' }, { text: 'Ours', author: '' }]);
  assert.equal(searchPack([{ text: 'Be kind', author: 'X' }, { text: 'Rest', author: 'Kindred' }], 'kind').length, 2);
});
