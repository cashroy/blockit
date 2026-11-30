// Password sign-in lockout on this phone: 5 wrong passwords in 15 minutes
// locks sign-in for that email for 15 minutes. The server side has its own
// limits (Supabase Auth: 30 sign-ins per 5 min per IP; passkeys and the
// recovery code are locked server-side by auth-extra).

const WINDOW = 15 * 60 * 1000;
const LIMIT = 5;

export function signinGuard(storage, now = () => Date.now()) {
  const key = (email) => `blockit.fails.${String(email).trim().toLowerCase()}`;
  const recent = (email) => {
    let v = [];
    try {
      v = JSON.parse(storage.getItem(key(email)) ?? '[]');
    } catch { /* bad value: start over */ }
    return (Array.isArray(v) ? v : []).filter((t) => now() - t < WINDOW);
  };
  return {
    // ms to wait, or 0.
    waitMs(email) {
      const r = recent(email);
      return r.length >= LIMIT ? WINDOW - (now() - r[r.length - LIMIT]) : 0;
    },
    failed(email) {
      storage.setItem(key(email), JSON.stringify([...recent(email), now()]));
    },
    succeeded(email) {
      storage.removeItem(key(email));
    },
  };
}
