// Everything the website asks of Supabase. Uses the publishable key only;
// RLS and the S12–S14 functions do the guarding.

import { createClient } from '@supabase/supabase-js';
import { argon2id } from 'hash-wasm';
import { startAuthentication, startRegistration } from '@simplewebauthn/browser';
import { SITE } from './site.gen.js';
import { argon2idPhc, makeRecoveryCode, makeTempPassword, makeUninstallToken, recoveryHash } from './secrets.js';
import { createQueue, isNetworkError } from './queue.js';
import { commandMessage, ed25519Supported, forgetKey, loadKey, markRegistered, newKey, signWith } from './sign.js';

export const sb = createClient(SITE.supabaseUrl, SITE.supabasePublishableKey, {
  auth: { persistSession: true, autoRefreshToken: true, detectSessionInUrl: true, flowType: 'implicit' },
});

const appUrl = () => `${location.origin}/app/`;

// S15b: the stored session's user, read straight from storage (no network,
// no token refresh), so the lock screen or the last screen can show at once
// on launch. Only a hint for drawing: every request still uses the real,
// checked session.
export function peekUser() {
  try {
    const ref = new URL(SITE.supabaseUrl).hostname.split('.')[0];
    const v = JSON.parse(localStorage.getItem(`sb-${ref}-auth-token`) ?? 'null');
    const u = v?.user ?? v?.currentSession?.user;
    return u && typeof u.id === 'string' ? u : null;
  } catch {
    return null;
  }
}

function check({ data, error }) {
  if (error) throw error;
  return data;
}

// ------------------------------------------------------------ accounts

// kind: 'parent' | 'partner' (wording only; kept in user_metadata).
export async function signUp(email, password, kind) {
  return check(await sb.auth.signUp({ email, password, options: { emailRedirectTo: appUrl(), data: { kind } } }));
}
export async function setKind(kind) {
  return check(await sb.auth.updateUser({ data: { kind } }));
}
export async function signIn(email, password) {
  return check(await sb.auth.signInWithPassword({ email, password }));
}
export const signOut = () => sb.auth.signOut();

// Google (Supabase OAuth, scopes: openid email profile). A Google login with
// the same verified email as an existing account is linked to it by
// Supabase, not duplicated. The role chosen before leaving is applied when
// the person comes back (see afterSignIn).
export async function signInWithGoogle(kind) {
  try {
    if (kind) localStorage.setItem('blockit.pendingKind', kind);
  } catch { /* private mode */ }
  return check(await sb.auth.signInWithOAuth({
    provider: 'google',
    options: { redirectTo: appUrl(), queryParams: { prompt: 'select_account' } },
  }));
}
export function takePendingKind() {
  try {
    const k = localStorage.getItem('blockit.pendingKind');
    localStorage.removeItem('blockit.pendingKind');
    return k === 'parent' || k === 'partner' ? k : null;
  } catch {
    return null;
  }
}
export async function sendResetEmail(email) {
  return check(await sb.auth.resetPasswordForEmail(email, { redirectTo: appUrl() }));
}
// Email links (S14b): the auth emails link to this site with a one-time
// token hash (tools/email-templates.mjs) and the site checks it here, so the
// links never show supabase.co, and mail scanners that open links can't use
// them up (checking needs this script). Emits SIGNED_IN / PASSWORD_RECOVERY.
const LINK_TYPES = new Set(['signup', 'recovery', 'magiclink', 'email_change', 'email', 'invite']);
export async function takeEmailLink() {
  const q = new URLSearchParams(location.search);
  const tokenHash = q.get('token_hash');
  const type = q.get('type');
  if (!tokenHash) return null;
  history.replaceState(null, '', location.pathname + location.hash);
  if (!LINK_TYPES.has(type)) throw new Error('This link is broken.');
  check(await sb.auth.verifyOtp({ token_hash: tokenHash, type }));
  return type;
}
export async function setPassword(password) {
  return check(await sb.auth.updateUser({ password }));
}

async function authExtra(action, body = {}, withSession = false) {
  const headers = { 'content-type': 'application/json', apikey: SITE.supabasePublishableKey };
  if (withSession) {
    const { data } = await sb.auth.getSession();
    if (!data.session) throw new Error('Sign in first.');
    headers.authorization = `Bearer ${data.session.access_token}`;
  }
  const res = await fetch(SITE.authExtraUrl, { method: 'POST', headers, body: JSON.stringify({ action, ...body }) });
  let out = {};
  try {
    out = await res.json();
  } catch { /* not JSON */ }
  if (!res.ok) throw new Error(out.error || `Something went wrong (${res.status}).`);
  return out;
}

