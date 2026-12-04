import test from 'node:test';
import assert from 'node:assert/strict';
import { pinLocal, LOCAL_TRIES } from '../src/pinlocal.js';

const memStore = () => {
  const m = new Map();
  return { m, get: async (k) => m.get(k), set: async (k, v) => { m.set(k, structuredClone(v)); }, del: async (k) => { m.delete(k); }, clear: async () => m.clear() };
};

test('S15b local PIN: ok, wrong with tries left, wiped after 5, per user', async () => {
  const store = memStore();
  const p = pinLocal(store, { iterations: 1000 });
  assert.deepEqual(await p.check('u1', '1357'), { result: 'none' });
  await p.save('u1', '1357');
  const rec = store.m.get('u1');
  assert.ok(!JSON.stringify(rec).includes('1357'), 'the PIN itself is never stored');
  assert.equal(rec.digits, 4);
  assert.deepEqual(await p.check('u1', '1357'), { result: 'ok' });
  assert.deepEqual(await p.check('u2', '1357'), { result: 'none' });
  assert.deepEqual(await p.check('u1', '0000'), { result: 'wrong', left: LOCAL_TRIES - 1 });
  assert.deepEqual(await p.check('u1', '135'), { result: 'wrong', left: LOCAL_TRIES - 2 });
  assert.deepEqual(await p.check('u1', '1357'), { result: 'ok' }, 'a right PIN resets the count');
  assert.equal(store.m.get('u1').tries, 0);
  for (let i = 1; i < LOCAL_TRIES; i++) assert.equal((await p.check('u1', '2468')).result, 'wrong');
  assert.deepEqual(await p.check('u1', '2468'), { result: 'locked' });
  assert.equal(store.m.has('u1'), false, 'wiped');
  assert.deepEqual(await p.check('u1', '1357'), { result: 'none' }, 'even the right PIN needs the server now');
});

test('S15b local PIN: two saves get different salts; wipe and wipeAll', async () => {
  const store = memStore();
  const p = pinLocal(store, { iterations: 1000 });
  await p.save('a', '1357');
  await p.save('b', '1357');
  assert.notEqual(store.m.get('a').hash, store.m.get('b').hash);
  await p.wipe('a');
  assert.equal(await p.has('a'), false);
  assert.equal(await p.has('b'), true);
  await p.wipeAll();
  assert.equal(await p.has('b'), false);
});
