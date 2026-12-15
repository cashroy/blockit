// S21: the Chromebook "newer release" check.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { parseVersion, isNewer, newestChromebook, checkChromebook } from '../src/update.js';

const rel = (tag, extra = {}) => ({ tag_name: tag, draft: false, prerelease: true, html_url: `https://github.com/cashroy/blockit/releases/tag/${tag}`, ...extra });

test('versions', () => {
  assert.deepEqual(parseVersion('v0.1.8'), [0, 1, 8]);
  assert.equal(parseVersion('0.1'), null);
  assert.equal(parseVersion('0.1.8-chromebook'), null);
  assert.ok(isNewer('0.1.10', '0.1.9'));
  assert.ok(isNewer('1.0.0', '0.9.99'));
  assert.ok(!isNewer('0.1.8', '0.1.8'));
  assert.ok(!isNewer('0.1.7', '0.1.8'));
  assert.ok(!isNewer('junk', '0.1.8'));
});

test('newest chromebook release only', () => {
  const list = [rel('v0.1.9'), rel('v0.1.8-chromebook'), rel('v0.2.0-mac-test'), rel('v0.1.10-chromebook'), rel('v0.1.9-chromebook')];
  assert.deepEqual(newestChromebook(list), { version: '0.1.10', url: list[3].html_url });
  assert.equal(newestChromebook([rel('v0.3.0-chromebook', { draft: true })]), null);
  assert.equal(newestChromebook([rel('v0.3.0-chromebook', { html_url: 'https://evil.example/x' })]), null);
  assert.equal(newestChromebook(null), null);
});

test('check compares with this build', async () => {
  const fake = (body, ok = true) => async () => ({ ok, status: ok ? 200 : 403, json: async () => body });
  assert.equal((await checkChromebook('0.1.8', fake([rel('v0.1.9-chromebook')])))?.version, '0.1.9');
  assert.equal(await checkChromebook('0.1.9', fake([rel('v0.1.9-chromebook')])), null);
  await assert.rejects(checkChromebook('0.1.8', fake([], false)));
});

test('live GitHub answer parses', { skip: !process.env.LIVE }, async () => {
  const r = await checkChromebook('0.0.1');
  assert.match(r.version, /^\d+\.\d+\.\d+$/);
});
