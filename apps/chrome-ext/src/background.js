// block it. for Chromebook: the service worker.
//
// It owns the settings, the per-tab state, the text and URL checks (the PC's
// Rust code as WebAssembly, see engine.js) and the screen captures, which go
// to the offscreen page (offscreen.js) for the image models. Nothing it sees
// is stored or sent: only counts per category (cloud.js).

import { Engine } from './engine.js';
import * as cloud from './cloud.js';
import { loadSettings, saveSettings, bump, today, logEvent } from './store.js';
import { checkChromebook, isNewer, CHECK_EVERY_MS } from './update.js';

const VERSION = chrome.runtime.getManifest().version;
/** captureVisibleTab allows 2 calls a second; we stay well under. */
const MIN_CAPTURE_GAP_MS = 1000;
/** Wait for the page to settle after a change before looking. */
const SETTLE_MS = 450;
/** Free the image models when nothing was scanned for this long. */
// The models live in a worker that stops 5 s after the last crop (S26),
// so the page itself is small; closing it after 30 s idle frees the rest.
// (S20: closing the page freed ORT about 30 s later.)
const OFFSCREEN_IDLE_MS = 30_000;
/** Text rescan while a page stays in front (chat, endless feeds). */
const TEXT_RESCAN_MS = 10_000;

// ------------------------------------------------------------------ engine

let enginePromise = null;
function engine() {
  enginePromise ??= fetch(chrome.runtime.getURL('blockit.wasm'))
    .then((r) => r.arrayBuffer())
    .then((b) => Engine.load(b));
  return enginePromise;
}

// --------------------------------------------------------------- tab state
// storage.session survives the worker being stopped, not a browser restart.

async function tabs() {
  return (await chrome.storage.session.get('tabs')).tabs ?? {};
}
async function setTab(id, f) {
  const all = await tabs();
  const t = f(all[id] ?? {});
  if (t) all[id] = t;
  else delete all[id];
  await chrome.storage.session.set({ tabs: all });
  return t;
}

function hostOf(url) {
  try {
    return new URL(url).hostname.replace(/^www\./, '');
  } catch {
    return '';
  }
}

function allowed(s, url) {
  const h = hostOf(url);
  return !!h && s.allow.some((d) => h === d || h.endsWith('.' + d));
}

const paused = (s) => s.paused_until > Date.now();

/** This page is let off ("This is wrong", or a partner's timed approval). */
const passes = (t, url) => !!t.pass && t.pass === url && !(t.pass_until && t.pass_until <= Date.now());

// ------------------------------------------------------------------- block

/**
 * Cover a tab. `hit` = {category, score}. `whole`: the page itself never
 * shows (a URL hit): the tab goes to the card page. Else the card is laid
 * over the page by content.js.
 */
// Several tab events can arrive for one navigation: count a block once.
const lastBlock = new Map();

async function block(tabId, url, hit, whole) {
  const prev = lastBlock.get(tabId);
  const dup = prev && prev.url === url && Date.now() - prev.at < 5000;
  lastBlock.set(tabId, { url, at: Date.now() });
  const already = (await tabs())[tabId]?.blocked;
  await setTab(tabId, (t) => ({ ...t, blocked: { category: hit.category, url }, pass: null, pass_until: 0, asked: null }));
  if (!dup && (!already || already.url !== url)) {
    await bump(hit.category);
    await logEvent({ kind: 'block', category: hit.category });
    cloud.kick();
  }
  const q = new URLSearchParams({ cat: hit.category, tab: String(tabId) });
  if (whole) {
    q.set('page', '1');
    await chrome.tabs.update(tabId, { url: chrome.runtime.getURL('card.html') + '?' + q });
  } else {
    chrome.tabs.sendMessage(tabId, { t: 'cover', cat: hit.category, q: q.toString() }).catch(() =>
      // No content script (it hasn't loaded): cover the whole tab.
      chrome.tabs.update(tabId, { url: chrome.runtime.getURL('card.html') + '?' + q + '&page=1' }),
    );
  }
}

