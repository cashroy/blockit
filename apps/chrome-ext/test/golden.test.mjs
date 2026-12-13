// The WASM build must answer exactly like the native Rust (tests/golden.json
// is written by `cargo test` in wasm/ with BLESS=1).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { Engine } from '../src/engine.js';

const here = new URL('.', import.meta.url);
const wasm = readFileSync(new URL('../wasm/target/wasm32-unknown-unknown/release/blockit_ext_wasm.wasm', here));
const golden = JSON.parse(readFileSync(new URL('../wasm/tests/golden.json', here), 'utf8'));

// f32 values round-trip through f64 JSON the same way in both builds, but
// allow the last bit anyway.
function close(a, b, path) {
  if (typeof a === 'number' && typeof b === 'number') {
    assert.ok(a === b || Math.abs(a - b) <= 1e-6 * Math.max(1, Math.abs(b)), `${path}: ${a} != ${b}`);
  } else if (Array.isArray(b)) {
    assert.equal(a.length, b.length, `${path}: length`);
    b.forEach((v, i) => close(a[i], v, `${path}[${i}]`));
  } else if (b && typeof b === 'object') {
    assert.deepEqual(Object.keys(a).sort(), Object.keys(b).sort(), `${path}: keys`);
    for (const k of Object.keys(b)) close(a[k], b[k], `${path}.${k}`);
  } else {
    assert.equal(a, b, path);
  }
}

test('wasm answers match the native golden answers', async () => {
  const e = await Engine.load(wasm);
  for (const [i, { req, res }] of golden.entries()) close(e.call(req), res, `#${i} ${req.op}`);
  assert.ok(golden.length > 150);
});

test('frames and tensors through memory', async () => {
  const e = await Engine.load(wasm);
  const w = 64, h = 48;
  const rgba = new Uint8ClampedArray(w * h * 4).fill(200);
  e.setFrame(rgba, w, h);
  const p = e.call({ op: 'prep', crop: [0, 0, w, h], kind: 'classifier' });
  assert.equal(p.ok, true);
  const t = e.tensor(p.len);
  assert.equal(t.length, 3 * 224 * 224);
  assert.ok(Math.abs(t[0] - 200 / 255) < 1e-3);
});

test('password hash round trip and command signatures in wasm', async () => {
  const e = await Engine.load(wasm);
  const { hash } = e.call({ op: 'hash_password', password: 'a long pass phrase' });
  assert.match(hash, /^\$argon2id\$/);
  assert.equal(e.call({ op: 'verify_password', password: 'a long pass phrase', hash }).ok, true);
  assert.equal(e.call({ op: 'verify_password', password: 'nope', hash }).ok, false);
  assert.ok(e.call({ op: 'quotes' }).quotes.length > 20);
});
