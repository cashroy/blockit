import { test } from 'node:test';
import assert from 'node:assert/strict';
import { detectPlatform } from '../src/platform.js';

const nav = (userAgent, platform = '', maxTouchPoints = 0) => ({ userAgent, platform, maxTouchPoints });

test('detectPlatform picks the right download for common devices', () => {
  assert.equal(detectPlatform(nav('Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/131.0', 'Win32')), 'windows');
  assert.equal(detectPlatform(nav('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) Safari/605.1.15', 'MacIntel')), 'mac');
  assert.equal(detectPlatform(nav('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) Safari/605.1.15', 'MacIntel', 5)), 'iphone'); // iPad
  assert.equal(detectPlatform(nav('Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)', 'iPhone', 5)), 'iphone');
  assert.equal(detectPlatform(nav('Mozilla/5.0 (Linux; Android 15; Pixel 9) Chrome/131.0 Mobile', 'Linux armv8l', 5)), 'android');
  assert.equal(detectPlatform(nav('Mozilla/5.0 (X11; CrOS x86_64 16002.44.0) Chrome/131.0', 'Linux x86_64')), 'chromebook');
  assert.equal(detectPlatform(undefined), 'windows');
});
