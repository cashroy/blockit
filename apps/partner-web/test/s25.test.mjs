// S25: unblock requests on the dashboard: only the ones still worth
// answering, and plain words when one closed meanwhile.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { openRequests, REQUEST_MAX_AGE_MS } from '../src/events.js';
import { friendly } from '../src/ui.js';

const here = path.dirname(fileURLToPath(import.meta.url));
const src = (f) => readFileSync(path.join(here, '..', 'src', f), 'utf8');

test('open requests: pending, under a day old, newest first', () => {
  const now = Date.parse('2026-12-17T12:00:00Z');
  const at = (h) => new Date(now - h * 3600e3).toISOString();
  const reqs = [
    { id: 'old', status: 'pending', created_at: at(25) },
    { id: 'a', status: 'pending', created_at: at(2) },
    { id: 'gone', status: 'withdrawn', created_at: at(1) },
    { id: 'yes', status: 'approved', created_at: at(1) },
    { id: 'no', status: 'denied', created_at: at(1) },
    { id: 'b', status: 'pending', created_at: at(0.1) },
  ];
  assert.deepEqual(openRequests(reqs, now).map((r) => r.id), ['b', 'a']);
  assert.equal(REQUEST_MAX_AGE_MS, 24 * 3600e3);
  assert.deepEqual(openRequests([], now), []);
});

test('closed requests get plain words', () => {
  assert.match(friendly(new Error('withdrawn: the block screen it came from is gone')), /closed/);
  assert.match(friendly(new Error('already decided')), /already answered/);
});

test('the requests card uses openRequests and drops a closed request', () => {
  const app = src('app.js');
  assert.match(app, /const pending = openRequests\(reqs\);/);
  assert.match(app, /withdrawn\|already decided/);
  // The table is watched, so a withdrawal clears the card without a reload.
  assert.match(app, /'unblock_requests'/);
});
