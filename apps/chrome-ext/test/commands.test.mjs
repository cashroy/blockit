// S26: partner commands on the Chromebook, through cloud.js with a fake
// server: signed like the partner app (Ed25519 over the S14b message),
// checked by the PC's Rust code in wasm, then applied.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { webcrypto as crypto } from 'node:crypto';
import { Engine } from '../src/engine.js';
import { commandMessage } from '../../partner-web/src/sign.js';

const here = new URL('.', import.meta.url);
const wasm = readFileSync(new URL('../wasm/target/wasm32-unknown-unknown/release/blockit_ext_wasm.wasm', here));

// chrome.storage.local in memory.
const store = {};
globalThis.chrome = {
  storage: {
    local: {
      get: async (k) => (k in store ? { [k]: structuredClone(store[k]) } : {}),
      set: async (o) => Object.assign(store, structuredClone(o)),
      remove: async (k) => delete store[k],
    },
  },
};

const DEVICE = '11111111-1111-4111-8111-111111111111';
const PARTNER = '22222222-2222-4222-8222-222222222222';
const b64 = (b) => Buffer.from(b).toString('base64');

// The fake server: what the device asks for and what it is told.
const calls = [];
let pending = [];
let keys = {};
globalThis.fetch = async (url, init) => {
  const path = url.replace(/^https:\/\/[^/]+/, '');
  const body = init.body ? JSON.parse(init.body) : null;
  calls.push({ path, body });
  const json = (v) => ({ ok: true, status: 200, text: async () => JSON.stringify(v) });
  if (path.startsWith('/auth/v1/')) return json({ access_token: 't', refresh_token: 'r', expires_in: 3600 });
  if (path === '/rest/v1/rpc/device_checkin') return json({ partners: [{ display_name: 'P', role: 'parent' }], pending: pending.length });
  if (path === '/rest/v1/rpc/device_pending_commands') return json({ now_ms: Date.now(), commands: pending, keys });
  if (path === '/rest/v1/unblock_requests?select=id') return json([{ id: '33333333-3333-4333-8333-333333333333' }]);
  return json(null);
};

const cloud = await import('../src/cloud.js');
const engine = await Engine.load(wasm);
const answers = [];
let open = [];
cloud.init({
  engine: async () => engine,
  version: '0.0.0',
  answer: async (...a) => answers.push(a),
  waiting: async () => open,
});

const pair = await crypto.subtle.generateKey({ name: 'Ed25519' }, false, ['sign', 'verify']);
keys = { [PARTNER]: [b64(await crypto.subtle.exportKey('raw', pair.publicKey))] };

let seq = 0;
async function cmd(kind, payload, { badSig = false } = {}) {
  const nonce = crypto.randomUUID();
  const expires = Date.now() + 600_000;
  const sig = await crypto.subtle.sign({ name: 'Ed25519' }, pair.privateKey, new TextEncoder().encode(commandMessage(DEVICE, nonce, kind, payload, expires)));
  const s = new Uint8Array(sig);
  if (badSig) s[0] ^= 1;
  return { id: crypto.randomUUID(), seq: ++seq, kind, payload, issued_by: PARTNER, expires_at_ms: expires, signature: b64(s), nonce };
}

const acks = () => calls.filter((c) => c.path === '/rest/v1/rpc/ack_command').map((c) => [c.body.p_status, c.body.p_result]);

async function run(list) {
  pending = list;
  calls.length = 0;
  await cloud.tick(true);
  pending = [];
  return acks();
}

test('online device', async () => {
  store.cloud = { on: true, device_id: DEVICE, refresh_token: 'r', access_token: 't', expires_at: Date.now() + 3_600_000, last_seq: 0, used: [] };
  await cloud.tick(true);
  assert.equal((await cloud.view()).partners.length, 1);
});

test('reset_password sets the partner\'s temporary password', async () => {
  const { hash } = engine.call({ op: 'hash_password', password: 'temp-1234' });
  const r = await run([await cmd('reset_password', { hash, expires_at_ms: Date.now() + 86_400_000 })]);
  assert.deepEqual(r, [['applied', 'ok']]);
  assert.equal(engine.call({ op: 'verify_password', password: 'temp-1234', hash: store.settings.password_hash }).ok, true);
  assert.ok(store.queue.some((e) => e.kind === 'password_reset'));
});

test('uninstall_token is kept with its expiry', async () => {
  const { hash } = engine.call({ op: 'hash_password', password: 'TOKEN-ABCD' });
  const exp = Date.now() + 86_400_000;
  const r = await run([await cmd('uninstall_token', { hash, expires_at_ms: exp })]);
  assert.deepEqual(r, [['applied', 'ok']]);
  assert.deepEqual(store.uninstall_token, { hash, expires_at_ms: exp });
});

test('approve and deny reach the card that asked', async () => {
  const id = '33333333-3333-4333-8333-333333333333';
  const r = await run([await cmd('approve_unblock', { request_id: id, minutes: 30 }), await cmd('deny_unblock', { request_id: id, minutes: 30 })]);
  assert.deepEqual(r, [['applied', 'ok'], ['applied', 'ok']]);
  assert.deepEqual(answers, [[id, true, 30], [id, false, 0]]);
});

test('a bad signature or a replay changes nothing', async () => {
  const before = store.settings.password_hash;
  const { hash } = engine.call({ op: 'hash_password', password: 'evil' });
  const r = await run([await cmd('reset_password', { hash, expires_at_ms: Date.now() + 86_400_000 }, { badSig: true })]);
  assert.equal(r[0][0], 'rejected');
  assert.equal(store.settings.password_hash, before);
  const again = await run([{ ...(await cmd('resume', {})), seq: 1 }]);
  assert.deepEqual(again, [['applied', 'already applied']]);
});

test('ask sends app, host and category only; withdraws when the card goes', async () => {
  calls.length = 0;
  const id = await cloud.ask({ category: 'explicit_image', domain: 'tube.example' });
  const row = calls.find((c) => c.path === '/rest/v1/unblock_requests?select=id').body;
  assert.deepEqual(row, { device_id: DEVICE, app_name: 'Chrome', domain: 'tube.example', category: 'explicit_image' });
  assert.ok(store.cloud.asking_until > Date.now(), 'checks in often while a request waits');
  // A path is never sent as a host.
  calls.length = 0;
  await cloud.ask({ category: 'explicit_text', domain: 'x.example/secret' });
  assert.equal(calls.find((c) => c.path.startsWith('/rest/v1/unblock_requests')).body.domain, null);
  // The card is still there: nothing withdrawn. Then it goes.
  open = [id];
  calls.length = 0;
  await cloud.tick(true);
  const w1 = calls.find((c) => c.path === '/rest/v1/rpc/device_withdraw_unblocks');
  assert.deepEqual(w1?.body, { p_keep: [id] }, 'the second request (no card) is withdrawn');
  open = [];
  calls.length = 0;
  await cloud.tick(true);
  assert.deepEqual(calls.find((c) => c.path === '/rest/v1/rpc/device_withdraw_unblocks')?.body, { p_keep: [] });
  calls.length = 0;
  await cloud.tick(true);
  assert.equal(calls.filter((c) => c.path === '/rest/v1/rpc/device_withdraw_unblocks').length, 0, 'once only');
});
