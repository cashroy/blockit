// S15b: the app-lock PIN is checked on the phone, so unlocking is instant.
//
// After the PIN is set or checked by our server once, this phone keeps a
// slow hash of it (PBKDF2-SHA-256, 200k rounds, its own random salt) in
// IndexedDB, next to nothing else. An unlock compares against that; the
// server is asked afterwards, in the background (a PIN changed on another
// phone wipes this copy). 5 wrong tries wipe it and sign out.
//
// Honest limit: someone holding the unlocked phone with dev tools could
// try all 10,000 PINs against this hash. They could read the session too,
// so the server check added little there; changes that matter still need
// "Confirm it's you" (passkey or password) on the server.

export const LOCAL_TRIES = 5;
export const LOCAL_ITERATIONS = 200_000;

const enc = new TextEncoder();
const b64 = (u8) => btoa(String.fromCharCode(...u8));
const unb64 = (s) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0));

async function derive(pin, salt, iterations) {
  const base = await crypto.subtle.importKey('raw', enc.encode(pin), 'PBKDF2', false, ['deriveBits']);
  return b64(new Uint8Array(await crypto.subtle.deriveBits({ name: 'PBKDF2', hash: 'SHA-256', salt, iterations }, base, 256)));
}

function same(a, b) {
  if (a.length !== b.length) return false;
  let d = 0;
  for (let i = 0; i < a.length; i++) d |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return d === 0;
}

// ---------------------------------------------------------- storage
// A tiny key/value store on IndexedDB; tests pass a Map-like instead.
const DB = 'blockit-lock';
function idb() {
  return new Promise((resolve, reject) => {
    const r = indexedDB.open(DB, 1);
    r.onupgradeneeded = () => r.result.createObjectStore('pins');
    r.onsuccess = () => resolve(r.result);
    r.onerror = () => reject(r.error);
  });
}
function tx(mode, fn) {
  return idb().then((db) => new Promise((resolve, reject) => {
    const t = db.transaction('pins', mode);
    const req = fn(t.objectStore('pins'));
    t.oncomplete = () => { db.close(); resolve(req?.result); };
    t.onerror = () => { db.close(); reject(t.error); };
  }));
}
export const idbStore = {
  get: (k) => tx('readonly', (s) => s.get(k)),
  set: (k, v) => tx('readwrite', (s) => s.put(v, k)),
  del: (k) => tx('readwrite', (s) => s.delete(k)),
  clear: () => tx('readwrite', (s) => s.clear()),
};

// ------------------------------------------------------------------ API
export function pinLocal(store = idbStore, { iterations = LOCAL_ITERATIONS } = {}) {
  const valid = (v) => !!v && v.v === 1 && typeof v.hash === 'string' && typeof v.salt === 'string'
    && Number.isInteger(v.iter) && Number.isInteger(v.tries) && Number.isInteger(v.digits);
  return {
    // Remember the PIN (just set, or just accepted by the server).
    async save(uid, pin) {
      const salt = crypto.getRandomValues(new Uint8Array(16));
      await store.set(uid, { v: 1, digits: pin.length, salt: b64(salt), iter: iterations, hash: await derive(pin, salt, iterations), tries: 0 });
    },
    async has(uid) {
      try { return valid(await store.get(uid)); } catch { return false; }
    },
    // { result: 'ok' } | { result: 'wrong', left } | { result: 'locked' } | { result: 'none' }
    async check(uid, pin) {
      let v;
      try { v = await store.get(uid); } catch { return { result: 'none' }; }
      if (!valid(v)) return { result: 'none' };
      const ok = pin.length === v.digits && same(await derive(pin, unb64(v.salt), v.iter), v.hash);
      if (ok) {
        if (v.tries) await store.set(uid, { ...v, tries: 0 });
        return { result: 'ok' };
      }
      const tries = v.tries + 1;
      if (tries >= LOCAL_TRIES) {
        await store.del(uid);
        return { result: 'locked' };
      }
      await store.set(uid, { ...v, tries });
      return { result: 'wrong', left: LOCAL_TRIES - tries };
    },
    wipe: (uid) => store.del(uid).catch(() => {}),
    wipeAll: () => (store.clear ? store.clear() : Promise.resolve()).catch(() => {}),
  };
}
