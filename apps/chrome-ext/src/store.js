// block it. local storage: settings, counts and the outgoing event queue.
// Counts and categories only: never a URL, page text or a picture.

export const DEFAULTS = {
  strictness: 'standard',
  /** 'self' (my own device) or 'parent' (a parent set it up for a child). */
  mode: 'self',
  password_hash: null,
  paused_until: 0,
  /** Sites (hosts) let off the text and image checks. */
  allow: [],
  /** Tell partners when "I'm struggling" is tapped (time only). */
  struggling_notice: true,
  scan_images: true,
};

export async function loadSettings() {
  const { settings } = await chrome.storage.local.get('settings');
  return { ...DEFAULTS, ...(settings ?? {}) };
}

export async function saveSettings(s) {
  await chrome.storage.local.set({ settings: s });
}

export function today() {
  const d = new Date();
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;
}

/** Count one more of `what` today (and in total, unless `total` is false). */
export async function bump(what, n = 1, total = true) {
  const { stats } = await chrome.storage.local.get('stats');
  const s = stats ?? { day: today(), counts: {}, total: {} };
  if (s.day !== today()) {
    s.day = today();
    s.counts = {};
  }
  s.counts[what] = (s.counts[what] ?? 0) + n;
  if (total) s.total[what] = (s.total[what] ?? 0) + n;
  await chrome.storage.local.set({ stats: s });
}

/** Queue a partner-visible event (cloud.js uploads it when online). */
export async function logEvent(e, upload = true) {
  if (!upload) return;
  const { queue } = await chrome.storage.local.get('queue');
  const q = queue ?? [];
  q.push({ ...e, at: Date.now() });
  // Never grow without bound while offline: the oldest go first.
  await chrome.storage.local.set({ queue: q.slice(-500) });
}
