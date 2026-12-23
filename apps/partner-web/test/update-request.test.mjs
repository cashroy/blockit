import { test } from 'node:test';
import assert from 'node:assert/strict';
import { describe, updateRequest } from '../src/events.js';
import { isNewer } from '../src/versions.js';

test('an update request shows only while it is recent and still newer', () => {
  const now = Date.parse('2026-12-24T12:00:00Z');
  const e = (at, detail = '1.2.0') => [{ kind: 'update_requested', detail, occurred_at: at }];
  const d = { app_version: '1.1.0' };
  assert.equal(updateRequest(d, e('2026-12-24T11:59:00Z'), isNewer, now), '1.2.0');
  assert.equal(updateRequest({ app_version: '1.2.0' }, e('2026-12-24T11:59:00Z'), isNewer, now), null);
  assert.equal(updateRequest(d, e('2026-12-22T11:59:00Z'), isNewer, now), null);
  assert.equal(updateRequest(d, [], isNewer, now), null);
  assert.equal(describe(e('x')[0]).text, 'Asked to update block it. to 1.2.0');
});
