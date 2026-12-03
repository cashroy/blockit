// S14 auth-extra Edge Function, end to end in Node: the real handler.ts and
// the real @simplewebauthn/server checks, against the real migrations on
// PGlite, with a small software authenticator (P-256, "none" attestation)
// standing in for a phone.

import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { randomUUID, generateKeyPairSync, createHash, sign } from 'node:crypto';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import * as webauthn from '@simplewebauthn/server';
import { handle, normaliseCode, sha256Hex, pinHash, b64url } from '../functions/auth-extra/handler.ts';

const here = path.dirname(fileURLToPath(import.meta.url));
const ORIGIN = 'https://blockit.example';
const RP_ID = 'blockit.example';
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

// ------------------------------------------------------------ fake deps

const SCALAR = new Set(['svc_auth_locked', 'svc_auth_failed', 'svc_auth_clear', 'svc_challenge_new',
  'svc_passkey_add', 'svc_passkey_used', 'svc_recovery_use',
  'svc_stepup_grant', 'svc_stepup_valid', 'svc_pin_set', 'svc_pin_failed', 'svc_pin_ok']);

async function rpc(name, args) {
  const keys = Object.keys(args);
  const call = `public.${name}(${keys.map((k, i) => `${k} => $${i + 1}`).join(', ')})`;
  await lite.exec('begin');
  try {
    await lite.query("select set_config('request.jwt.claims', '{\"role\":\"service_role\"}', true)");
    await lite.query('set local role service_role');
    const r = SCALAR.has(name)
      ? (await lite.query(`select ${call} as v`, keys.map((k) => args[k]))).rows[0].v
      : (await lite.query(`select * from ${call}`, keys.map((k) => args[k]))).rows;
    await lite.exec('commit');
    return r;
  } catch (e) {
    await lite.exec('rollback');
    throw e;
  }
}

const users = new Map(); // jwt -> user
const passwords = new Map();
async function partner() {
  const id = randomUUID();
  const email = `${id.slice(0, 8)}@test.invalid`;
  await lite.query('insert into auth.users (id, email, is_anonymous) values ($1, $2, false)', [id, email]);
  const user = { id, email, is_anonymous: false };
  users.set(`jwt-${id}`, user);
  return user;
}

const deps = {
  origins: [ORIGIN, 'http://localhost:8788'],
  rpName: 'block it.',
  webauthn,
  rpc,
  userFromJwt: async (jwt) => users.get(jwt) ?? null,
  issueSession: async (userId) => ({ access_token: `session-for-${userId}` }),
  setPassword: async (userId, pw) => void passwords.set(userId, pw),
  deleteUser: async (userId) => void (await lite.query('delete from auth.users where id = $1', [userId])),
};

async function call(body, { jwt, origin = ORIGIN, ip = '203.0.113.7' } = {}) {
  const headers = { 'content-type': 'application/json', origin, 'cf-connecting-ip': ip };
  if (jwt) headers.authorization = `Bearer ${jwt}`;
  const res = await handle(new Request('https://fn.local/auth-extra', {
    method: 'POST', headers, body: JSON.stringify(body),
  }), deps);
  return { status: res.status, body: await res.json(), cors: res.headers.get('access-control-allow-origin') };
}

// ------------------------------------------------- software authenticator

function cbor(v) {
  const head = (major, n) => {
    if (n < 24) return Buffer.from([(major << 5) | n]);
    if (n < 256) return Buffer.from([(major << 5) | 24, n]);
    if (n < 65536) return Buffer.from([(major << 5) | 25, n >> 8, n & 255]);
    throw new Error('too big');
  };
  if (typeof v === 'number') return v >= 0 ? head(0, v) : head(1, -1 - v);
  if (typeof v === 'string') return Buffer.concat([head(3, Buffer.byteLength(v)), Buffer.from(v)]);
  if (Buffer.isBuffer(v)) return Buffer.concat([head(2, v.length), v]);
  if (v instanceof Map) {
    return Buffer.concat([head(5, v.size), ...[...v].flatMap(([k, x]) => [cbor(k), cbor(x)])]);
  }
  throw new Error('cbor type');
}

