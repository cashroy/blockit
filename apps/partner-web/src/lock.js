// S14b app lock: the dashboard locks when it opens and after 5 minutes in
// the background. Unlock with a passkey (Face ID / Touch ID / fingerprint)
// or a 4-digit PIN (S15b; 6 digits before) checked by the server as soon as
// the last digit is typed (5 wrong tries delete it and sign you out).
// Settings are per account, on this phone only.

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

// Same rule as auth-extra's weakPin: all one digit, or a run up or down.
export function weakPin(pin) {
  return /^(\d)\1+$/.test(pin) || '01234567890'.includes(pin) || '98765432109'.includes(pin);
}
/** New PINs are 4 digits (S15b). */
export const PIN_DIGITS = 4;
export const isPin = (p) => /^[0-9]{4}$/.test(p);

// S15b: what this account can unlock with, remembered on this phone so the
// lock screen shows at once on launch (no network first). Refreshed from the
// server in the background. { pin: 0 | 4 | 6, passkeys: number }
const methodsKey = (uid) => `blockit.unlock.${uid}`;
export function cachedMethods(storage, uid) {
  try {
    const v = JSON.parse(storage.getItem(methodsKey(uid)) ?? 'null');
    if (!v || ![0, 4, 6].includes(v.pin) || !Number.isInteger(v.passkeys)) return null;
    return { pin: v.pin, passkeys: v.passkeys };
  } catch {
    return null;
  }
}
export function cacheMethods(storage, uid, m) {
  try {
    storage.setItem(methodsKey(uid), JSON.stringify({ pin: [4, 6].includes(m.pin) ? m.pin : 0, passkeys: m.passkeys | 0 }));
  } catch { /* private mode */ }
}
