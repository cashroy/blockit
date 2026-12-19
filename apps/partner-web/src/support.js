// /support page. The button's address is in the HTML (works without JS);
// this keeps it in step with BMC_URL (src/support-config.js) and hides the
// box if the address ever stops being a Buy Me a Coffee page. No payment
// code and no third-party script: the button is a plain link.
import './track.js'; // visit + download counts (owner-only /stats)
import './star.js'; // star count + after-download note
import { redirectIfOldAddress } from './redirect.js';
import { BMC_URL } from './support-config.js';

redirectIfOldAddress();

// Only a Buy Me a Coffee page address counts.
export function coffeeUrl(url) {
  try {
    const u = new URL(String(url ?? ''));
    if (u.protocol !== 'https:' || !/^(www\.)?buymeacoffee\.com$/.test(u.hostname)) return null;
    if (!/^\/[A-Za-z0-9_-]+\/?$/.test(u.pathname)) return null;
    return u.href;
  } catch {
    return null;
  }
}

const box = typeof document !== 'undefined' && document.getElementById('coffee');
const link = box && document.getElementById('coffee-link');
if (box && link) {
  const url = coffeeUrl(BMC_URL);
  if (url) link.href = url;
  else box.hidden = true;
}