const sha = (b) => createHash('sha256').update(b).digest();
const u32 = (n) => { const b = Buffer.alloc(4); b.writeUInt32BE(n); return b; };

function makeAuthenticator(rpId = RP_ID) {
  const { privateKey, publicKey } = generateKeyPairSync('ec', { namedCurve: 'P-256' });
  const jwk = publicKey.export({ format: 'jwk' });
  const credId = Buffer.from(randomUUID().replace(/-/g, '') + randomUUID().replace(/-/g, ''), 'hex');
  const id = credId.toString('base64url');
  let counter = 0;
  const cose = cbor(new Map([[1, 2], [3, -7], [-1, 1],
    [-2, Buffer.from(jwk.x, 'base64url')], [-3, Buffer.from(jwk.y, 'base64url')]]));
  const clientData = (type, challenge, origin) =>
    Buffer.from(JSON.stringify({ type, challenge, origin, crossOrigin: false }));
  return {
    id,
    useCounter: true,
    create(options, origin = ORIGIN) {
      const cd = clientData('webauthn.create', options.challenge, origin);
      const lenB = Buffer.from([credId.length >> 8, credId.length & 255]);
      const authData = Buffer.concat([sha(Buffer.from(rpId)), Buffer.from([0x45]), u32(0),
        Buffer.alloc(16), lenB, credId, cose]);
      const att = cbor(new Map([['fmt', 'none'], ['attStmt', new Map()], ['authData', authData]]));
      return {
        id, rawId: id, type: 'public-key', clientExtensionResults: {},
        response: { clientDataJSON: cd.toString('base64url'), attestationObject: att.toString('base64url'), transports: ['internal'] },
      };
    },
    get(options, { origin = ORIGIN, flags = 0x05, count } = {}) {
      if (this.useCounter) counter++;
      const cd = clientData('webauthn.get', options.challenge, origin);
      const authData = Buffer.concat([sha(Buffer.from(rpId)), Buffer.from([flags]), u32(count ?? (this.useCounter ? counter : 0))]);
      const signature = sign('sha256', Buffer.concat([authData, sha(cd)]), privateKey);
      return {
        id, rawId: id, type: 'public-key', clientExtensionResults: {},
        response: {
          clientDataJSON: cd.toString('base64url'),
          authenticatorData: authData.toString('base64url'),
          signature: signature.toString('base64url'),
        },
      };
    },
  };
}

async function addPasskey(user, auth, name = 'Phone') {
  await rpc('svc_stepup_grant', { p_user: user.id, p_method: 'signin' }); // S14b: fresh check first
  const o = await call({ action: 'register-options' }, { jwt: `jwt-${user.id}` });
  assert.equal(o.status, 200, JSON.stringify(o.body));
  const r = await call({ action: 'register-verify', challengeId: o.body.challengeId, response: auth.create(o.body.options), name },
    { jwt: `jwt-${user.id}` });
  return r;
}

async function login(auth, opts = {}) {
  const o = await call({ action: 'login-options' }, opts);
  assert.equal(o.status, 200, JSON.stringify(o.body));
  return call({ action: 'login-verify', challengeId: o.body.challengeId, response: auth.get(o.body.options, opts) }, opts);
}

// ----------------------------------------------------------------- tests

test('CORS: only the configured origins may call', async () => {
  const bad = await call({ action: 'login-options' }, { origin: 'https://evil.example' });
  assert.equal(bad.status, 403);
  assert.equal(bad.cors, null);
  const pre = await handle(new Request('https://fn.local/', { method: 'OPTIONS', headers: { origin: ORIGIN } }), deps);
  assert.equal(pre.status, 204);
  assert.equal(pre.headers.get('access-control-allow-origin'), ORIGIN);
  const ok = await call({ action: 'login-options' });
  assert.equal(ok.cors, ORIGIN);
  assert.equal(ok.body.options.rpId, RP_ID, 'RP ID is the calling hostname');
});

