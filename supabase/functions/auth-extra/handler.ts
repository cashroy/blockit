// block it. S14: passkey sign-in + recovery code for partner accounts.
//
// One Edge Function, POST JSON { action, ... }:
//   register-options / register-verify   (signed in: Bearer <user JWT>)
//   login-options    / login-verify      (not signed in; returns a session)
//   recover                              (email + recovery code + new password)
// S14b (all signed in):
//   stepup-options   / stepup-verify     fresh passkey check -> 5-min grant
//                                        (also unlocks the app lock)
//   pin-set / pin-verify                 app-lock PIN (PBKDF2 hash; 5 wrong
//                                        tries delete it)
//   delete-account                       retype the email + a fresh check
//
// The logic lives here with every outside dependency injected, so the same
// code runs in Deno (index.ts) and in the Node tests (supabase/tests).
// Plain TypeScript only (no enums etc.) so Node can strip the types.

export type Session = Record<string, unknown>;

export type User = { id: string; email: string | null; is_anonymous: boolean };

export type Deps = {
  // Origins the site is served from (config/site.json). The passkey RP ID is
  // the hostname of the calling origin, so one function serves every address.
  origins: string[];
  rpName: string;
  webauthn: {
    generateRegistrationOptions: (o: any) => Promise<any>;
    verifyRegistrationResponse: (o: any) => Promise<any>;
    generateAuthenticationOptions: (o: any) => Promise<any>;
    verifyAuthenticationResponse: (o: any) => Promise<any>;
  };
  // service_role RPC; throws { message, code } on a database error.
  rpc: (name: string, args: Record<string, unknown>) => Promise<any>;
  userFromJwt: (jwt: string) => Promise<User | null>;
  issueSession: (userId: string) => Promise<Session>;
  setPassword: (userId: string, password: string) => Promise<void>;
  deleteUser: (userId: string) => Promise<void>;
  log?: (msg: string) => void;
};

export const MIN_PASSWORD_LEN = 10;

const enc = new TextEncoder();

