// /support page: shows the "Buy me a coffee" button once BMC_URL is set
// (src/support-config.js). The address is set here, not in the HTML, so the
// page never links anywhere until the owner has a real page. No payment code:
// the button is a plain link to Buy Me a Coffee.
import { redirectIfOldAddress } from './redirect.js';
import { BMC_URL } from './support-config.js';

redirectIfOldAddress();

// Only a Buy Me a Coffee page address counts; anything else keeps it hidden.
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
const url = coffeeUrl(BMC_URL);
if (box && link && url) {
  link.href = url;
  box.hidden = false;
  document.getElementById('coffee-none')?.setAttribute('hidden', '');
}
