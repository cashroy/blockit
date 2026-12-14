// /download page: shows the section for this device, with pills to switch.
// Without JavaScript every section shows, one under the other.
import { redirectIfOldAddress } from './redirect.js';
import { PLATFORMS, LABELS, detectPlatform } from './platform.js';

redirectIfOldAddress();

function pick(platform, push) {
  for (const p of PLATFORMS) {
    const on = p === platform;
    const sec = document.getElementById(`dl-${p}`);
    if (sec) sec.hidden = !on;
    const pill = document.querySelector(`.pill[data-for="${p}"]`);
    if (pill) pill.setAttribute('aria-pressed', String(on));
  }
  const here = document.getElementById('here');
  if (here) here.textContent = LABELS[platform];
  if (push) history.replaceState(null, '', `#${platform}`);
}

const fromHash = location.hash.slice(1);
const start = PLATFORMS.includes(fromHash) ? fromHash : detectPlatform();
document.getElementById('picker').hidden = false;
for (const p of PLATFORMS) {
  document.querySelector(`.pill[data-for="${p}"]`)?.addEventListener('click', () => pick(p, true));
}
pick(start, false);
