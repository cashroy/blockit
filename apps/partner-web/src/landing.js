// Landing page script: the old-address redirect, and the Download button
// names this device ("Download for Mac").
import { redirectIfOldAddress } from './redirect.js';
import { LABELS, detectPlatform } from './platform.js';

redirectIfOldAddress();

const btn = document.getElementById('download-btn');
if (btn) {
  const p = detectPlatform();
  btn.textContent = `Download for ${LABELS[p]}`;
  btn.href = `/download#${p}`;
}
