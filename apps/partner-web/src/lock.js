// S14b app lock: the dashboard locks when it opens and after 5 minutes in
// the background. Unlock with a passkey (Face ID / Touch ID / fingerprint)
// or a 6-digit PIN checked by the server (5 wrong tries delete it and sign
// you out). Settings are per account, on this phone only.

export const LOCK_AFTER_MS = 5 * 60 * 1000;

const key = (uid) => `blockit.lock.${uid}`;

// { on: boolean, asked: boolean }  asked = the first-run question was answered.
export function lockPrefs(storage, uid) {
  try {
    const v = JSON.parse(storage.getItem(key(uid)) ?? 'null');
    return { on: !!v?.on, asked: !!v?.asked };
  } catch {
    return { on: false, asked: false };
  }
}

export function setLockPrefs(storage, uid, prefs) {
  try {
    storage.setItem(key(uid), JSON.stringify({ on: !!prefs.on, asked: true }));
  } catch { /* private mode */ }
}

// Tracks time in the background. `shouldLock()` after coming back.
export function createLockTimer(now = () => Date.now(), after = LOCK_AFTER_MS) {
  let hiddenAt = null;
  return {
    hidden() {
      if (hiddenAt === null) hiddenAt = now();
    },
    // Back in front: true if it was away long enough to lock.
    visible() {
      const away = hiddenAt === null ? 0 : now() - hiddenAt;
      hiddenAt = null;
      return away >= after;
    },
  };
}

// Same rule as auth-extra's weakPin.
export function weakPin(pin) {
  return /^(\d)\1{5}$/.test(pin) || '01234567890'.includes(pin) || '98765432109'.includes(pin);
}
export const isPin = (p) => /^[0-9]{6}$/.test(p);
