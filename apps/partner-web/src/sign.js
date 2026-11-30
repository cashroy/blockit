// S14b: every command is signed on this phone with an Ed25519 key that
// never leaves it (WebCrypto, non-extractable, kept in IndexedDB). The PC
// checks the signature against the keys registered for this partner
// (crates/blockit-cloud/src/keys.rs builds the same message).

export const b64 = (bytes) => {
  let s = '';
  for (const b of new Uint8Array(bytes)) s += String.fromCharCode(b);
  return btoa(s);
};

// Compact JSON, object keys sorted (same as keys.rs canonical_json).
export function canonicalJson(v) {
  if (Array.isArray(v)) return `[${v.map(canonicalJson).join(',')}]`;
  if (v && typeof v === 'object') {
    return `{${Object.keys(v).sort().map((k) => `${JSON.stringify(k)}:${canonicalJson(v[k])}`).join(',')}}`;
  }
  return JSON.stringify(v);
}

export function commandMessage(deviceId, nonce, kind, payload, expiresMs) {
  return `blockit-command-v2\n${deviceId}\n${nonce}\n${kind}\n${canonicalJson(payload)}\n${expiresMs}`;
}

export async function signWith(privateKey, text) {
  const sig = await crypto.subtle.sign({ name: 'Ed25519' }, privateKey, new TextEncoder().encode(text));
  return b64(sig);
}

export async function ed25519Supported() {
  try {
    await crypto.subtle.generateKey({ name: 'Ed25519' }, false, ['sign', 'verify']);
    return true;
  } catch {
    return false;
  }
}

// ---------------------------------------------------------- key storage

const DB = 'blockit';
const STORE = 'signing-keys';

function open() {
  return new Promise((resolve, reject) => {
    const r = indexedDB.open(DB, 1);
    r.onupgradeneeded = () => r.result.createObjectStore(STORE);
    r.onsuccess = () => resolve(r.result);
    r.onerror = () => reject(r.error);
  });
}

async function tx(mode, fn) {
  const db = await open();
  try {
    return await new Promise((resolve, reject) => {
      const t = db.transaction(STORE, mode);
      const req = fn(t.objectStore(STORE));
      t.oncomplete = () => resolve(req?.result);
      t.onerror = () => reject(t.error);
      t.onabort = () => reject(t.error);
    });
  } finally {
    db.close();
  }
}

// This phone's key for an account: { privateKey, publicB64, registered }.
export async function loadKey(userId) {
  return (await tx('readonly', (s) => s.get(userId))) ?? null;
}

export async function newKey(userId) {
  const pair = await crypto.subtle.generateKey({ name: 'Ed25519' }, false, ['sign', 'verify']);
  const rec = { privateKey: pair.privateKey, publicB64: b64(await crypto.subtle.exportKey('raw', pair.publicKey)), registered: false };
  await tx('readwrite', (s) => s.put(rec, userId));
  return rec;
}

export async function markRegistered(userId, rec) {
  const next = { ...rec, registered: true };
  await tx('readwrite', (s) => s.put(next, userId));
  return next;
}

export async function forgetKey(userId) {
  await tx('readwrite', (s) => s.delete(userId));
}