// ------------------------------------------------------------- URL / title

async function checkUrl(tabId, url, title) {
  if (!/^https?:/.test(url ?? '')) return false;
  const s = await loadSettings();
  const t = (await tabs())[tabId] ?? {};
  if (passes(t, url)) return false;
  if (t.pass) await setTab(tabId, (x) => ({ ...x, pass: null, pass_until: 0 }));
  const e = await engine();
  const u = e.call({ op: 'url', url, strictness: s.strictness, allowed: allowed(s, url) });
  // A listed domain blocks even while paused or allowlisted (as on the PC).
  if (u.hit && (u.listed || !paused(s))) {
    await block(tabId, url, u.hit, true);
    return true;
  }
  if (paused(s) || allowed(s, url) || !title) return false;
  const ti = e.call({ op: 'title', title, strictness: s.strictness });
  if (ti.hit) {
    await block(tabId, url, ti.hit, false);
    return true;
  }
  return false;
}

chrome.tabs.onUpdated.addListener(async (tabId, info, tab) => {
  if (info.url) {
    const t = (await tabs())[tabId];
    if (t?.blocked && t.blocked.url !== info.url && !info.url.startsWith(chrome.runtime.getURL(''))) {
      await setTab(tabId, (x) => ({ ...x, blocked: null, asked: null }));
      if (t.asked) cloud.kick();
      offscreenSend({ t: 'reset', key: String(tabId) });
    }
  }
  if (info.url || info.title) {
    if (await checkUrl(tabId, tab.url, tab.title)) return;
  }
  if (info.status === 'complete' && tab.active) want(tabId, true);
});

chrome.tabs.onActivated.addListener(({ tabId }) => want(tabId, true));
chrome.windows.onFocusChanged.addListener(async (w) => {
  if (w === chrome.windows.WINDOW_ID_NONE) return;
  const [tab] = await chrome.tabs.query({ active: true, windowId: w });
  if (tab) want(tab.id, true);
});
chrome.tabs.onRemoved.addListener(async (id) => {
  const t = (await tabs())[id];
  await setTab(id, () => null);
  if (t?.asked) cloud.kick();
  offscreenSend({ t: 'reset', key: String(id) });
});

// ----------------------------------------------------------------- capture
// One capture at a time, only for the tab in front, only after something
// changed (navigation, tab switch, scroll, new images, a playing video), and
// never for a tab that is covered (our own card would be scanned).

let wantTab = null;
let wantFull = false;
let timer = null;
let busy = false;
let lastCapture = 0;
let lastScanAt = 0;

function want(tabId, full = false) {
  wantTab = tabId;
  wantFull ||= full;
  if (timer) return;
  const wait = Math.max(SETTLE_MS, lastCapture + MIN_CAPTURE_GAP_MS - Date.now());
  timer = setTimeout(() => {
    timer = null;
    capture().catch(() => {});
  }, wait);
}

async function capture() {
  if (busy) return want(wantTab);
  const s = await loadSettings();
  if (!s.scan_images || paused(s)) return;
  const [tab] = await chrome.tabs.query({ active: true, lastFocusedWindow: true });
  if (!tab || tab.id !== wantTab || !/^https?:/.test(tab.url ?? '')) return;
  const st = (await tabs())[tab.id] ?? {};
  if (st.blocked || passes(st, tab.url) || allowed(s, tab.url)) return;
  busy = true;
  const full = wantFull;
  wantFull = false;
  try {
    lastCapture = Date.now();
    // JPEG keeps the hand-over small; quality 85 moves model scores by
    // about 0.01 (see docs/CHROMEBOOK.md).
    const dataUrl = await chrome.tabs.captureVisibleTab(tab.windowId, { format: 'jpeg', quality: 85 });
    await ensureOffscreen();
    lastScanAt = Date.now();
    const r = await offscreenSend({
      t: 'scan',
      dataUrl,
      key: String(tab.id),
      strictness: s.strictness,
      full,
    });
    if (r?.block) {
      // Still the same page in front?
      const [now] = await chrome.tabs.query({ active: true, lastFocusedWindow: true });
      if (now?.id === tab.id && now.url === tab.url) {
        await block(tab.id, tab.url, { category: 'explicit_image', score: r.score }, false);
      }
    } else if (r?.more) {
      want(tab.id); // crops left for an idle tick
    }
  } finally {
    busy = false;
  }
}

