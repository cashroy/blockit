// Home and privacy page script: the old-address redirect, and the hero's
// Download button names this device ("Download for Mac").
import './track.js'; // visit + download counts (owner-only /stats)
import './star.js'; // star count + after-download note
import { redirectIfOldAddress } from './redirect.js';
import { LABELS, detectPlatform } from './platform.js';

redirectIfOldAddress();

const btn = document.getElementById('download-btn');
const label = document.getElementById('download-label');
if (btn && label) {
  const p = detectPlatform();
  label.textContent = p === 'windows' || p === 'chromebook' ? `Download for ${LABELS[p]}` : `Get started on ${LABELS[p]}`;
  btn.href = p === 'iphone' || p === 'android' ? `/download/${p}` : `/download#${p}`;
}