export function b64url(bytes: Uint8Array): string {
  let s = '';
  for (const b of bytes) s += String.fromCharCode(b);
  return btoa(s).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

export function fromB64url(s: string): Uint8Array {
  const b = atob(s.replace(/-/g, '+').replace(/_/g, '/') + '==='.slice((s.length + 3) % 4));
  const out = new Uint8Array(b.length);
  for (let i = 0; i < b.length; i++) out[i] = b.charCodeAt(i);
  return out;
}

export async function sha256Hex(text: string): Promise<string> {
  const d = new Uint8Array(await crypto.subtle.digest('SHA-256', enc.encode(text)));
  return Array.from(d, (b) => b.toString(16).padStart(2, '0')).join('');
}

// Same rule as apps/partner-web/src/secrets.js: case and dashes don't matter.
export function normaliseCode(code: string): string {
  return String(code ?? '').toUpperCase().replace(/[^A-Z0-9]/g, '');
}

class HttpError extends Error {
  status: number;
  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

function json(status: number, body: unknown, origin: string | null): Response {
  const h: Record<string, string> = { 'content-type': 'application/json', 'cache-control': 'no-store' };
  if (origin) {
    h['access-control-allow-origin'] = origin;
    h['vary'] = 'Origin';
  }
  return new Response(JSON.stringify(body), { status, headers: h });
}

function clientIp(req: Request): string {
  return (
    req.headers.get('cf-connecting-ip') ||
    (req.headers.get('x-forwarded-for') || '').split(',')[0].trim() ||
    'unknown'
  );
}

export async function handle(req: Request, deps: Deps): Promise<Response> {
  const origin = req.headers.get('origin');
  const allowed = origin !== null && deps.origins.includes(origin);
  if (req.method === 'OPTIONS') {
    if (!allowed) return new Response(null, { status: 403 });
    return new Response(null, {
      status: 204,
      headers: {
        'access-control-allow-origin': origin!,
        'access-control-allow-methods': 'POST, OPTIONS',
        'access-control-allow-headers': 'authorization, content-type, apikey, x-client-info',
        'access-control-max-age': '86400',
        vary: 'Origin',
      },
    });
  }
  if (!allowed) return json(403, { error: 'Unknown website address.' }, null);
  if (req.method !== 'POST') return json(405, { error: 'POST only.' }, origin);

  let body: any;
  try {
    body = await req.json();
  } catch {
    return json(400, { error: 'Bad request.' }, origin);
  }
  if (!body || typeof body !== 'object') return json(400, { error: 'Bad request.' }, origin);

  const rpID = new URL(origin!).hostname;
  const ctx = { req, deps, origin: origin!, rpID, body, ipKey: 'ip:' + (await sha256Hex(clientIp(req))) };
  try {
    switch (body.action) {
      case 'register-options':
        return json(200, await registerOptions(ctx), origin);
      case 'register-verify':
        return json(200, await registerVerify(ctx), origin);
      case 'login-options':
        return json(200, await loginOptions(ctx), origin);
      case 'login-verify':
        return json(200, await loginVerify(ctx), origin);
      case 'recover':
        return json(200, await recover(ctx), origin);
      case 'stepup-options':
        return json(200, await stepupOptions(ctx), origin);
      case 'stepup-verify':
        return json(200, await stepupVerify(ctx), origin);
      case 'pin-set':
        return json(200, await pinSet(ctx), origin);
      case 'pin-verify':
        return json(200, await pinVerify(ctx), origin);
      case 'delete-account':
        return json(200, await deleteAccount(ctx), origin);
      default:
        return json(400, { error: 'Unknown action.' }, origin);
    }
  } catch (e: any) {
    if (e instanceof HttpError) return json(e.status, { error: e.message }, origin);
    if (e && e.code === '54000') return json(429, { error: e.message }, origin);
    if (e && e.code === '42501') return json(403, { error: e.message }, origin);
    deps.log?.(`auth-extra ${body.action}: ${e?.code ?? ''} ${e?.message ?? e}`);
    return json(500, { error: 'Something went wrong. Try again.' }, origin);
  }
}

type Ctx = {
  req: Request;
  deps: Deps;
  origin: string;
  rpID: string;
  body: any;
  ipKey: string;
};

async function signedInPartner(ctx: Ctx): Promise<User> {
  const auth = ctx.req.headers.get('authorization') || '';
  const jwt = auth.startsWith('Bearer ') ? auth.slice(7) : '';
  const user = jwt ? await ctx.deps.userFromJwt(jwt) : null;
  if (!user) throw new HttpError(401, 'Sign in first.');
  if (user.is_anonymous) throw new HttpError(403, 'Only partner accounts can add a passkey.');
  return user;
}

async function guardIp(ctx: Ctx) {
  if (await ctx.deps.rpc('svc_auth_locked', { p_key: ctx.ipKey })) {
    throw new HttpError(429, 'Too many tries from this network. Wait 15 minutes.');
  }
}

async function registerOptions(ctx: Ctx) {
  const user = await signedInPartner(ctx);
  // S14b: a passkey unlocks the fresh check for sensitive actions, so adding
  // one needs a fresh check itself (a recent sign-in or another passkey).
  await needStepup(ctx, user);
  const existing: { credential_id: string; transports: string[] }[] =
    (await ctx.deps.rpc('svc_passkey_ids', { p_user: user.id })) ?? [];
  const options = await ctx.deps.webauthn.generateRegistrationOptions({
    rpName: ctx.deps.rpName,
    rpID: ctx.rpID,
    userName: user.email ?? 'partner',
    userDisplayName: user.email ?? 'partner',
    userID: enc.encode(user.id),
    attestationType: 'none',
    excludeCredentials: existing.map((k) => ({ id: k.credential_id, transports: k.transports })),
    authenticatorSelection: { residentKey: 'required', userVerification: 'required' },
    // ES256, RS256, EdDSA: what phones, Windows Hello and security keys use.
    supportedAlgorithmIDs: [-7, -257, -8],
  });
  const challengeId = await ctx.deps.rpc('svc_challenge_new', {
    p_user: user.id, p_kind: 'register', p_challenge: options.challenge,
  });
  return { challengeId, options };
}

async function registerVerify(ctx: Ctx) {
  const user = await signedInPartner(ctx);
  const { challengeId, response } = ctx.body;
  const name = String(ctx.body.name ?? '').trim().slice(0, 40);
  const taken = await takeChallenge(ctx, challengeId, 'register');
  if (!taken || taken.user_id !== user.id) throw new HttpError(400, 'That took too long. Try again.');
  let v: any;
  try {
    v = await ctx.deps.webauthn.verifyRegistrationResponse({
      response,
      expectedChallenge: taken.challenge,
      expectedOrigin: ctx.origin,
      expectedRPID: ctx.rpID,
      requireUserVerification: true,
      supportedAlgorithmIDs: [-7, -257, -8],
    });
  } catch {
    v = { verified: false };
  }
  if (!v.verified) throw new HttpError(400, "That passkey couldn't be checked. Try again.");
  const c = v.registrationInfo.credential;
  await ctx.deps.rpc('svc_passkey_add', {
    p_user: user.id,
    p_credential_id: c.id,
    p_public_key: b64url(c.publicKey),
    p_counter: c.counter ?? 0,
    p_transports: Array.isArray(c.transports) ? c.transports.slice(0, 8).map(String) : [],
    p_name: name || 'Passkey',
  });
  return { ok: true };
}

async function loginOptions(ctx: Ctx) {
  await guardIp(ctx);
  const options = await ctx.deps.webauthn.generateAuthenticationOptions({
    rpID: ctx.rpID,
    userVerification: 'required',
    allowCredentials: [],
  });
  const challengeId = await ctx.deps.rpc('svc_challenge_new', {
    p_user: null, p_kind: 'login', p_challenge: options.challenge,
  });
  return { challengeId, options };
}

async function takeChallenge(ctx: Ctx, id: unknown, kind: string) {
  if (typeof id !== 'string' || !/^[0-9a-f-]{36}$/i.test(id)) return null;
  const rows = await ctx.deps.rpc('svc_challenge_take', { p_id: id, p_kind: kind });
  return Array.isArray(rows) && rows.length ? rows[0] : null;
}

async function loginVerify(ctx: Ctx) {
  await guardIp(ctx);
  const { challengeId, response } = ctx.body;
  const credId = typeof response?.id === 'string' ? response.id : '';
  if (!/^[A-Za-z0-9_-]{16,1366}$/.test(credId)) throw new HttpError(400, 'Bad request.');
  const credKey = 'passkey:' + credId;
  if (await ctx.deps.rpc('svc_auth_locked', { p_key: credKey })) {
    throw new HttpError(429, 'Too many tries with this passkey. Wait 15 minutes or use your password.');
  }
  const fail = async (msg: string) => {
    await ctx.deps.rpc('svc_auth_failed', { p_key: credKey });
    await ctx.deps.rpc('svc_auth_failed', { p_key: ctx.ipKey });
    return new HttpError(401, msg);
  };

  const taken = await takeChallenge(ctx, challengeId, 'login');
  if (!taken) throw new HttpError(400, 'That took too long. Try again.');
  const rows = await ctx.deps.rpc('svc_passkey_get', { p_credential_id: credId });
  const key = Array.isArray(rows) && rows.length ? rows[0] : null;
  if (!key) throw await fail("This passkey isn't on any account (it may have been removed). Use your password.");

  let v: any;
  try {
    v = await ctx.deps.webauthn.verifyAuthenticationResponse({
      response,
      expectedChallenge: taken.challenge,
      expectedOrigin: ctx.origin,
      expectedRPID: ctx.rpID,
      requireUserVerification: true,
      credential: {
        id: credId,
        publicKey: fromB64url(key.public_key),
        counter: Number(key.counter),
        transports: key.transports,
      },
    });
  } catch {
    v = { verified: false };
  }
  if (!v.verified) throw await fail("That passkey didn't work. Try again or use your password.");
  const fresh = await ctx.deps.rpc('svc_passkey_used', {
    p_credential_id: credId, p_counter: v.authenticationInfo.newCounter ?? 0,
  });
  if (!fresh) throw await fail('This passkey looks copied. Use your password, then remove and re-add it.');
  await ctx.deps.rpc('svc_auth_clear', { p_key: credKey });
  return { session: await ctx.deps.issueSession(key.user_id) };
}

async function recover(ctx: Ctx) {
  await guardIp(ctx);
  const email = String(ctx.body.email ?? '').trim();
  const code = normaliseCode(ctx.body.code);
  const password = String(ctx.body.password ?? '');
  if (!email || !code) throw new HttpError(400, 'Enter your email and recovery code.');
  if (password.length < MIN_PASSWORD_LEN) {
    throw new HttpError(400, `Pick a new password of at least ${MIN_PASSWORD_LEN} characters.`);
  }
  const userId = await ctx.deps.rpc('svc_recovery_use', {
    p_email: email, p_code_hash: await sha256Hex(code),
  });
  if (!userId) {
    await ctx.deps.rpc('svc_auth_failed', { p_key: ctx.ipKey });
    throw new HttpError(401, "That email and recovery code don't match.");
  }
  await ctx.deps.setPassword(userId, password);
  return { session: await ctx.deps.issueSession(userId) };
}

// ------------------------------------------------------------- S14b

// A fresh passkey check for the signed-in partner: only their own passkeys
// may answer. Opens a 5-minute window for sensitive actions.
async function stepupOptions(ctx: Ctx) {
  const user = await signedInPartner(ctx);
  const keys: { credential_id: string; transports: string[] }[] =
    (await ctx.deps.rpc('svc_passkey_ids', { p_user: user.id })) ?? [];
  if (!keys.length) throw new HttpError(409, 'No passkey on this account yet.');
  const options = await ctx.deps.webauthn.generateAuthenticationOptions({
    rpID: ctx.rpID,
    userVerification: 'required',
    allowCredentials: keys.map((k) => ({ id: k.credential_id, transports: k.transports })),
  });
  const challengeId = await ctx.deps.rpc('svc_challenge_new', {
    p_user: null, p_kind: 'login', p_challenge: options.challenge,
  });
  return { challengeId, options };
}

async function stepupVerify(ctx: Ctx) {
  const user = await signedInPartner(ctx);
  const userKey = 'stepup:' + user.id;
  if (await ctx.deps.rpc('svc_auth_locked', { p_key: userKey })) {
    throw new HttpError(429, 'Too many tries. Wait 15 minutes or sign in again.');
  }
  const { challengeId, response } = ctx.body;
  const credId = typeof response?.id === 'string' ? response.id : '';
  if (!/^[A-Za-z0-9_-]{16,1366}$/.test(credId)) throw new HttpError(400, 'Bad request.');
  const fail = async (msg: string) => {
    await ctx.deps.rpc('svc_auth_failed', { p_key: userKey });
    return new HttpError(401, msg);
  };
  const taken = await takeChallenge(ctx, challengeId, 'login');
  if (!taken) throw new HttpError(400, 'That took too long. Try again.');
  const rows = await ctx.deps.rpc('svc_passkey_get', { p_credential_id: credId });
  const key = Array.isArray(rows) && rows.length ? rows[0] : null;
  if (!key || key.user_id !== user.id) throw await fail("That passkey isn't on this account.");
  let v: any;
  try {
    v = await ctx.deps.webauthn.verifyAuthenticationResponse({
      response,
      expectedChallenge: taken.challenge,
      expectedOrigin: ctx.origin,
      expectedRPID: ctx.rpID,
      requireUserVerification: true,
      credential: {
        id: credId,
        publicKey: fromB64url(key.public_key),
        counter: Number(key.counter),
        transports: key.transports,
      },
    });
  } catch {
    v = { verified: false };
  }
  if (!v.verified) throw await fail("That passkey didn't work. Try again.");
  const fresh = await ctx.deps.rpc('svc_passkey_used', {
    p_credential_id: credId, p_counter: v.authenticationInfo.newCounter ?? 0,
  });
  if (!fresh) throw await fail('This passkey looks copied. Remove and re-add it.');
  await ctx.deps.rpc('svc_auth_clear', { p_key: userKey });
  const until = await ctx.deps.rpc('svc_stepup_grant', { p_user: user.id, p_method: 'passkey' });
  return { until };
}

export const PIN_ITERATIONS = 300_000;

export async function pinHash(pin: string, salt: Uint8Array, iterations: number): Promise<string> {
  const base = await crypto.subtle.importKey('raw', enc.encode(pin), 'PBKDF2', false, ['deriveBits']);
  const bits = await crypto.subtle.deriveBits({ name: 'PBKDF2', hash: 'SHA-256', salt, iterations }, base, 256);
  return b64url(new Uint8Array(bits));
}

function sameText(a: string, b: string): boolean {
  if (a.length !== b.length) return false;
  let d = 0;
  for (let i = 0; i < a.length; i++) d |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return d === 0;
}

// S15b: new PINs are 4 digits; PINs set before then are 6 and still
// unlock until they're replaced.
export const PIN_DIGITS = 4;
const isNewPin = (p: unknown): p is string => typeof p === 'string' && /^[0-9]{4}$/.test(p);
const isAnyPin = (p: unknown): p is string => typeof p === 'string' && /^[0-9]{4}([0-9]{2})?$/.test(p);

// Same rule as the website (apps/partner-web/src/lock.js): all one digit,
// or a run up or down (1234, 9876, 0123, 7890).
export function weakPin(pin: string): boolean {
  return /^(\d)\1+$/.test(pin) || '01234567890'.includes(pin) || '98765432109'.includes(pin);
}

// The current PIN, checked; a wrong one counts towards the 5-try lockout.
// Returns its length (4, or 6 for a PIN set before S15b).
async function checkPin(ctx: Ctx, user: User, pin: unknown): Promise<number> {
  const rows = await ctx.deps.rpc('svc_pin_get', { p_user: user.id });
  const row = Array.isArray(rows) && rows.length ? rows[0] : null;
  if (!row) throw new HttpError(423, 'No PIN is set. Sign in again.');
  const digits = Number(row.digits ?? 6);
  const ok = isAnyPin(pin) && pin.length === digits
    && sameText(await pinHash(pin, fromB64url(row.salt), Number(row.iterations)), row.hash);
  if (!ok) {
    const left = Number(await ctx.deps.rpc('svc_pin_failed', { p_user: user.id }));
    await ctx.deps.rpc('svc_auth_failed', { p_key: ctx.ipKey });
    if (left <= 0) throw new HttpError(423, 'Too many wrong PINs. Sign in again.');
    throw new HttpError(401, `Wrong PIN. ${left} ${left === 1 ? 'try' : 'tries'} left.`);
  }
  await ctx.deps.rpc('svc_pin_ok', { p_user: user.id });
  return digits;
}

async function needStepup(ctx: Ctx, user: User) {
  if (!(await ctx.deps.rpc('svc_stepup_valid', { p_user: user.id }))) {
    throw new HttpError(403, "Confirm it's you first.");
  }
}

// Set a new 4-digit PIN: after a fresh check, or (S15b: replacing an old
// 6-digit PIN right at unlock) with the current PIN as the proof.
async function pinSet(ctx: Ctx) {
  const user = await signedInPartner(ctx);
  const pin = ctx.body.pin;
  if (!isNewPin(pin)) throw new HttpError(400, `The PIN is ${PIN_DIGITS} digits.`);
  if (weakPin(pin)) throw new HttpError(400, 'Pick a PIN that is harder to guess.');
  if (ctx.body.old_pin !== undefined) {
    await guardIp(ctx);
    await checkPin(ctx, user, ctx.body.old_pin);
  } else {
    await needStepup(ctx, user);
  }
  const salt = crypto.getRandomValues(new Uint8Array(16));
  await ctx.deps.rpc('svc_pin_set', {
    p_user: user.id, p_hash: await pinHash(pin, salt, PIN_ITERATIONS), p_salt: b64url(salt),
    p_iterations: PIN_ITERATIONS, p_digits: PIN_DIGITS,
  });
  return { ok: true, digits: PIN_DIGITS };
}

async function pinVerify(ctx: Ctx) {
  const user = await signedInPartner(ctx);
  await guardIp(ctx);
  const digits = await checkPin(ctx, user, ctx.body.pin);
  return { ok: true, digits };
}

// Self-serve account deletion. The partner retypes their email and has
// confirmed it's them in the last 5 minutes. The auth user is deleted;
// partnerships, passkeys, signing keys, quotes, push subscriptions etc.
// cascade (the devices' other partners see a `partner_left` event). The PCs
// keep protecting: their settings and password don't depend on partners.
async function deleteAccount(ctx: Ctx) {
  const user = await signedInPartner(ctx);
  const typed = String(ctx.body.email ?? '').trim().toLowerCase();
  if (!user.email || typed !== user.email.toLowerCase()) {
    throw new HttpError(400, "That isn't the email of this account.");
  }
  await needStepup(ctx, user);
  await ctx.deps.deleteUser(user.id);
  return { ok: true };
}