// --------------------------------------------------------------- offscreen

let creating = null;
async function ensureOffscreen() {
  if (await chrome.offscreen.hasDocument()) return;
  creating ??= chrome.offscreen
    .createDocument({
      url: 'offscreen.html',
      reasons: ['WORKERS'],
      justification: 'Runs the on-device image models (ONNX Runtime Web, WebAssembly).',
    })
    .finally(() => (creating = null));
  await creating;
}

async function offscreenSend(msg) {
  if (msg.t !== 'scan' && !(await chrome.offscreen.hasDocument())) return null;
  return chrome.runtime.sendMessage({ to: 'offscreen', ...msg }).catch(() => null);
}

// ------------------------------------------------------------------ alarms

chrome.alarms.create('tick', { periodInMinutes: 0.5 });
chrome.alarms.onAlarm.addListener(async (a) => {
  if (a.name !== 'tick') return;
  if (Date.now() - lastScanAt > OFFSCREEN_IDLE_MS && (await chrome.offscreen.hasDocument())) {
    await chrome.offscreen.closeDocument().catch(() => {});
  }
  const s = await loadSettings();
  if (s.paused_until && !paused(s)) {
    s.paused_until = 0;
    await saveSettings(s);
    await logEvent({ kind: 'resumed' });
  }
  await recheckPasses();
  await cloud.tick();
});

/** S26: a partner's timed pass ran out: look at that page again. */
async function recheckPasses() {
  for (const [id, t] of Object.entries(await tabs())) {
    if (!t.pass || !t.pass_until || t.pass_until > Date.now()) continue;
    await setTab(id, (x) => ({ ...x, pass: null, pass_until: 0 }));
    const tab = await chrome.tabs.get(Number(id)).catch(() => null);
    if (!tab) continue;
    if (!(await checkUrl(tab.id, tab.url, tab.title))) {
      chrome.tabs.sendMessage(tab.id, { t: 'recheck' }).catch(() => {});
      if (tab.active) want(tab.id, true);
    }
  }
}

/** Let a blocked tab's page show again (pass: until it changes, or till `until`). */
async function letOff(id, url, page, until = 0) {
  await setTab(id, (x) => ({ ...x, blocked: null, asked: null, pass: url, pass_until: until }));
  await offscreenSend({ t: 'reset', key: String(id) });
  if (page) await chrome.tabs.update(Number(id), { url });
  else chrome.tabs.sendMessage(Number(id), { t: 'uncover' }).catch(() => {});
}

/** S26: a partner answered an unblock request (approve_unblock / deny_unblock). */
async function answer(requestId, approved, minutes) {
  for (const [id, t] of Object.entries(await tabs())) {
    if (t.asked?.id !== requestId || !t.blocked || t.blocked.url !== t.asked.url) continue;
    if (approved) {
      await letOff(id, t.blocked.url, t.asked.page, Date.now() + minutes * 60_000);
      await logEvent({ kind: 'unblock_request', detail: 'approved' }, false);
    } else {
      await setTab(id, (x) => ({ ...x, asked: { ...x.asked, denied: true } }));
      chrome.runtime.sendMessage({ t: 'answered', tab: String(id), approved: false }).catch(() => {});
    }
  }
}

