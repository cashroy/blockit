// block it. online features (optional): the same Supabase project, device
// flow and partner pairing as the PC (blockit-service win/cloud.rs).
//
// What goes up: event kinds, block categories, counts and times, the app
// name "Chrome" and the device name. Never a URL, page text or a picture.
// Partner commands are checked by the PC's own Rust code (signature, expiry,
// sequence, replay) before anything is applied.

import { loadSettings, saveSettings, logEvent } from './store.js';

export const PROJECT = {
  url: 'https://xpjfgvqxryvtzpinhrbs.supabase.co',
  key: 'sb_publishable_B11lqvZ44G75gcZyuLrOQQ_A03glsYZ',
};
const HEARTBEAT_MS = 5 * 60_000;
const PAIRING_CHECKIN_MS = 30_000;
/** S26: while an unblock request waits, check in this often (no live socket here). */
const ASKING_MS = 10 * 60_000;

let deps = null;
let running = null;

export function init(d) {
  deps = d;
}

async function creds() {
  return (await chrome.storage.local.get('cloud')).cloud ?? null;
}
async function saveCreds(c) {
  await chrome.storage.local.set({ cloud: c });
}

async function http(path, { token, body, method = 'POST', prefer } = {}) {
  const h = { apikey: PROJECT.key, 'Content-Type': 'application/json' };
  if (token) h.Authorization = 'Bearer ' + token;
  if (prefer) h.Prefer = prefer;
  const r = await fetch(PROJECT.url + path, { method, headers: h, body: body === undefined ? undefined : JSON.stringify(body) });
  const text = await r.text();
  if (!r.ok) {
    let msg = text;
    try {
      msg = JSON.parse(text).message ?? JSON.parse(text).msg ?? text;
    } catch {}
    const e = new Error(`server said ${r.status}: ${String(msg).slice(0, 160)}`);
    e.status = r.status;
    throw e;
  }
  return text ? JSON.parse(text) : null;
}

function keep(c, t) {
  c.access_token = t.access_token;
  c.refresh_token = t.refresh_token;
  c.expires_at = Date.now() + (t.expires_in ?? 3600) * 1000;
  c.user_id = t.user?.id ?? c.user_id;
}

async function token(c) {
  if (c.access_token && c.expires_at - Date.now() > 60_000) return c.access_token;
  try {
    keep(c, await http('/auth/v1/token?grant_type=refresh_token', { body: { refresh_token: c.refresh_token } }));
  } catch (e) {
    if (e.status === 400 || e.status === 401) c.lost = true;
    await saveCreds(c);
    throw e;
  }
  c.lost = false;
  await saveCreds(c);
  return c.access_token;
}

const rpc = async (c, name, args = {}) => http('/rest/v1/rpc/' + name, { token: await token(c), body: args });

function b64(bytes) {
  let s = '';
  for (const b of bytes) s += String.fromCharCode(b);
  return btoa(s);
}