test('add a passkey, then sign in with it (one tap) and get a session', async () => {
  const p = await partner();
  const phone = makeAuthenticator();
  const add = await addPasskey(p, phone, 'iPhone');
  assert.deepEqual(add, { status: 200, body: { ok: true }, cors: ORIGIN });
  const rows = (await lite.query('select name, user_id, transports from public.passkeys where credential_id = $1', [phone.id])).rows;
  assert.deepEqual(rows, [{ name: 'iPhone', user_id: p.id, transports: ['internal'] }]);
  const again = await call({ action: 'register-options' }, { jwt: `jwt-${p.id}` });
  assert.deepEqual(again.body.options.excludeCredentials.map((c) => c.id), [phone.id], 'no double registration');

  const r = await login(phone);
  assert.equal(r.status, 200, JSON.stringify(r.body));
  assert.equal(r.body.session.access_token, `session-for-${p.id}`);
  const used = (await lite.query('select counter, last_used_at from public.passkeys where credential_id = $1', [phone.id])).rows[0];
  assert.equal(Number(used.counter), 1);
  assert.ok(used.last_used_at);
});

test('registration needs a signed-in partner and a fresh challenge', async () => {
  const p = await partner();
  const phone = makeAuthenticator();
  assert.equal((await call({ action: 'register-options' })).status, 401);
  assert.equal((await call({ action: 'register-options' }, { jwt: 'jwt-unknown' })).status, 401);
  assert.equal((await call({ action: 'register-options' }, { jwt: `jwt-${p.id}` })).status, 403, 'S14b: fresh check first');
  await rpc('svc_stepup_grant', { p_user: p.id, p_method: 'signin' });
  const o = await call({ action: 'register-options' }, { jwt: `jwt-${p.id}` });
  const q = await partner();
  // Another account can't use this challenge.
  const stolen = await call({ action: 'register-verify', challengeId: o.body.challengeId, response: phone.create(o.body.options) },
    { jwt: `jwt-${q.id}` });
  assert.equal(stolen.status, 400);
  // ...and it's gone now (single use) even for the right account.
  const late = await call({ action: 'register-verify', challengeId: o.body.challengeId, response: phone.create(o.body.options) },
    { jwt: `jwt-${p.id}` });
  assert.equal(late.status, 400);
  // Wrong origin inside the signed client data.
  const o2 = await call({ action: 'register-options' }, { jwt: `jwt-${p.id}` });
  const wrong = await call({ action: 'register-verify', challengeId: o2.body.challengeId,
    response: phone.create(o2.body.options, 'https://evil.example') }, { jwt: `jwt-${p.id}` });
  assert.equal(wrong.status, 400);
  assert.equal((await lite.query('select count(*)::int as n from public.passkeys where user_id = $1', [p.id])).rows[0].n, 0);
});

test('sign-in fails safely: wrong origin, no user verification, unknown or removed passkey, replayed challenge', async () => {
  const p = await partner();
  const phone = makeAuthenticator();
  await addPasskey(p, phone);
  const ip = '198.51.100.1';
  const o = await call({ action: 'login-options' }, { ip });
  const wrongOrigin = await call({ action: 'login-verify', challengeId: o.body.challengeId,
    response: phone.get(o.body.options, { origin: 'https://evil.example' }) }, { ip });
  assert.equal(wrongOrigin.status, 401);
  const o2 = await call({ action: 'login-options' }, { ip });
  const noUv = await call({ action: 'login-verify', challengeId: o2.body.challengeId,
    response: phone.get(o2.body.options, { flags: 0x01 }) }, { ip });
  assert.equal(noUv.status, 401, 'Face ID / fingerprint is required, not just a tap');
  // Replaying a used challenge.
  const o3 = await call({ action: 'login-options' }, { ip });
  const resp = phone.get(o3.body.options);
  assert.equal((await call({ action: 'login-verify', challengeId: o3.body.challengeId, response: resp }, { ip })).status, 200);
  assert.equal((await call({ action: 'login-verify', challengeId: o3.body.challengeId, response: resp }, { ip })).status, 400);
  // Unknown passkey.
  const stranger = makeAuthenticator();
  assert.equal((await login(stranger, { ip })).status, 401);
  // Removed passkey stops working.
  await lite.query('delete from public.passkeys where credential_id = $1', [phone.id]);
  assert.equal((await login(phone, { ip })).status, 401);
});

