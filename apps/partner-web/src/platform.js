// Which download fits this device. Used by the home page's Download button
// and the /download page. Reads only the browser's own platform hints; nothing
// is stored or sent.

export const PLATFORMS = ['windows', 'mac', 'chromebook', 'iphone', 'android'];

export const LABELS = {
  windows: 'Windows',
  mac: 'Mac',
  chromebook: 'Chromebook',
  iphone: 'iPhone and iPad',
  android: 'Android',
};

export function detectPlatform(nav = globalThis.navigator) {
  if (!nav) return 'windows';
  const ua = nav.userAgent || '';
  const hint = (nav.userAgentData && nav.userAgentData.platform) || nav.platform || '';
  if (/CrOS/.test(ua) || /Chrome OS|ChromeOS/i.test(hint)) return 'chromebook';
  if (/Android/i.test(ua) || /Android/i.test(hint)) return 'android';
  if (/iPhone|iPad|iPod/.test(ua)) return 'iphone';
  // iPadOS asks for desktop pages and says "Macintosh"; it has touch, a Mac doesn't.
  if (/Mac/i.test(hint) || /Macintosh/.test(ua)) return (nav.maxTouchPoints || 0) > 1 ? 'iphone' : 'mac';
  return 'windows';
}
