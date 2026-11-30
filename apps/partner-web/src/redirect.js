// When the site moves (config/site.json previous_site_urls), the old
// address keeps serving the same files for a while and sends visitors on.
import { SITE } from './site.gen.js';

export function redirectIfOldAddress(loc = globalThis.location) {
  if (!loc || !SITE.previousOrigins.includes(loc.origin)) return false;
  loc.replace(SITE.siteUrl + loc.pathname + loc.search + loc.hash);
  return true;
}