test('a cloned authenticator (counter going back) is refused', async () => {
  const p = await partner();
  const key = makeAuthenticator();
  await addPasskey(p, key);
  assert.equal((await login(key, { ip: '198.51.100.2' })).status, 200);
  assert.equal((await login(key, { ip: '198.51.100.2' })).status, 200);
  const o = await call({ action: 'login-options' }, { ip: '198.51.100.2' });
  const r = await call({ action: 'login-verify', challengeId: o.body.challengeId,
    response: key.get(o.body.options, { count: 1 }) }, { ip: '198.51.100.2' });
  assert.equal(r.status, 401);
  // (@simplewebauthn refuses it first; svc_passkey_used is the second check.)
});

test('synced passkeys (counter always 0) keep working', async () => {
  const p = await partner();
  const synced = makeAuthenticator();
  synced.useCounter = false;
  await addPasskey(p, synced);
  for (let i = 0; i < 3; i++) assert.equal((await login(synced, { ip: '198.51.100.3' })).status, 200);
});

test('lockout: 5 bad tries lock a passkey for 15 min; 30 lock a network', async () => {
  const p = await partner();
  const key = makeAuthenticator();
  await addPasskey(p, key);
  const ip = '198.51.100.4';
  for (let i = 0; i < 5; i++) {
    const o = await call({ action: 'login-options' }, { ip });
    const r = await call({ action: 'login-verify', challengeId: o.body.challengeId,
      response: key.get(o.body.options, { origin: 'https://evil.example' }) }, { ip });
    assert.equal(r.status, 401);
  }
  const locked = await login(key, { ip });
  assert.equal(locked.status, 429);
  // The network lock: 30 failures from one IP.
  const ip2 = '198.51.100.5';
  for (let i = 0; i < 30; i++) {
    const stranger = makeAuthenticator();
    assert.equal((await login(stranger, { ip: ip2 })).status, 401);
  }
  assert.equal((await call({ action: 'login-options' }, { ip: ip2 })).status, 429);
});

test('recovery code: resets the password and signs in once; wrong codes lock', async () => {
  const p = await partner();
  const code = 'abcd-efgh-jkmn-pqrs-tuvw-xyz2';
  assert.equal(normaliseCode(code), 'ABCDEFGHJKMNPQRSTUVWXYZ2');
  await lite.exec('begin');
  await lite.query("select set_config('request.jwt.claims', $1, true)",
    [JSON.stringify({ sub: p.id, role: 'authenticated', is_anonymous: false })]);
  await lite.query('set local role authenticated');
  await lite.query('select public.set_recovery_code($1)', [await sha256Hex(normaliseCode(code))]);
  await lite.exec('commit');

  const ip = '198.51.100.6';
  const short = await call({ action: 'recover', email: p.email, code, password: 'short' }, { ip });
  assert.equal(short.status, 400);
  const bad = await call({ action: 'recover', email: p.email, code: 'AAAA-AAAA-AAAA-AAAA-AAAA-AAAA', password: 'a new long password' }, { ip });
  assert.equal(bad.status, 401);
  const good = await call({ action: 'recover', email: p.email.toUpperCase(), code: code.replace(/-/g, ' '), password: 'a new long password' }, { ip });
  assert.equal(good.status, 200, JSON.stringify(good.body));
  assert.equal(good.body.session.access_token, `session-for-${p.id}`);
  assert.equal(passwords.get(p.id), 'a new long password');
  const reuse = await call({ action: 'recover', email: p.email, code, password: 'another long password' }, { ip });
  assert.equal(reuse.status, 401, 'single use');
  for (let i = 0; i < 4; i++) await call({ action: 'recover', email: p.email, code, password: 'another long password' }, { ip });
  const locked = await call({ action: 'recover', email: p.email, code, password: 'another long password' }, { ip });
  assert.equal(locked.status, 429);
});

