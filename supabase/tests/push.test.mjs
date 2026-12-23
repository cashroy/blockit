// S14b Web Push: the encryption is checked by decrypting with an
// independent RFC 8291 implementation (node:crypto), the VAPID JWT by
// verifying it, and push-send's handler end to end against the real
// migrations on PGlite with a fake push service.

import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { randomUUID, createECDH, createDecipheriv, hkdfSync, generateKeyPairSync, createPublicKey, verify } from 'node:crypto';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import { encryptPayload, importVapidKey, vapidAuth } from '../functions/_shared/webpush.ts';
import { handle, alertText, sentence } from '../functions/push-send/handler.ts';

const here = path.dirname(fileURLToPath(import.meta.url));

// A browser's side of a subscription.
function browser() {
  const ecdh = createECDH('prime256v1');
  ecdh.generateKeys();
  const auth = Buffer.from(randomUUID().replace(/-/g, ''), 'hex');
  return {
    p256dh: ecdh.getPublicKey().toString('base64url'),
    auth: auth.toString('base64url'),
    decrypt(body) {
      const b = Buffer.from(body);
      const salt = b.subarray(0, 16);
      const rs = b.readUInt32BE(16);
      const idlen = b[20];
      const asPublic = b.subarray(21, 21 + idlen);
      const cipher = b.subarray(21 + idlen);
      assert.equal(rs, 4096);
      const secret = ecdh.computeSecret(asPublic);
      const info = Buffer.concat([Buffer.from('WebPush: info\0'), ecdh.getPublicKey(), asPublic]);
      const ikm = Buffer.from(hkdfSync('sha256', secret, auth, info, 32));
      const cek = Buffer.from(hkdfSync('sha256', ikm, salt, Buffer.from('Content-Encoding: aes128gcm\0'), 16));
      const nonce = Buffer.from(hkdfSync('sha256', ikm, salt, Buffer.from('Content-Encoding: nonce\0'), 12));
      const d = createDecipheriv('aes-128-gcm', cek, nonce);
      d.setAuthTag(cipher.subarray(cipher.length - 16));
      const plain = Buffer.concat([d.update(cipher.subarray(0, cipher.length - 16)), d.final()]);
      assert.equal(plain[plain.length - 1], 2, 'last-record delimiter');
      return plain.subarray(0, plain.length - 1).toString();
    },
  };
}

function vapidPair() {
  const { publicKey, privateKey } = generateKeyPairSync('ec', { namedCurve: 'P-256' });
  const pub = publicKey.export({ format: 'jwk' });
  const raw = Buffer.concat([Buffer.from([4]), Buffer.from(pub.x, 'base64url'), Buffer.from(pub.y, 'base64url')]);
  return { publicKey: raw.toString('base64url'), privateKey: privateKey.export({ format: 'jwk' }).d, subject: 'https://blockit.example', nodeKey: publicKey };
}

test('payload encryption decrypts with an independent RFC 8291 implementation', async () => {
  const b = browser();
  const text = JSON.stringify({ title: 'block it. alert', body: 'Sam’s PC: someone stopped protection.' });
  const body = await encryptPayload(new TextEncoder().encode(text), b.p256dh, b.auth);
  assert.equal(b.decrypt(body), text);
  // a different browser can't read it
  assert.throws(() => browser().decrypt(body));
  await assert.rejects(encryptPayload(new Uint8Array(1), 'short', b.auth));
});

test('VAPID: ES256 JWT for the push service origin, verifiable with the public key', async () => {
  const v = vapidPair();
  const key = await importVapidKey(v);
  const h = await vapidAuth('https://fcm.googleapis.com/fcm/send/abc', v, key, 1_800_000_000);
  const m = /^vapid t=([^.]+)\.([^.]+)\.([^,]+), k=(.+)$/.exec(h);
  assert.ok(m, h);
  assert.equal(m[4], v.publicKey);
  const claims = JSON.parse(Buffer.from(m[2], 'base64url').toString());
  assert.deepEqual(claims, { aud: 'https://fcm.googleapis.com', exp: 1_800_000_000 + 43200, sub: 'https://blockit.example' });
  const ok = verify('sha256', Buffer.from(`${m[1]}.${m[2]}`), { key: v.nodeKey, dsaEncoding: 'ieee-p1363' }, Buffer.from(m[3], 'base64url'));
  assert.ok(ok);
});