export const passkeysSupported = () =>
  typeof window !== 'undefined' && !!window.PublicKeyCredential && typeof navigator.credentials?.create === 'function';

export async function addPasskey(name) {
  const { challengeId, options } = await authExtra('register-options', {}, true);
  const response = await startRegistration({ optionsJSON: options });
  await authExtra('register-verify', { challengeId, response, name }, true);
}

export async function signInWithPasskey() {
  const { challengeId, options } = await authExtra('login-options');
  const response = await startAuthentication({ optionsJSON: options });
  const { session } = await authExtra('login-verify', { challengeId, response });
  return check(await sb.auth.setSession({ access_token: session.access_token, refresh_token: session.refresh_token }));
}

export async function recoverWithCode(email, code, password) {
  const { session } = await authExtra('recover', { email, code, password });
  return check(await sb.auth.setSession({ access_token: session.access_token, refresh_token: session.refresh_token }));
}

export async function listPasskeys() {
  return check(await sb.from('passkeys').select('id, name, created_at, last_used_at').order('created_at'));
}
export async function renamePasskey(id, name) {
  return check(await sb.from('passkeys').update({ name }).eq('id', id));
}
export async function removePasskey(id) {
  return check(await sb.from('passkeys').delete().eq('id', id));
}

export async function hasRecoveryCode() {
  return check(await sb.rpc('has_recovery_code'));
}
// Makes a new code, stores only its hash, returns the code to show once.
export async function newRecoveryCode() {
  const code = makeRecoveryCode();
  check(await sb.rpc('set_recovery_code', { p_hash: await recoveryHash(code) }));
  return code;
}

// ------------------------------------------------ S14b: fresh checks

// Errors that mean "confirm it's you first" (a database hint or the
// function's 403 text).
export const needsStepup = (e) => e?.hint === 'stepup' || /confirm it.s you/i.test(String(e?.message ?? ''));

export async function stepupUntil() {
  return check(await sb.rpc('stepup_until'));
}
// A sign-in in the last 5 minutes counts (called after every sign-in).
export async function stepupFromSignin() {
  return check(await sb.rpc('stepup_from_signin'));
}
// Face ID / fingerprint with one of this account's passkeys, verified by
// the server: opens a 5-minute window for sensitive actions.
export async function stepupWithPasskey() {
  const { challengeId, options } = await authExtra('stepup-options', {}, true);
  const response = await startAuthentication({ optionsJSON: options });
  return (await authExtra('stepup-verify', { challengeId, response }, true)).until;
}
// Same check done on the phone only (no network): good enough to open the
// app lock offline, but it opens no server window.
export async function localPasskeyCheck() {
  await navigator.credentials.get({
    publicKey: {
      challenge: crypto.getRandomValues(new Uint8Array(32)),
      rpId: location.hostname,
      userVerification: 'required',
      timeout: 60000,
    },
  });
}
// Password accounts: re-enter the password (a fresh sign-in).
export async function stepupWithPassword(email, password) {
  await signIn(email, password);
  return stepupFromSignin();
}
export const hasPasswordLogin = (user) =>
  (user?.identities ?? []).some((i) => i.provider === 'email') || user?.app_metadata?.provider === 'email';

// ------------------------------------------------- S14b: app lock PIN
export async function hasAppPin() {
  return check(await sb.rpc('has_app_pin'));
}
// S15b: how many digits the PIN has (0 = none; 6 = set before S15b).
export async function appPinDigits() {
  return Number(check(await sb.rpc('app_pin_digits')) ?? 0);
}
// A new 4-digit PIN: after a fresh check, or with the current PIN as proof.
export async function setAppPin(pin, oldPin) {
  return authExtra('pin-set', oldPin === undefined ? { pin } : { pin, old_pin: oldPin }, true);
}
export async function verifyAppPin(pin) {
  return authExtra('pin-verify', { pin }, true);
}
export async function clearAppPin() {
  return check(await sb.rpc('clear_app_pin'));
}

// ------------------------------------------- S14b: this phone's signing key

async function myId() {
  const { data } = await sb.auth.getSession();
  if (!data.session) throw new Error('Sign in first.');
  return data.session.user.id;
}

