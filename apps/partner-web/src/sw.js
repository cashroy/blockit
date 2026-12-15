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
    // S15b: the installed app opens from the cached shell at once (no wait
    // on the network). A new version arrives with the new worker, which
    // reloads the page once (see app.js). Other pages: network first.
    if (url.pathname === '/app/' || url.pathname === '/app/index.html') {
      e.respondWith((async () => {
        const c = await caches.open(VERSION);
        return (await c.match('/app/')) ?? fetch(req);
      })());
      return;
    }
    e.respondWith(fetch(req).catch(async () => {
      const c = await caches.open(VERSION);
      return (await c.match(url.pathname.startsWith('/app') ? '/app/' : '/')) ?? Response.error();
    }));
    return;
  }
  if (url.pathname.startsWith('/bible/') || url.pathname.startsWith('/pack/')) {
    // S15: Bible books load one at a time; keep each one opened (offline).
    // S15b: the built-in quote pack likewise.
    e.respondWith((async () => {
      const c = await caches.open(VERSION);
      const hit = await c.match(req);
      if (hit) return hit;
      const res = await fetch(req);
      if (res.ok) await c.put(req, res.clone());
      return res;
    })());
    return;
  }
  // S22: public pages ask for /site.css?v=<build>; offline, fall back to the
  // cached copy without the stamp.
  e.respondWith(caches.match(req).then((hit) => hit ?? fetch(req).catch(async () =>
    (await caches.match(req, { ignoreSearch: true })) ?? Response.error())));
});

// S14b Web Push: unblock requests and tamper alerts. The message says which
// PC and what kind of thing happened, never what was on screen.
self.addEventListener('push', (e) => {
  let m = {};
  try { m = e.data ? e.data.json() : {}; } catch { /* not JSON */ }
  e.waitUntil(self.registration.showNotification(m.title || 'block it.', {
    body: m.body || 'Something needs a look.',
    tag: m.tag,
    renotify: !!m.tag,
    icon: '/icons/icon-192.png',
    badge: '/icons/icon-192.png',
    data: { url: typeof m.url === 'string' && m.url.startsWith('/app/') ? m.url : '/app/' },
  }));
});

self.addEventListener('notificationclick', (e) => {
  e.notification.close();
  const url = new URL(e.notification.data?.url || '/app/', self.location.origin).href;
  e.waitUntil((async () => {
    for (const c of await self.clients.matchAll({ type: 'window', includeUncontrolled: true })) {
      if (new URL(c.url).pathname.startsWith('/app')) {
        await c.focus();
        return c.navigate ? c.navigate(url) : undefined;
      }
    }
    return self.clients.openWindow(url);
  })());
});