// ---------------------------------------------------- push-send on PGlite

let lite;
before(async () => {
  const { PGlite } = await import('@electric-sql/pglite');
  lite = await PGlite.create();
  await lite.exec(readFileSync(path.join(here, 'shim', 'supabase_auth_shim.sql'), 'utf8'));
  const dir = path.join(here, '..', 'migrations');
  for (const f of readdirSync(dir).filter((f) => f.endsWith('.sql')).sort()) {
    await lite.exec(readFileSync(path.join(dir, f), 'utf8'));
  }
});
after(() => lite?.close());

async function as(claims, fn) {
  await lite.exec('begin');
  try {
    await lite.query("select set_config('request.jwt.claims', $1, true)", [JSON.stringify(claims)]);
    await lite.query(`set local role ${claims.role}`);
    const r = await fn();
    await lite.exec('commit');
    return r;
  } catch (e) {
    await lite.exec('rollback');
    throw e;
  }
}

async function rpc(name, args) {
  const keys = Object.keys(args);
  const call = `public.${name}(${keys.map((k, i) => `${k} => $${i + 1}`).join(', ')})`;
  return as({ role: 'service_role' }, async () => (await lite.query(`select * from ${call}`, keys.map((k) => args[k]))).rows);
}

test('push-send drains the outbox: one message per partner phone, gone subscriptions removed', async () => {
  // device + partner + subscription
  const dev = randomUUID();
  const p = randomUUID();
  await lite.query('insert into auth.users (id, email, is_anonymous) values ($1, null, true), ($2, $3, false)', [dev, p, `${p}@t.invalid`]);
  const deviceId = await as({ sub: dev, role: 'authenticated', is_anonymous: true }, async () =>
    (await lite.query("select public.register_device('Sam''s PC', 'windows', 'self', $1) as id", ['A'.repeat(43) + '='])).rows[0].id);
  const code = await as({ sub: dev, role: 'authenticated', is_anonymous: true }, async () =>
    (await lite.query('select code from public.create_pairing_code()')).rows[0].code);
  const phone = browser();
  const gonePhone = browser();
  await as({ sub: p, role: 'authenticated', is_anonymous: false }, async () => {
    await lite.query('select public.claim_pairing_code($1, $2)', [code, 'Mum']);
    await lite.query('insert into public.push_subscriptions (endpoint, p256dh, auth) values ($1, $2, $3), ($4, $5, $6)',
      ['https://push.example.com/ok', phone.p256dh, phone.auth, 'https://push.example.com/gone', gonePhone.p256dh, gonePhone.auth]);
  });
  await as({ sub: dev, role: 'authenticated', is_anonymous: true }, async () => {
    await lite.query("insert into public.device_events (device_id, kind, detail, occurred_at) values ($1, 'tamper', 'silent', now()), ($1, 'block', null, now())", [deviceId]);
    await lite.query("insert into public.unblock_requests (device_id, app_name) values ($1, 'chrome.exe')", [deviceId]);
  });

  const v = vapidPair();
  const got = [];
  const fakeFetch = async (url, init) => {
    assert.match(init.headers.authorization, /^vapid t=/);
    assert.equal(init.headers['content-encoding'], 'aes128gcm');
    if (url.endsWith('/gone')) return new Response(null, { status: 410 });
    got.push(JSON.parse(phone.decrypt(init.body)));
    return new Response(null, { status: 201 });
  };
  const res = await handle(new Request('https://fn.local/push-send', { method: 'POST' }), { rpc, fetch: fakeFetch, vapid: v });
  assert.deepEqual(await res.json(), { sent: 2, gone: 2, failed: 0 });
  assert.deepEqual(got.map((m) => `${m.title} | ${m.body}`).sort(), [
    "Sam's PC | Asking to unblock something.",
    "Sam's PC | Went silent without shutting down or sleeping.",
  ]);
  assert.ok(got.every((m) => m.url === `/app/#/d/${deviceId}`));
  assert.equal((await lite.query('select count(*)::int as n from public.push_subscriptions')).rows[0].n, 1, 'gone one removed');
  const again = await handle(new Request('https://fn.local/push-send', { method: 'POST' }), { rpc, fetch: fakeFetch, vapid: v });
  assert.deepEqual(await again.json(), { sent: 0, gone: 0, failed: 0 });
  // no keys configured -> 503, nothing taken
  assert.equal((await handle(new Request('https://fn.local/', { method: 'POST' }), { rpc, fetch: fakeFetch, vapid: null })).status, 503);
  assert.equal(alertText('service_stop', 'stop'), 'someone stopped protection');
  assert.equal(sentence(alertText('uninstall_started', null)), 'block it. was uninstalled.');
  assert.equal(sentence(alertText('uninstall_refused', null)), 'Someone tried to uninstall block it.');
});