// The key this phone signs commands with, registered on the account (needs
// a fresh check the first time). Made once per phone + account.
export async function ensureSigningKey() {
  const uid = await myId();
  let rec = await loadKey(uid);
  if (rec?.registered) return rec;
  if (!rec) {
    if (!(await ed25519Supported())) {
      throw new Error('This browser is too old to send commands safely. Update it (iOS 17+, Chrome 137+, Firefox 130+).');
    }
    rec = await newKey(uid);
  }
  check(await sb.rpc('add_signing_key', { p_public_key: rec.publicB64, p_name: deviceName() }));
  return markRegistered(uid, rec);
}

export async function listSigningKeys() {
  return check(await sb.from('partner_keys').select('id, public_key, name, created_at').order('created_at'));
}
export async function removeSigningKey(id) {
  return check(await sb.from('partner_keys').delete().eq('id', id));
}
export async function thisPhoneKey() {
  try {
    return await loadKey(await myId());
  } catch {
    return null;
  }
}
// The key was removed (here or on another phone): make a new one next time.
export async function dropThisPhoneKey() {
  await forgetKey(await myId());
}

export function deviceName() {
  const ua = typeof navigator === 'undefined' ? '' : navigator.userAgent;
  if (/iphone/i.test(ua)) return 'iPhone';
  if (/ipad/i.test(ua)) return 'iPad';
  if (/android/i.test(ua)) return 'Android phone';
  if (/windows/i.test(ua)) return 'Windows PC';
  if (/mac/i.test(ua)) return 'Mac';
  return 'Phone';
}

async function signed(deviceId, kind, payload, ttlSecs) {
  const rec = await ensureSigningKey();
  const nonce = crypto.randomUUID();
  const expiresMs = Date.now() + ttlSecs * 1000;
  const signature = await signWith(rec.privateKey, commandMessage(deviceId, nonce, kind, payload, expiresMs));
  return { nonce, expiresMs, signature };
}

// ------------------------------------------------------ S14b: Web Push

export const pushSupported = () =>
  typeof window !== 'undefined' && 'serviceWorker' in navigator && 'PushManager' in window && !!SITE.vapidPublicKey;

const keyBytes = (b64u) => Uint8Array.from(atob(b64u.replace(/-/g, '+').replace(/_/g, '/')), (c) => c.charCodeAt(0));

export async function pushState() {
  if (!pushSupported()) return 'unsupported';
  if (Notification.permission === 'denied') return 'denied';
  const reg = await navigator.serviceWorker.ready;
  const sub = await reg.pushManager.getSubscription();
  if (!sub) return 'off';
  const rows = check(await sb.from('push_subscriptions').select('id').eq('endpoint', sub.endpoint));
  return rows.length ? 'on' : 'off';
}

export async function enablePush() {
  if ((await Notification.requestPermission()) !== 'granted') throw new Error('Notifications are blocked for this site. Allow them in the browser settings.');
  const reg = await navigator.serviceWorker.ready;
  let sub = await reg.pushManager.getSubscription();
  if (!sub) sub = await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: keyBytes(SITE.vapidPublicKey) });
  const j = sub.toJSON();
  await sb.from('push_subscriptions').delete().eq('endpoint', sub.endpoint);
  const { error } = await sb.from('push_subscriptions').insert({ endpoint: j.endpoint, p256dh: j.keys.p256dh, auth: j.keys.auth });
  if (error) {
    if (/duplicate|unique/i.test(error.message)) throw new Error('Another account on this phone gets these notifications. Turn them off there first.');
    throw error;
  }
}

export async function disablePush() {
  const reg = await navigator.serviceWorker.ready;
  const sub = await reg.pushManager.getSubscription();
  if (!sub) return;
  await sb.from('push_subscriptions').delete().eq('endpoint', sub.endpoint);
  await sub.unsubscribe();
}

// --------------------------------------------- S14b: delete my account

// The server checks the typed email and a fresh check, then deletes the
// account (data cascades). Local leftovers on this phone go too.
export async function deleteAccount(typedEmail) {
  await authExtra('delete-account', { email: typedEmail }, true);
  try { await disablePush(); } catch { /* not subscribed */ }
  try { await dropThisPhoneKey(); } catch { /* none */ }
  try {
    for (const k of Object.keys(localStorage)) if (k.startsWith('blockit.')) localStorage.removeItem(k);
  } catch { /* private mode */ }
  await sb.auth.signOut({ scope: 'local' });
}

// ---------------------------------------------------------- dashboard