test('bad input never crashes the function', async () => {
  for (const body of [{}, { action: 'nope' }, { action: 'login-verify' }, { action: 'login-verify', response: { id: 'x' } },
    { action: 'login-verify', challengeId: 'not-a-uuid', response: { id: 'A'.repeat(20) } }, { action: 'recover' }]) {
    const r = await call(body, { ip: '198.51.100.9' });
    assert.ok([400, 401].includes(r.status), `${JSON.stringify(body)} -> ${r.status}`);
  }
  const r = await handle(new Request('https://fn.local/', { method: 'POST', headers: { origin: ORIGIN }, body: 'not json' }), deps);
  assert.equal(r.status, 400);
});

// ------------------------------------------------------------------ S14b

const stepupValid = async (u) => (await rpc('svc_stepup_valid', { p_user: u.id }));
// addPasskey opens a window; these tests start from a closed one.
const closeStepup = (u) => lite.query('delete from private.stepup_grants where user_id = $1', [u.id]);

async function stepup(user, auth, opts = {}) {
  const jwt = `jwt-${user.id}`;
  const o = await call({ action: 'stepup-options' }, { jwt, ...opts });
  if (o.status !== 200) return o;
  return call({ action: 'stepup-verify', challengeId: o.body.challengeId, response: auth.get(o.body.options, opts) }, { jwt, ...opts });
}

test('S14b step-up: only the account\'s own passkey opens the 5-minute window', async () => {
  const p = await partner();
  const q = await partner();
  const phone = makeAuthenticator();
  const other = makeAuthenticator();
  assert.equal((await call({ action: 'stepup-options' })).status, 401, 'signed in only');
  assert.equal((await call({ action: 'stepup-options' }, { jwt: `jwt-${p.id}` })).status, 409, 'no passkey yet');
  await addPasskey(p, phone);
  await addPasskey(q, other);
  await closeStepup(p);
  await closeStepup(q);
  const o = await call({ action: 'stepup-options' }, { jwt: `jwt-${p.id}` });
  assert.deepEqual(o.body.options.allowCredentials.map((c) => c.id), [phone.id]);
  // q's passkey can't answer p's check
  const wrong = await call({ action: 'stepup-verify', challengeId: o.body.challengeId, response: other.get(o.body.options) },
    { jwt: `jwt-${p.id}` });
  assert.equal(wrong.status, 401);
  assert.equal(await stepupValid(p), false);
  const ok = await stepup(p, phone);
  assert.equal(ok.status, 200, JSON.stringify(ok.body));
  assert.ok(new Date(ok.body.until) > Date.now());
  assert.equal(await stepupValid(p), true);
  assert.equal(await stepupValid(q), false);
  // no user verification -> refused
  const o2 = await call({ action: 'stepup-options' }, { jwt: `jwt-${q.id}` });
  const noUv = await call({ action: 'stepup-verify', challengeId: o2.body.challengeId,
    response: other.get(o2.body.options, { flags: 0x01 }) }, { jwt: `jwt-${q.id}` });
  assert.equal(noUv.status, 401);
});