test('S15 push texts: struggling and weekly summary say counts only', async () => {
  const { message, summaryText } = await import('../functions/push-send/handler.ts');
  const base = { outbox_id: 1, device_id: 'd', device_name: "Sam's PC", mode: 'self', event_kind: null, sub_id: 's', endpoint: 'e', p256dh: 'p', auth: 'a' };
  assert.equal(message({ ...base, kind: 'struggling', detail: null }).body, 'They pressed “I’m struggling”. A kind message could help.');
  assert.equal(summaryText('blocks=3,streak=12,struggling=1'), 'Weekly summary: 3 blocks this week, a 12 day streak, “I’m struggling” 1 time.');
  assert.equal(summaryText('blocks=1,streak=0,struggling=0'), 'Weekly summary: 1 block this week, a 0 day streak.');
  assert.equal(summaryText('blocks=<script>,streak=2'), 'Weekly summary: 0 blocks this week, a 2 day streak.');
  assert.equal(message({ ...base, kind: 'summary', detail: 'blocks=2,streak=5' }).title, "Sam's PC");
});

test('S17c push texts: marked wrong (counts, app, burst) and summary count', async () => {
  const { message, wrongText, ordinal, summaryText } = await import('../functions/push-send/handler.ts');
  const base = { outbox_id: 1, device_id: 'd', device_name: "Sam's PC", mode: 'self', event_kind: 'marked_wrong', sub_id: 's', endpoint: 'e', p256dh: 'p', auth: 'a' };
  assert.deepEqual([1, 2, 3, 4, 11, 12, 13, 21, 22].map(ordinal), ['1st', '2nd', '3rd', '4th', '11th', '12th', '13th', '21st', '22nd']);
  assert.equal(wrongText('2,one,chrome.exe').body, 'Marked a block wrong in chrome.exe, 2nd today.');
  assert.equal(wrongText('1,one,').body, 'Marked a block wrong, 1st today.');
  const b = wrongText('3,burst,Discord, beta');
  assert.equal(b.burst, true);
  assert.equal(b.body, 'Marked blocks wrong again in Discord beta, 3rd today. More than once in 10 minutes: a check-in could help.');
  assert.equal(wrongText('x,one,<b>evil</b>').body, 'Marked a block wrong in bevilb.');
  assert.equal(message({ ...base, kind: 'wrong', detail: '1,one,code.exe' }).tag, 'wrong-d');
  assert.equal(message({ ...base, kind: 'update', detail: '1.2.3' }).body, 'Asking to update block it.');
  assert.equal(message({ ...base, kind: 'wrong', detail: '2,burst,code.exe' }).tag, 'wrong-burst-d');
  assert.equal(summaryText('blocks=3,streak=12,struggling=0,wrong=2'), 'Weekly summary: 3 blocks this week, a 12 day streak, marked a block wrong 2 times.');
});
