// S14b: command signing (same bytes the PC checks), app lock timing, PIN rules.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { canonicalJson, commandMessage, signWith, ed25519Supported } from '../src/sign.js';
import { createLockTimer, lockPrefs, setLockPrefs, weakPin, isPin, LOCK_AFTER_MS } from '../src/lock.js';
import { weakPin as serverWeakPin } from '../../../supabase/functions/auth-extra/handler.ts';
import { SENSITIVE, opIsSensitive } from '../src/api.js';
import { memoryStorage } from '../src/queue.js';

test('canonical JSON sorts keys at every level (like keys.rs)', () => {
  assert.equal(canonicalJson({ request_id: 'x', minutes: 5, z: { b: [1, { d: '\n"', c: null }], a: true } }),
    '{"minutes":5,"request_id":"x","z":{"a":true,"b":[1,{"c":null,"d":"\\n\\""}]}}');
});

test('signature vector shared with crates/blockit-cloud keys.rs', async () => {
  assert.ok(await ed25519Supported());
  const seed = Buffer.alloc(32, 0x2a);
  const pkcs8 = Buffer.concat([Buffer.from('302e020100300506032b657004220420', 'hex'), seed]);
  const key = await crypto.subtle.importKey('pkcs8', pkcs8, { name: 'Ed25519' }, false, ['sign']);
  const msg = commandMessage('11111111-1111-1111-1111-111111111111', '22222222-2222-2222-2222-222222222222', 'pause', { minutes: 30 }, 1800000000000);
  assert.equal(msg, 'blockit-command-v2\n11111111-1111-1111-1111-111111111111\n22222222-2222-2222-2222-222222222222\npause\n{"minutes":30}\n1800000000000');
  assert.equal(await signWith(key, msg),
    'wjg3OdzRzBkRuL/oVNhkQ9ncsk0t5r9Nc9QxpDjkiLl9yb+nouhOpwVgoouGsv6eb4TcUik+K2G5Ij9KZvnmBg==');
});

test('app lock: locks after 5 min in the background, not before', () => {
  let t = 0;
  const timer = createLockTimer(() => t);
  timer.hidden();
  t = LOCK_AFTER_MS - 1;
  assert.equal(timer.visible(), false);
  timer.hidden();
  t += LOCK_AFTER_MS;
  timer.hidden(); // a second hidden event doesn't restart the clock
  assert.equal(timer.visible(), true);
  assert.equal(timer.visible(), false, 'no hide, no lock');
});

test('lock prefs are per account', () => {
  const st = memoryStorage();
  assert.deepEqual(lockPrefs(st, 'a'), { on: false, asked: false });
  setLockPrefs(st, 'a', { on: true });
  assert.deepEqual(lockPrefs(st, 'a'), { on: true, asked: true });
  assert.deepEqual(lockPrefs(st, 'b'), { on: false, asked: false });
});

test('PIN rules match the server (S15b: 4 digits)', () => {
  for (const p of ['0000', '1111', '1234', '2345', '9876', '6543', '0123', '7890', '4829', '1902', '482913', '123456']) {
    assert.equal(weakPin(p), serverWeakPin(p), p);
  }
  assert.equal(weakPin('4829'), false);
  assert.equal(weakPin('1234'), true);
  assert.equal(weakPin('7777'), true);
  assert.ok(isPin('0123') && !isPin('012345') && !isPin('123') && !isPin('12a4'));
});

test('S15b unlock methods are cached per account and checked', async () => {
  const { cachedMethods, cacheMethods } = await import('../src/lock.js');
  const st = memoryStorage();
  assert.equal(cachedMethods(st, 'a'), null);
  cacheMethods(st, 'a', { pin: 6, passkeys: 2 });
  assert.deepEqual(cachedMethods(st, 'a'), { pin: 6, passkeys: 2 });
  cacheMethods(st, 'a', { pin: 5, passkeys: 0 });
  assert.deepEqual(cachedMethods(st, 'a'), { pin: 0, passkeys: 0 });
  assert.equal(cachedMethods(st, 'b'), null);
  st.setItem('blockit.unlock.c', '{"pin":"x"}');
  assert.equal(cachedMethods(st, 'c'), null);
});

test('loosening commands are sensitive (match private.command_is_sensitive)', () => {
  assert.deepEqual([...SENSITIVE].sort(), ['add_allow', 'approve_unblock', 'approve_update', 'pause', 'reset_password', 'set_allow_youtube', 'set_strictness', 'uninstall_token']);
  assert.equal(opIsSensitive({ t: 'cmd', kind: 'resume' }), false);
  assert.equal(opIsSensitive({ t: 'decide', approve: false }), false);
  assert.equal(opIsSensitive({ t: 'decide', approve: true }), true);
  assert.equal(opIsSensitive({ t: 'quote_add' }), false);
});