test('S14b/S15b PIN: 4 digits, fresh check to set, verified server-side, 5 wrong tries delete it', async () => {
  const p = await partner();
  const phone = makeAuthenticator();
  await addPasskey(p, phone);
  await closeStepup(p);
  const jwt = `jwt-${p.id}`;
  assert.equal((await call({ action: 'pin-set', pin: '4829' }, { jwt })).status, 403, 'fresh check first');
  await stepup(p, phone);
  for (const bad of ['482', '48291', '482913', 'abcd', 4829, '1111', '1234', '9876', '0123', '7890']) {
    assert.equal((await call({ action: 'pin-set', pin: bad }, { jwt })).status, 400, `rejects ${bad}`);
  }
  assert.equal((await call({ action: 'pin-set', pin: '4829' }, { jwt })).status, 200);
  const stored = (await lite.query('select hash, iterations, digits from private.app_pins where user_id = $1', [p.id])).rows[0];
  assert.notEqual(stored.hash, '4829');
  assert.equal(stored.iterations, 300000);
  assert.equal(stored.digits, 4);

  const ip = '198.51.100.20';
  const ok = await call({ action: 'pin-verify', pin: '4829' }, { jwt, ip });
  assert.equal(ok.status, 200);
  assert.equal(ok.body.digits, 4);
  assert.equal((await call({ action: 'pin-verify', pin: '4829' })).status, 401, 'signed in only');
  assert.equal((await call({ action: 'pin-verify', pin: '482900' }, { jwt, ip })).status, 401, 'wrong length is a wrong PIN');
  for (let left = 3; left >= 1; left--) {
    const r = await call({ action: 'pin-verify', pin: '0001' }, { jwt, ip });
    assert.equal(r.status, 401);
    assert.match(r.body.error, new RegExp(`${left} tr`));
  }
  const last = await call({ action: 'pin-verify', pin: '0001' }, { jwt, ip });
  assert.equal(last.status, 423);
  assert.equal((await call({ action: 'pin-verify', pin: '4829' }, { jwt, ip })).status, 423, 'deleted: sign in again');
});

test('S15b old 6-digit PINs still unlock and can be swapped for 4 digits with the old PIN as proof', async () => {
  const p = await partner();
  const jwt = `jwt-${p.id}`;
  const ip = '198.51.100.21';
  // A PIN from before S15b (6 digits; the migration's default).
  const salt = new Uint8Array(16).fill(7);
  await lite.query('insert into private.app_pins (user_id, hash, salt, iterations) values ($1, $2, $3, 300000)',
    [p.id, await pinHash('482913', salt, 300000), b64url(salt)]);
  const v = await call({ action: 'pin-verify', pin: '482913' }, { jwt, ip });
  assert.equal(v.status, 200);
  assert.equal(v.body.digits, 6);
  assert.equal((await call({ action: 'pin-set', pin: '5837', old_pin: '000000' }, { jwt, ip })).status, 401, 'wrong old PIN');
  assert.equal((await call({ action: 'pin-set', pin: '5837' }, { jwt, ip })).status, 403, 'no proof: fresh check needed');
  assert.equal((await call({ action: 'pin-set', pin: '5837', old_pin: '482913' }, { jwt, ip })).status, 200);
  assert.equal((await call({ action: 'pin-verify', pin: '482913' }, { jwt, ip })).status, 401, 'the old one is gone');
  const r = await call({ action: 'pin-verify', pin: '5837' }, { jwt, ip });
  assert.equal(r.status, 200);
  assert.equal(r.body.digits, 4);
});

test('S14b delete my account: retype the email + a fresh check; data cascades', async () => {
  const p = await partner();
  const phone = makeAuthenticator();
  await addPasskey(p, phone);
  await closeStepup(p);
  const jwt = `jwt-${p.id}`;
  assert.equal((await call({ action: 'delete-account', email: p.email })).status, 401);
  assert.equal((await call({ action: 'delete-account', email: 'someone@else.invalid' }, { jwt })).status, 400);
  assert.equal((await call({ action: 'delete-account', email: p.email }, { jwt })).status, 403, 'fresh check first');
  await stepup(p, phone);
  const r = await call({ action: 'delete-account', email: ` ${p.email.toUpperCase()} ` }, { jwt });
  assert.equal(r.status, 200, JSON.stringify(r.body));
  assert.equal((await lite.query('select count(*)::int as n from auth.users where id = $1', [p.id])).rows[0].n, 0);
  assert.equal((await lite.query('select count(*)::int as n from public.passkeys where user_id = $1', [p.id])).rows[0].n, 0);
});
