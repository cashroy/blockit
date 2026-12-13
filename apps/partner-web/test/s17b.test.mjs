// S17b: app-like navigation (tabs, depth, slide direction) and the PWA files.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { routeInfo, navDirection, pushVisit, pullDistance, PULL_TRIGGER } from '../src/shell.js';

const here = path.dirname(fileURLToPath(import.meta.url));

test('screens map to tabs and depths', () => {
  assert.deepEqual(routeInfo(''), { path: '', tab: 'people', depth: 0, tabs: true });
  assert.equal(routeInfo('#/').tab, 'people');
  assert.equal(routeInfo('#/p/abc').depth, 1);
  assert.equal(routeInfo('#/d/abc').depth, 2);
  assert.equal(routeInfo('#/pair').tab, 'add');
  assert.equal(routeInfo('#/pair/ABCD-EFGH').tab, 'add');
  assert.equal(routeInfo('#/account').tab, 'account');
  assert.equal(routeInfo('#/lock-setup').depth, 1);
  // First-run steps have no tab bar.
  for (const h of ['#/role', '#/recovery-code/new', '#/signin', '#/signup']) assert.equal(routeInfo(h).tabs, false, h);
});

test('slide direction follows the visit stack', () => {
  const s = ['#/'];
  let d = navDirection(s, '#/', '#/p/1');
  assert.equal(d, 'forward');
  pushVisit(s, '#/p/1', d);
  d = navDirection(s, '#/p/1', '#/d/9');
  assert.equal(d, 'forward');
  pushVisit(s, '#/d/9', d);
  d = navDirection(s, '#/d/9', '#/p/1');
  assert.equal(d, 'back');
  pushVisit(s, '#/p/1', d);
  assert.deepEqual(s, ['#/', '#/p/1']);
  assert.equal(navDirection(s, '#/p/1', '#/account'), 'tab');
  assert.equal(navDirection(s, '#/', '#/pair'), 'tab');
  assert.equal(navDirection([], null, '#/'), 'tab');
  // A deep link straight to a device, then "back" to People.
  assert.equal(navDirection(['#/d/9'], '#/d/9', '#/'), 'back');
});

test('pull to refresh resists and needs a real pull', () => {
  assert.equal(pullDistance(-20), 0);
  assert.ok(pullDistance(60) < PULL_TRIGGER);
  assert.ok(pullDistance(160) >= PULL_TRIGGER);
  assert.equal(pullDistance(1000), 110);
});

test('manifest installs as a standalone portrait app', () => {
  const m = JSON.parse(readFileSync(path.join(here, '..', 'public', 'manifest.webmanifest'), 'utf8'));
  assert.equal(m.id, '/app/');
  assert.equal(m.start_url, '/app/');
  assert.equal(m.display, 'standalone');
  assert.equal(m.background_color, '#ffffff');
  assert.ok(m.icons.some((i) => i.purpose === 'maskable'));
  assert.ok(m.shortcuts.every((s) => s.url.startsWith('/app/')));
  const html = readFileSync(path.join(here, '..', 'public', 'app', 'index.html'), 'utf8');
  assert.match(html, /viewport-fit=cover/);
  assert.match(html, /apple-mobile-web-app-status-bar-style/);
  assert.match(html, /STARTUP-IMAGES/);
});