/** S26: requests whose card still waits (cloud.js withdraws the rest). */
async function waiting() {
  return Object.values(await tabs())
    .filter((t) => t.asked && !t.asked.denied && t.blocked && t.blocked.url === t.asked.url)
    .map((t) => t.asked.id);
}

// S21: newer release check (once a day; the first a few minutes after start).
// Created only when missing: re-creating on every worker start would reset it.
chrome.alarms.get('update').then((a) => a || chrome.alarms.create('update', { delayInMinutes: 3, periodInMinutes: 60 }));
chrome.alarms.onAlarm.addListener((a) => {
  if (a.name === 'update') checkUpdate().catch(() => {});
});

/** Chrome adds update_url to a copy from the Web Store, which updates itself. */
const FROM_STORE = 'update_url' in chrome.runtime.getManifest();

/** The newer release found, if it is still newer than this build. */
async function pendingUpdate() {
  if (FROM_STORE) return null;
  const { update } = await chrome.storage.local.get('update');
  const l = update?.latest;
  return l && isNewer(l.version, VERSION) ? l : null;
}

async function showUpdateBadge() {
  const l = await pendingUpdate();
  await chrome.action.setBadgeBackgroundColor({ color: '#e10600' });
  await chrome.action.setBadgeText({ text: l ? '↑' : '' });
  await chrome.action.setTitle({ title: l ? `block it. (${l.version} is out: open for the steps)` : 'block it.' });
}

async function checkUpdate() {
  if (FROM_STORE) return showUpdateBadge();
  const { update } = await chrome.storage.local.get('update');
  const now = Date.now();
  if (update?.checked && now >= update.checked && now - update.checked < CHECK_EVERY_MS) return showUpdateBadge();
  const latest = await checkChromebook(VERSION); // throws when offline: next hour
  await chrome.storage.local.set({ update: { checked: now, latest } });
  await showUpdateBadge();
}
showUpdateBadge().catch(() => {});

chrome.runtime.onStartup.addListener(() => logEvent({ kind: 'service_start', detail: 'clean' }));
chrome.runtime.onInstalled.addListener(async (d) => {
  if (d.reason === 'install') chrome.tabs.create({ url: chrome.runtime.getURL('popup.html?welcome=1') });
  // Cover tabs that were open before the extension came (no content script).
  for (const t of await chrome.tabs.query({ url: ['http://*/*', 'https://*/*'] })) {
    checkUrl(t.id, t.url, t.title);
    chrome.scripting?.executeScript?.({ target: { tabId: t.id }, files: ['content.js'] }).catch(() => {});
  }
});

// ---------------------------------------------------------------- messages

