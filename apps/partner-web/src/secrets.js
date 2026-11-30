// Secrets made on the partner's phone. Only hashes leave it:
//   uninstall token / temporary password -> Argon2id PHC string (the device
//     verifies it with blockit-core::crypto, same parameters as the app)
//   recovery code -> SHA-256 hex (high entropy, so a fast hash is fine)

// 31 letters/digits, no 0/O/1/I/L (same alphabet as pairing codes).
export const ALPHABET = 'ABCDEFGHJKMNPQRSTUVWXYZ23456789';

// Unbiased draw: reject bytes >= 248 (= 8 * 31).
export function randomCode(groups, size = 4, rand = (n) => crypto.getRandomValues(new Uint8Array(n))) {
  let out = '';
  while (out.length < groups * size) {
    for (const b of rand(32)) {
      if (b < 248 && out.length < groups * size) out += ALPHABET[b % 31];
    }
  }
  return out.match(new RegExp(`.{${size}}`, 'g')).join('-');
}

// Same rule as supabase/functions/auth-extra/handler.ts normaliseCode.
export function normaliseCode(code) {
  return String(code ?? '').toUpperCase().replace(/[^A-Z0-9]/g, '');
}

// 24 chars from 31 ≈ 119 bits.
export const makeRecoveryCode = () => randomCode(6);
// 12 chars ≈ 59 bits; Argon2id-hashed, single use, expires, and the device
// locks out after wrong tries.
export const makeUninstallToken = () => randomCode(3);
export const makeTempPassword = () => randomCode(3);

export async function sha256Hex(text) {
  const d = new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(text)));
  return Array.from(d, (b) => b.toString(16).padStart(2, '0')).join('');
}

export const recoveryHash = (code) => sha256Hex(normaliseCode(code));

// OWASP minimum and the argon2 crate default: m = 19 MiB, t = 2, p = 1.
export const ARGON2 = { memorySize: 19456, iterations: 2, parallelism: 1, hashLength: 32 };

export async function argon2idPhc(secret, argon2id) {
  const salt = crypto.getRandomValues(new Uint8Array(16));
  return argon2id({ password: secret, salt, ...ARGON2, outputType: 'encoded' });
}
