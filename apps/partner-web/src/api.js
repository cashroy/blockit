// Everything the website asks of Supabase. Uses the publishable key only;
// RLS and the S12–S14 functions do the guarding.

import { createClient } from '@supabase/supabase-js';
import { argon2id } from 'hash-wasm';
import { startAuthentication, startRegistration } from '@simplewebauthn/browser';
import { SITE } from './site.gen.js';
import { argon2idPhc, makeRecoveryCode, makeTempPassword, makeUninstallToken, recoveryHash } from './secrets.js';
import { createQueue, isNetworkError } from './queue.js';

export const sb = createClient(SITE.supabaseUrl, SITE.supabasePublishableKey, {
  auth: { persistSession: true, autoRefreshToken: true, detectSessionInUrl: true, flowType: 'implicit' },
});

const appUrl = () => `${location.origin}/app/`;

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

// ---------------------------------------------------------- dashboard

export async function claimCode(code, displayName) {
  return check(await sb.rpc('claim_pairing_code', { p_code: code, p_display_name: displayName }));
}

export async function myDevices(userId) {
  const pairs = check(await sb.from('partnerships').select('device_id, role, display_name, paired_at').eq('partner_id', userId));
  if (!pairs.length) return [];
  const devices = check(await sb.from('devices')
    .select('id, name, platform, mode, app_version, verses_enabled, created_at, last_seen_at, silent_flagged_at')
    .in('id', pairs.map((p) => p.device_id)));
  return pairs.map((p) => ({ ...p, device: devices.find((d) => d.id === p.device_id) })).filter((p) => p.device);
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
export async function quotes(deviceId) {
  return check(await sb.from('quotes').select('id, text, author, updated_at').eq('device_id', deviceId).order('created_at'));
}
export async function versePicks(deviceId) {
  return check(await sb.from('verse_picks').select('id, book, chapter, verse_start, verse_end').eq('device_id', deviceId)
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
export async function renameMe(deviceId, userId, displayName) {
  return check(await sb.from('partnerships').update({ display_name: displayName }).eq('device_id', deviceId).eq('partner_id', userId));
}

// ------------------------------------------- writes that may be queued

// How long the device has to pick a command up (server rule: 30 s .. 7 days).
const TTL = { pause: 1800, resume: 1800, set_strictness: 86400, add_allow: 86400, uninstall_token: 86400, reset_password: 86400 };

export async function runOp(op) {
  switch (op.t) {
    case 'cmd':
      return check(await sb.rpc('issue_command', {
        p_device: op.device, p_kind: op.kind, p_payload: op.payload, p_ttl_secs: TTL[op.kind] ?? 600,
      }));
    case 'decide':
      return check(await sb.rpc('decide_unblock_request', { p_id: op.id, p_approve: op.approve, p_minutes: op.minutes }));
    case 'quote_add':
      return check(await sb.from('quotes').insert({ device_id: op.device, partner_id: op.partner, text: op.text, author: op.author }));
    case 'quote_edit':
      return check(await sb.from('quotes').update({ text: op.text, author: op.author }).eq('id', op.id));
    case 'quote_del':
      return check(await sb.from('quotes').delete().eq('id', op.id));
    case 'verse_add':
      return check(await sb.from('verse_picks').insert({
        device_id: op.device, partner_id: op.partner, book: op.book, chapter: op.chapter,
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
export async function act(op, label) {
  if (typeof navigator !== 'undefined' && navigator.onLine === false) {
    queue.add(op, label);
    return 'queued';
  }
  try {
    await runOp(op);
    return 'sent';
  } catch (e) {
    if (isNetworkError(e)) {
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