/** Turn online features on: an anonymous account and a registered device. */
export async function enable(name, mode) {
  let c = (await creds()) ?? {};
  if (!c.refresh_token) {
    const t = await http('/auth/v1/signup', { body: { data: {} } });
    c = { on: true };
    keep(c, t);
  }
  c.on = true;
  if (!c.device_id) {
    c.seed ??= b64(crypto.getRandomValues(new Uint8Array(32)));
    const e = await deps.engine();
    const k = e.call({ op: 'device_key', seed: c.seed });
    if (k.error) throw new Error(k.error);
    const clean = String(name || 'Chromebook').replace(/[^\p{L}\p{N} '._-]/gu, '').trim().slice(0, 40) || 'Chromebook';
    c.device_id = await rpc(c, 'register_device', {
      p_name: clean,
      p_platform: 'chromeos',
      p_mode: mode,
      p_public_key: k.public,
      p_app_version: deps.version,
    });
    c.last_seq = 0;
    c.used = [];
    c.cursor = Date.now();
  }
  await saveCreds(c);
  await tick(true);
  return { ok: true, ...(await view()) };
}

/** Turn online features off (the account stays, so turning on again keeps partners). */
export async function disable() {
  const c = await creds();
  if (!c?.on) return { ok: true };
  await logEvent({ kind: 'remote_off' });
  await upload(c).catch(() => {});
  c.on = false;
  await saveCreds(c);
  return { ok: true };
}

export async function pairingCode() {
  const c = await creds();
  if (!c?.on) throw new Error('Turn online features on first.');
  const v = await rpc(c, 'create_pairing_code');
  const code = (Array.isArray(v) ? v[0] : v)?.code;
  if (!code) throw new Error('No pairing code came back.');
  c.pairing_until = Date.now() + 600_000;
  await saveCreds(c);
  return { code, expires_at_ms: Date.now() + 600_000 };
}

export async function setMode(mode) {
  const c = await creds();
  if (c?.on && c.device_id) await rpc(c, 'device_set_mode', { p_mode: mode }).catch(() => {});
}

export async function view() {
  const c = await creds();
  return {
    on: !!c?.on,
    registered: !!c?.device_id,
    lost: !!c?.lost,
    partners: c?.partners ?? [],
    last_checkin_ms: c?.last_checkin_ms ?? null,
    problem: c?.problem ?? null,
  };
}

/** Send queued events now (before the extension removes itself). */
export async function flush() {
  const c = await creds();
  if (c?.on && c.device_id) await upload(c);
}

/** Something to tell partners: check in soon. */
export function kick() {
  creds().then((c) => {
    if (c?.on) {
      c.next_checkin = 0;
      saveCreds(c);
    }
  });
}

/** Called every 30 s by the worker's alarm. */
export function tick(force = false) {
  running ??= step(force).finally(() => (running = null));
  return running;
}

async function step(force) {
  const c = await creds();
  if (!c?.on || !c.device_id) return;
  const now = Date.now();
  if (!force && now < (c.next_checkin ?? 0)) return;
  try {
    const k = await rpc(c, 'device_checkin', { p_app_version: deps.version });
    c.problem = null;
    c.last_checkin_ms = now;
    c.partners = (k.partners ?? []).map((p) => ({ name: p.display_name, role: p.role }));
    const pairing = (c.pairing_until ?? 0) > now || (c.asking_until ?? 0) > now;
    c.next_checkin = now + (pairing ? PAIRING_CHECKIN_MS : HEARTBEAT_MS);
    await saveCreds(c);
    await upload(c);
    await withdraw(c);
    if (k.pending > 0 || force || now > (c.next_poll ?? 0)) await poll(c);
  } catch (e) {
    c.problem = String(e.message ?? e);
    c.next_checkin = now + 60_000;
    await saveCreds(c);
  }
}

async function upload(c) {
  const { queue } = await chrome.storage.local.get('queue');
  if (!queue?.length) return;
  const rows = queue.map((e) => ({
    device_id: c.device_id,
    kind: e.kind,
    detail: e.detail ?? null,
    category: e.category ?? null,
    app_name: e.category ? 'Chrome' : null,
    domain: null,
    count: e.count ?? 1,
    occurred_at: new Date(e.at).toISOString(),
  }));
  for (let i = 0; i < rows.length; i += 200) {
    try {
      await http('/rest/v1/device_events', { token: await token(c), body: rows.slice(i, i + 200), prefer: 'return=minimal' });
    } catch (e) {
      // A row the server refuses would block every later upload (as on the PC).
      if (!(e.status >= 400 && e.status < 500 && e.status !== 401 && e.status !== 429)) throw e;
    }
  }
  const left = ((await chrome.storage.local.get('queue')).queue ?? []).slice(queue.length);
  await chrome.storage.local.set({ queue: left });
}

/**
 * S26: send an unblock request ("Ask a parent" on the card). The row holds
 * the app ("Chrome"), the site's host and the category: never the URL, a
 * title or page text. Returns the request id.
 */
export async function ask({ category, domain }) {
  const c = await creds();
  if (!c?.on || !c.device_id) throw new Error('Online features are off.');
  if (!(c.partners ?? []).length) throw new Error('No partner is paired yet.');
  const host = /^[a-z0-9.-]{1,253}$/.test(domain ?? '') ? domain : null;
  const rows = await http('/rest/v1/unblock_requests?select=id', {
    token: await token(c),
    body: { device_id: c.device_id, app_name: 'Chrome', domain: host, category },
    prefer: 'return=representation',
  });
  const id = rows?.[0]?.id;
  if (!id) throw new Error('No request id came back.');
  c.sent = [...(c.sent ?? []), id].slice(-100);
  c.asking_until = Date.now() + ASKING_MS;
  c.next_checkin = 0;
  await saveCreds(c);
  return id;
}

/**
 * S25 shape: withdraw sent requests whose card went (let off, closed, moved
 * on, or the browser restarted), so the partner's phone stops offering an
 * approval nobody waits for.
 */
async function withdraw(c) {
  const sent = c.sent ?? [];
  if (!sent.length) return;
  const keep = (await deps.waiting()).filter((id) => sent.includes(id));
  if (keep.length === sent.length) return;
  try {
    await rpc(c, 'device_withdraw_unblocks', { p_keep: keep });
  } catch (e) {
    // Refused (e.g. a server without S25): don't retry forever.
    if (!(e.status >= 400 && e.status < 500 && e.status !== 401 && e.status !== 429)) throw e;
  }
  c.sent = keep;
  await saveCreds(c);
}

async function poll(c) {
  c.next_poll = Date.now() + HEARTBEAT_MS;
  const p = await rpc(c, 'device_pending_commands');
  const e = await deps.engine();
  for (const cmd of p.commands ?? []) {
    c.used = (c.used ?? []).filter((u) => u.expires_at_ms > p.now_ms);
    const d = e.call({
      op: 'command',
      cmd,
      device_id: c.device_id,
      last_seq: c.last_seq ?? 0,
      now_ms: p.now_ms,
      keys: p.keys ?? {},
      used: c.used,
    });
    let status = 'rejected';
    let result = d.reason ?? 'rejected';
    if (d.decision === 'ack_again') {
      status = 'applied';
      result = 'already applied';
    } else if (d.decision === 'apply') {
      const why = await apply(d.action);
      if (!why) {
        status = 'applied';
        result = 'ok';
        c.last_seq = Math.max(c.last_seq ?? 0, cmd.seq);
        if (cmd.nonce) c.used.push({ nonce: cmd.nonce, expires_at_ms: cmd.expires_at_ms });
      } else {
        result = why;
      }
    }
    await saveCreds(c);
    await rpc(c, 'ack_command', { p_id: cmd.id, p_status: status, p_result: result }).catch(() => {});
  }
  await saveCreds(c);
}

/** Apply a checked partner command; answers why not, or null. */
async function apply(a) {
  const s = await loadSettings();
  switch (a.kind) {
    case 'pause':
      s.paused_until = Date.now() + Math.min(Math.max(a.minutes, 1), 24 * 60) * 60_000;
      await logEvent({ kind: 'paused' });
      break;
    case 'resume':
      s.paused_until = 0;
      await logEvent({ kind: 'resumed' });
      break;
    case 'set_strictness':
      if (!['relaxed', 'standard', 'strict'].includes(a.strictness)) return 'unknown strictness';
      s.strictness = a.strictness;
      break;
    case 'add_allow':
      if (!a.domain) return 'apps are not used on a Chromebook';
      if (!s.allow.includes(a.domain)) s.allow.push(a.domain);
      break;
    case 'reset_password':
      // A temporary password from the partner (Argon2id, checked by the engine).
      s.password_hash = a.hash;
      await logEvent({ kind: 'password_reset' });
      break;
    case 'uninstall_token':
      // One use, until it expires: "Remove block it." in the popup takes it.
      await chrome.storage.local.set({ uninstall_token: { hash: a.hash, expires_at_ms: a.expires_at_ms } });
      return null;
    case 'approve_unblock':
      // Lets off only the card that asked, if it still waits; else nothing.
      await deps.answer(a.request_id, true, Math.min(Math.max(a.minutes, 1), 240));
      return null;
    case 'deny_unblock':
      await deps.answer(a.request_id, false, 0);
      return null;
    default:
      return 'not on Chromebook yet';
  }
  await saveSettings(s);
  deps.offscreenReset?.();
  return null;
}