const handlers = {
  // content.js: visible page text.
  async text(m, sender) {
    const tab = sender.tab;
    if (!tab) return null;
    const s = await loadSettings();
    const st = (await tabs())[tab.id] ?? {};
    if (paused(s) || allowed(s, tab.url) || passes(st, tab.url) || st.blocked) return { decision: 'clean' };
    const e = await engine();
    const r = e.call({ op: 'text', text: m.text.slice(0, 20000), strictness: s.strictness });
    if (r.decision === 'block') {
      await block(tab.id, tab.url, r.hit, false);
      return { decision: 'block' };
    }
    if (r.decision === 'blur') await bump('blurred_words', r.words.length, false);
    return { decision: r.decision, words: r.words ?? [], rescan: TEXT_RESCAN_MS };
  },
  // content.js: something on screen changed.
  async changed(m, sender) {
    if (sender.tab?.active) want(sender.tab.id, !!m.full);
    return null;
  },
  // card.js
  async card(m, sender) {
    const id = Number(m.tab) || sender.tab?.id;
    const t = (await tabs())[id] ?? {};
    const s = await loadSettings();
    const e = await engine();
    const c = await cloud.view();
    return {
      mode: s.mode,
      hasPassword: !!s.password_hash,
      canAsk: c.on && c.registered && c.partners.length > 0,
      asked: t.asked && t.blocked && t.asked.url === t.blocked.url ? (t.asked.denied ? 'denied' : 'sent') : null,
      quotes: e.call({ op: 'quotes' }).quotes,
      url: t.blocked?.url,
    };
  },
  async getMeOut(m, sender) {
    const id = Number(m.tab) || sender.tab?.id;
    const tab = await chrome.tabs.get(id).catch(() => null);
    if (!tab) return null;
    const others = await chrome.tabs.query({ windowId: tab.windowId });
    if (others.length <= 1) await chrome.tabs.create({ windowId: tab.windowId, url: 'chrome://newtab' });
    await chrome.tabs.remove(id);
    return null;
  },
  // "This is wrong": self mode lets this page off until it changes; parent
  // mode needs the password (the parent types it).
  async wrong(m, sender) {
    const id = Number(m.tab) || sender.tab?.id;
    const s = await loadSettings();
    if (s.mode === 'parent') {
      const ok = s.password_hash && (await engine()).call({ op: 'verify_password', password: m.password ?? '', hash: s.password_hash }).ok;
      if (!ok) return { ok: false, why: s.password_hash ? 'That password is not right.' : 'Ask your parent to set a password first.' };
    }
    const t = (await tabs())[id] ?? {};
    const url = t.blocked?.url;
    if (!url) return { ok: false, why: 'This page has moved on.' };
    // Listed adult sites can't be let off (as on the PC).
    const u = (await engine()).call({ op: 'url', url, strictness: s.strictness });
    if (u.listed) return { ok: false, why: 'This site is on the block list, so it stays blocked.' };
    await letOff(id, url, m.page);
    await logEvent({ kind: 'unblock_request', detail: 'self' }, false);
    return { ok: true };
  },
  // S26, Parent mode: "Ask a parent" sends an unblock request to the
  // partners' phones; the card stays until they approve (a timed pass).
  async ask(m, sender) {
    const id = Number(m.tab) || sender.tab?.id;
    const s = await loadSettings();
    const t = (await tabs())[id] ?? {};
    const url = t.blocked?.url;
    if (!url) return { ok: false, why: 'This page has moved on.' };
    if (t.asked?.url === url && !t.asked.denied) return { ok: true };
    const u = (await engine()).call({ op: 'url', url, strictness: s.strictness });
    if (u.listed) return { ok: false, why: 'This site is on the block list, so it stays blocked.' };
    try {
      const rid = await cloud.ask({ category: t.blocked.category, domain: hostOf(url) });
      await setTab(id, (x) => ({ ...x, asked: { id: rid, url, page: !!m.page } }));
      return { ok: true };
    } catch (e) {
      return { ok: false, why: String(e.message ?? e) };
    }
  },
  async struggling() {
    const s = await loadSettings();
    await bump('struggling', 1, false);
    if (s.struggling_notice) {
      await logEvent({ kind: 'struggling' });
      cloud.kick();
    }
    return null;
  },

  // popup.js
  async status() {
    const s = await loadSettings();
    const st = (await chrome.storage.local.get('stats')).stats;
    return {
      version: VERSION,
      settings: { ...s, password_hash: undefined, hasPassword: !!s.password_hash },
      today: st?.day === today() ? st.counts : {},
      total: st?.total ?? {},
      cloud: await cloud.view(),
      update: await pendingUpdate(),
    };
  },
  async setPassword(m) {
    const s = await loadSettings();
    const e = await engine();
    if (s.password_hash && !e.call({ op: 'verify_password', password: m.old ?? '', hash: s.password_hash }).ok) {
      return { ok: false, why: 'The current password is not right.' };
    }
    if ((m.password ?? '').length < 4) return { ok: false, why: 'Use at least 4 characters.' };
    s.password_hash = e.call({ op: 'hash_password', password: m.password }).hash;
    await saveSettings(s);
    await logEvent({ kind: 'password_changed' });
    return { ok: true };
  },
  async change(m) {
    const s = await loadSettings();
    const e = await engine();
    const loosens = m.what === 'pause' || m.what === 'allow' || (m.what === 'strictness' && m.value === 'relaxed') || m.what === 'mode';
    if (s.password_hash && (loosens || s.mode === 'parent')) {
      if (!e.call({ op: 'verify_password', password: m.password ?? '', hash: s.password_hash }).ok) {
        return { ok: false, why: 'That password is not right.' };
      }
    }
    if (m.what === 'pause') {
      s.paused_until = Date.now() + Math.min(Math.max(Number(m.minutes) || 15, 1), 240) * 60_000;
      await logEvent({ kind: 'paused' });
    } else if (m.what === 'resume') {
      s.paused_until = 0;
      await logEvent({ kind: 'resumed' });
    } else if (m.what === 'strictness' && ['relaxed', 'standard', 'strict'].includes(m.value)) {
      s.strictness = m.value;
    } else if (m.what === 'mode' && ['self', 'parent'].includes(m.value)) {
      s.mode = m.value;
      cloud.setMode(m.value);
    } else if (m.what === 'struggling_notice') {
      s.struggling_notice = !!m.value;
    } else if (m.what === 'allow') {
      const h = hostOf('https://' + String(m.value).replace(/^https?:\/\//, ''));
      if (!h) return { ok: false, why: 'That is not a website.' };
      if (!s.allow.includes(h)) s.allow.push(h);
    } else if (m.what === 'unallow') {
      s.allow = s.allow.filter((d) => d !== m.value);
    } else {
      return { ok: false, why: 'Unknown change.' };
    }
    await saveSettings(s);
    cloud.kick();
    return { ok: true };
  },
  async online(m) {
    const s = await loadSettings();
    if (!m.on && s.password_hash) {
      const ok = (await engine()).call({ op: 'verify_password', password: m.password ?? '', hash: s.password_hash }).ok;
      if (!ok) return { ok: false, why: 'That password is not right.' };
    }
    try {
      return m.on ? await cloud.enable(m.name, s.mode) : await cloud.disable();
    } catch (e) {
      return { ok: false, why: String(e.message ?? e) };
    }
  },
  // S26: "Remove block it." The password, or a partner's uninstall token
  // (one use, until it expires), as on the PC. Family Link or the Admin
  // console is what really stops removal on a child's Chromebook.
  async remove(m) {
    const s = await loadSettings();
    const e = await engine();
    if (s.password_hash) {
      const proof = String(m.proof ?? '');
      const check = (password, hash) => e.call({ op: 'verify_password', password, hash }).ok;
      const { uninstall_token: tok } = await chrome.storage.local.get('uninstall_token');
      const byPassword = check(proof, s.password_hash);
      const byToken = !byPassword && tok?.expires_at_ms > Date.now() && check(proof.trim(), tok.hash);
      if (byToken) await chrome.storage.local.remove('uninstall_token');
      else if (!byPassword) {
        await logEvent({ kind: 'uninstall_refused' });
        cloud.kick();
        return { ok: false, why: 'That password or token is not right, or the token was used or has expired.' };
      }
    }
    await logEvent({ kind: 'uninstall_started' });
    await cloud.flush().catch(() => {});
    chrome.management.uninstallSelf({ showConfirmDialog: false });
    return { ok: true };
  },
  async pairingCode() {
    try {
      return { ok: true, ...(await cloud.pairingCode()) };
    } catch (e) {
      return { ok: false, why: String(e.message ?? e) };
    }
  },
};

chrome.runtime.onMessage.addListener((m, sender, reply) => {
  if (m?.to === 'offscreen') return false;
  const h = handlers[m?.t];
  if (!h) return false;
  h(m, sender).then(reply, (e) => reply({ ok: false, why: String(e?.message ?? e) }));
  return true;
});

// cloud.js applies partner commands through these.
cloud.init({ engine, version: VERSION, offscreenReset: () => offscreenSend({ t: 'reset' }), answer, waiting });