// S15b: `person` = one of my people to put a not-yet-paired PC with, or
// null for a new person (named `personName`). The server keeps my one name
// if I have one already.
export async function claimCode(code, displayName, person = null, personName = null) {
  return check(await sb.rpc('claim_pairing_code', {
    p_code: code, p_display_name: displayName, p_person: person, p_person_name: personName,
  }));
}

export async function myDevices(userId) {
  const pairs = check(await sb.from('partnerships').select('device_id, role, display_name, paired_at').eq('partner_id', userId));
  if (!pairs.length) return [];
  const devices = check(await sb.from('devices')
    .select('id, person_id, name, platform, mode, app_version, verses_enabled, created_at, last_seen_at, silent_flagged_at')
    .in('id', pairs.map((p) => p.device_id)));
  return pairs.map((p) => ({ ...p, device: devices.find((d) => d.id === p.device_id) })).filter((p) => p.device);
}

// S15b: the people I look after, each with their devices (my pairings).
export async function myPeople(userId) {
  const pairs = await myDevices(userId);
  if (!pairs.length) return [];
  const people = check(await sb.from('people').select('id, name, pack_off, pack_hidden, created_at')
    .in('id', [...new Set(pairs.map((p) => p.device.person_id))]).order('created_at'));
  return people.map((person) => ({
    ...person,
    pairs: pairs.filter((p) => p.device.person_id === person.id)
      .sort((a, b) => a.device.created_at.localeCompare(b.device.created_at)),
  })).filter((x) => x.pairs.length);
}
export async function setMyName(name) {
  return check(await sb.rpc('set_my_name', { p_name: name }));
}
export async function setPersonName(personId, name) {
  return check(await sb.rpc('set_person_name', { p_person: personId, p_name: name }));
}
export async function setDeviceName(deviceId, name) {
  return check(await sb.rpc('set_device_name', { p_device: deviceId, p_name: name }));
}
export async function setPersonPack(personId, off, hidden) {
  return check(await sb.rpc('set_person_pack', { p_person: personId, p_off: off, p_hidden: hidden }));
}
// Leaving one device leaves the person (the server does the rest).
export async function leavePerson(person, userId) {
  return check(await sb.from('partnerships').delete().eq('partner_id', userId)
    .in('device_id', person.pairs.map((p) => p.device_id)));
}

export async function events(deviceId, limit = 60) {
  return check(await sb.from('device_events')
    .select('id, kind, detail, category, app_name, domain, count, occurred_at')
    .eq('device_id', deviceId).order('occurred_at', { ascending: false }).order('id', { ascending: false }).limit(limit));
}
export async function latestEvents(deviceIds) {
  if (!deviceIds.length) return [];
  return check(await sb.from('device_events').select('device_id, kind, detail, occurred_at')
    .in('device_id', deviceIds).order('occurred_at', { ascending: false }).limit(100));
}
export async function unblockRequests(deviceId) {
  return check(await sb.from('unblock_requests').select('id, app_name, domain, category, created_at, status')
    .eq('device_id', deviceId).order('created_at', { ascending: false }).limit(20));
}
export async function myCommands(deviceId) {
  return check(await sb.from('commands').select('id, seq, kind, payload, created_at, expires_at, status, acked_at, result')
    .eq('device_id', deviceId).order('seq', { ascending: false }).limit(15));
}
// S15: the weekly summaries the PC sent (newest first, counts only).
export async function weeklySummaries(deviceId) {
  return check(await sb.from('weekly_summaries')
    .select('week_end, blocks, sites, images, text_blocks, pauses, struggling, streak_days, best_days, wrong')
    .eq('device_id', deviceId).order('week_end', { ascending: false }).limit(6));
}
// S15b: quotes and verse picks belong to the person (I see my own).
export async function quotes(personId) {
  return check(await sb.from('quotes').select('id, text, author, updated_at').eq('person_id', personId).order('created_at'));
}
export async function versePicks(personId) {
  return check(await sb.from('verse_picks').select('id, book, chapter, verse_start, verse_end').eq('person_id', personId)
    .order('created_at'));
}
export async function notices() {
  return check(await sb.from('partner_notices').select('id, device_name, kind, created_at').order('created_at', { ascending: false }));
}
export async function dismissNotice(id) {
  return check(await sb.from('partner_notices').delete().eq('id', id));
}
export async function devicePartners(deviceId) {
  return check(await sb.rpc('device_partners', { p_device: deviceId }));
}
export async function createInvite(deviceIds) {
  const rows = check(await sb.rpc('create_partner_invite', { p_devices: deviceIds }));
  return Array.isArray(rows) ? rows[0] : rows;
}
export async function leaveDevice(deviceId, userId) {
  return check(await sb.from('partnerships').delete().eq('device_id', deviceId).eq('partner_id', userId));
}
export const renameMe = (displayName) => setMyName(displayName);

