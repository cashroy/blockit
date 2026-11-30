// block it. service worker: keeps the app shell so the dashboard opens with
// no signal. Supabase calls are never cached (they go straight to the
// network; the page queues writes itself).
/* global __VERSION__, __SHELL__ */

const VERSION = `blockit-${__VERSION__}`;
const SHELL = __SHELL__;

self.addEventListener('install', (e) => {
  // cache: 'reload' skips the browser's HTTP cache: Cloudflare zones can tell
  // browsers to keep files for hours, which would put last version's app.js
  // into this version's cache.
  e.waitUntil(caches.open(VERSION)
    .then((c) => c.addAll(SHELL.map((u) => new Request(u, { cache: 'reload' }))))
    .then(() => self.skipWaiting()));
});

self.addEventListener('activate', (e) => {
  e.waitUntil((async () => {
    for (const k of await caches.keys()) if (k !== VERSION) await caches.delete(k);
    await self.clients.claim();
  })());
});

self.addEventListener('fetch', (e) => {
  const req = e.request;
  const url = new URL(req.url);
  if (req.method !== 'GET' || url.origin !== self.location.origin) return;
  if (req.mode === 'navigate') {
    // Network first so a new version shows at once; the cached shell offline.
    e.respondWith(fetch(req).catch(async () => {
      const c = await caches.open(VERSION);
      return (await c.match(url.pathname.startsWith('/app') ? '/app/' : '/')) ?? Response.error();
    }));
    return;
  }
  e.respondWith(caches.match(req).then((hit) => hit ?? fetch(req)));
});
