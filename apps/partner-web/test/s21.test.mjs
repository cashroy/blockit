// S21: "Needs updating" on the dashboard.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { parseVersion, isNewer, newestByPlatform, needsUpdate, loadVersions } from '../src/versions.js';

const rel = (tag, prerelease = false, extra = {}) => ({ tag_name: tag, draft: false, prerelease, html_url: `https://github.com/cashroy/blockit/releases/tag/${tag}`, ...extra });
// The real list on 2026-12-16, plus a few to make it harder.
const LIST = [rel('v0.1.9'), rel('v0.1.8-chromebook', true), rel('v0.2.0-mac-test', true), rel('v0.1.7'), rel('models-1', true),
  rel('v0.1.10', true), rel('v0.9.0', false, { draft: true }), rel('v0.5.0', false, { html_url: 'https://evil.example/r' })];

test('version compare', () => {
  assert.deepEqual(parseVersion('v1.2.3'), [1, 2, 3]);
  for (const bad of ['', '1.2', '1.2.3.4', 'v1.2.x', '0.2.0-mac-test', null]) assert.equal(parseVersion(bad), null, String(bad));
  assert.ok(isNewer('0.1.10', '0.1.9'));
  assert.ok(isNewer('0.2.0', '0.1.99'));
  assert.ok(isNewer('1.0.0', '0.99.99'));
  assert.ok(!isNewer('0.1.9', '0.1.9'));
  assert.ok(!isNewer('0.1.8', '0.1.9'));
  assert.ok(!isNewer('0.1.10', 'garbage'));
});

test('newest per platform', () => {
  const v = newestByPlatform(LIST);
  assert.deepEqual(v.windows, { version: '0.1.9', url: 'https://github.com/cashroy/blockit/releases/tag/v0.1.9' });
  assert.equal(v.chromeos.version, '0.1.8');
  assert.equal(v.macos, null, 'Mac test packs do not count');
  assert.deepEqual(newestByPlatform(null), { windows: null, chromeos: null, macos: null });
});

test('needsUpdate', () => {
  const v = newestByPlatform(LIST);
  assert.equal(needsUpdate({ platform: 'windows', app_version: '0.1.9' }, v), null);
  const u = needsUpdate({ platform: 'windows', app_version: '0.1.7' }, v);
  assert.equal(u.version, '0.1.9');
  assert.match(u.steps, /Update/);
  assert.match(needsUpdate({ platform: 'chromeos', app_version: '0.1.7' }, v).steps, /blockit-chromebook-0\.1\.8\.zip/);
  assert.equal(needsUpdate({ platform: 'chromeos', app_version: '0.1.8' }, v), null);
  assert.equal(needsUpdate({ platform: 'macos', app_version: '0.0.1' }, v), null);
  assert.equal(needsUpdate({ platform: 'windows', app_version: null }, v), null);
  assert.equal(needsUpdate({ platform: 'windows', app_version: '0.1.7' }, null), null);
  // A newer build than the newest release (a dev build) is fine.
  assert.equal(needsUpdate({ platform: 'windows', app_version: '0.2.0' }, v), null);
});

test('loadVersions is quiet when the file is missing', async () => {
  assert.equal(await loadVersions(async () => ({ ok: false })), null);
  assert.equal(await loadVersions(async () => { throw new Error('offline'); }), null);
  assert.deepEqual(await loadVersions(async () => ({ ok: true, json: async () => ({ windows: null }) })), { windows: null });
});