// ------------------------------------------- writes that may be queued

// How long the device has to pick a command up (server rule: 10 s .. 7 days).
const TTL = { pause: 1800, resume: 1800, set_strictness: 86400, add_allow: 86400, uninstall_token: 86400, reset_password: 86400, set_wrong_policy: 86400, set_allow_youtube: 86400, approve_update: 86400 };

// What loosens protection needs a fresh check (same list as the database's
// private.command_is_sensitive) and is never queued offline.
export const SENSITIVE = new Set(['pause', 'set_strictness', 'add_allow', 'uninstall_token', 'reset_password', 'approve_unblock', 'set_allow_youtube', 'approve_update']);
export const opIsSensitive = (op) => (op.t === 'cmd' && SENSITIVE.has(op.kind)) || (op.t === 'decide' && op.approve);

export async function runOp(op) {
  switch (op.t) {
    case 'cmd': {
      const ttl = TTL[op.kind] ?? 600;
      const s = await signed(op.device, op.kind, op.payload, ttl);
      return check(await sb.rpc('issue_command', {
        p_device: op.device, p_kind: op.kind, p_payload: op.payload,
        p_expires_ms: s.expiresMs, p_nonce: s.nonce, p_signature: s.signature,
      }));
    }
    case 'decide': {
      // The device needs the request's device id to check the signature.
      const req = check(await sb.from('unblock_requests').select('device_id').eq('id', op.id).single());
      const kind = op.approve ? 'approve_unblock' : 'deny_unblock';
      const s = await signed(req.device_id, kind, { minutes: op.minutes, request_id: op.id }, 1800);
      return check(await sb.rpc('decide_unblock_request', {
        p_id: op.id, p_approve: op.approve, p_minutes: op.minutes,
        p_expires_ms: s.expiresMs, p_nonce: s.nonce, p_signature: s.signature,
      }));
    }
    case 'quote_add':
      // Older queued ops name a device; the server maps it to its person.
      return check(await sb.from('quotes').insert(op.person
        ? { person_id: op.person, partner_id: op.partner, text: op.text, author: op.author }
        : { device_id: op.device, partner_id: op.partner, text: op.text, author: op.author }));
    case 'quote_edit':
      return check(await sb.from('quotes').update({ text: op.text, author: op.author }).eq('id', op.id));
    case 'quote_del':
      return check(await sb.from('quotes').delete().eq('id', op.id));
    case 'verse_add':
      return check(await sb.from('verse_picks').insert({
        ...(op.person ? { person_id: op.person } : { device_id: op.device }), partner_id: op.partner, book: op.book, chapter: op.chapter,
        verse_start: op.verse_start, verse_end: op.verse_end ?? null,
      }));
    case 'verse_del':
      return check(await sb.from('verse_picks').delete().eq('id', op.id));
    default:
      throw new Error(`unknown op ${op.t}`);
  }
}

export const queue = createQueue({ storage: globalThis.localStorage, send: runOp });

// Send now, or queue it if the phone is offline. Returns 'sent' | 'queued'.
// Sensitive ones need a fresh check now, so they are never queued.
export async function act(op, label) {
  const offlineError = () => new Error(`You're offline. "${label}" needs a connection: try again when you have signal.`);
  if (typeof navigator !== 'undefined' && navigator.onLine === false) {
    if (opIsSensitive(op)) throw offlineError();
    queue.add(op, label);
    return 'queued';
  }
  try {
    await runOp(op);
    return 'sent';
  } catch (e) {
    if (isNetworkError(e)) {
      if (opIsSensitive(op)) throw offlineError();
      queue.add(op, label);
      return 'queued';
    }
    throw e;
  }
}

// Secret-bearing commands: the secret is made and shown here, only its
// Argon2id hash is sent. Valid for 24 h on the device.
export async function makeSecretCommand(deviceId, kind) {
  const secret = kind === 'uninstall_token' ? makeUninstallToken() : makeTempPassword();
  const hash = await argon2idPhc(secret, argon2id);
  const expires_at_ms = Date.now() + 24 * 3600 * 1000;
  const status = await act({ t: 'cmd', device: deviceId, kind, payload: { hash, expires_at_ms } },
    kind === 'uninstall_token' ? 'Uninstall token' : 'Password reset');
  return { secret, status, expires_at_ms };
}
