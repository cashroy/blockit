// block it. app — settings UI. Every read and write goes to the service
// through the one Tauri command `service` (a UiToService request in, a
// ServiceToUi answer out). The page keeps a draft of the config; "Save"
// sends it back. Nothing is stored here.
"use strict";

const IDLE_LOCK_MS = 5 * 60 * 1000; // matches the service's UI_IDLE_LOCK_SECS

// ---------- talking to the service ----------

async function call(req) {
  const tauri = window.__TAURI__;
  if (!tauri) {
    // Opened as a plain page (design preview): pretend the service is down.
    return { type: "error", code: "internal", message: "Open this in the block it. app." };
  }
  try {
    return await tauri.core.invoke("service", { req });
  } catch (e) {
    return { type: "error", code: "internal", message: String(e) };
  }
}

const isErr = (r) => r && r.type === "error";
const strip = (r) => { const { type, ...rest } = r; return rest; };

// ---------- state ----------

let status = null;   // last Status
let saved = null;    // config as stored by the service
let draft = null;    // config being edited
let page = "home";
let idleTimer = 0;
let statusTimer = 0;

const clone = (x) => JSON.parse(JSON.stringify(x));
const dirty = () => saved && draft && JSON.stringify(saved) !== JSON.stringify(draft);

// ---------- tiny DOM helper ----------

function h(tag, attrs, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === undefined || v === null || v === false) continue;
    if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else if (k === "class") el.className = v;
    else if (v === true) el.setAttribute(k, "");
    else el.setAttribute(k, v);
  }
  for (const kid of kids.flat()) {
    if (kid === null || kid === undefined || kid === false) continue;
    el.append(kid instanceof Node ? kid : document.createTextNode(String(kid)));
  }
  return el;
}
const $ = (id) => document.getElementById(id);

function toast(text, bad) {
  const t = $("toast");
  t.textContent = text;
  t.className = bad ? "toast bad" : "toast";
  t.hidden = false;
  clearTimeout(toast.timer);
  toast.timer = setTimeout(() => { t.hidden = true; }, 3200);
}

// ---------- gate: connect / setup / unlock ----------

function showGate(view) {
  $("app").hidden = true;
  $("gate").hidden = false;
  $("setup").hidden = true;
  $("support").hidden = true;
  for (const v of ["busy", "unlock", "token", "down", "remove", "quotes"]) $("gate-" + v).hidden = v !== view;
  clearInterval(statusTimer);
  const focus = { unlock: "unlock-pw", token: "token-input", remove: "remove-pw" }[view];
  if (focus) setTimeout(() => $(focus).focus(), 30);
  if (view === "unlock") { paintGateVerses(); gateUpdate(); }
}

// Locked and an update is out: ask the partner instead of the password. It
// downloads while they decide, and the installer starts as soon as they
// allow it (that approval can update block it., not remove it).
const gateUpd = { waiting: false, started: false, error: "" };
async function gateUpdate() {
  await checkUpdate();
  const r = await call({ type: "get_status" });
  if (isErr(r)) return;
  status = strip(r);
  if (gateUpd.waiting) return paintGateUpdate();
  if (gateUpdAllowed()) gateUpd.error = "";
  paintGateUpdate();
}
function gateUpdAsk() {
  const a = status && status.update_ask;
  return a && update && a.version === update.version ? a : null;
}
const gateUpdAllowed = () => (gateUpdAsk()?.approved_until_ms ?? 0) > Date.now();
function paintGateUpdate() {
  const box = $("gate-update");
  box.hidden = !(update && update.can_install && status && status.paired && status.password_set);
  if (box.hidden) return;
  const allowed = gateUpdAllowed();
  const text = gateUpd.started ? "Installing. Windows or your Mac may ask for an administrator's OK."
    : allowed ? "Allowed. The update can be installed now."
      : gateUpd.waiting ? "Asked. Keep this open: it installs as soon as your partner allows it."
        : `block it. ${update.version} is out. Your partner can allow it from their phone.`;
  box.replaceChildren(h("div", { class: "stack" },
    h("p", {}, h("strong", {}, "Update available")), h("p", { class: "muted" }, text),
    gateUpd.error ? h("p", { class: "error", role: "alert" }, gateUpd.error) : null,
    gateUpd.started || (gateUpd.waiting && !gateUpd.error) ? null
      : h("button", { class: "btn wide", type: "button", onclick: allowed ? gateInstall : gateAsk },
        allowed ? "Install the update" : "Ask to update")));
}
async function gateAsk() {
  gateUpd.error = "";
  const r = await call({ type: "request_update", version: update.version });
  if (isErr(r)) { gateUpd.error = r.message; return paintGateUpdate(); }
  status = strip(r);
  if (upd.step === "idle") updateDownload();
  if (gateUpd.waiting) return paintGateUpdate();
  gateUpd.waiting = true;
  paintGateUpdate();
  while (gateUpd.waiting) {
    await new Promise((ok) => setTimeout(ok, 3000));
    if ($("gate").hidden) { gateUpd.waiting = false; break; } // unlocked: Home has its own banner
    const s = await call({ type: "get_status" });
    if (isErr(s)) continue;
    status = strip(s);
    if (gateUpdAllowed()) await gateInstall();
    // No answer for 30 minutes: stop waiting, they can ask again.
    else if (Date.now() - (gateUpdAsk()?.asked_ms ?? 0) > 30 * 60000) {
      gateUpd.waiting = false;
      gateUpd.error = "No answer yet. You can ask again.";
      paintGateUpdate();
    }
  }
}
async function gateInstall() {
  gateUpd.waiting = false;
  gateUpd.error = "";
  gateUpd.started = true;
  paintGateUpdate();
  try {
    if (upd.step === "idle") await updateDownload();
    while (upd.step === "downloading") await new Promise((ok) => setTimeout(ok, 300));
    if (upd.step !== "ready") throw upd.error || "The download failed.";
    await updateInvoke("update_install");
  } catch (e) {
    gateUpd.started = false;
    gateUpd.error = String(e);
    if (gateUpd.error.includes("Press Update")) upd.step = "idle";
    paintGateUpdate();
  }
}

// S15: the Bible-verse switch works without the password (owner decision).
async function paintGateVerses() {
  const b = $("gate-verses");
  const c = await call({ type: "get_content" });
  if (isErr(c)) return (b.hidden = true);
  b.hidden = false;
  b.textContent = c.verses ? "Bible verses are on · Turn off" : "Bible verses are off · Turn on";
  b.onclick = async () => {
    const r = await call({ type: "set_verses", on: !c.verses });
    if (isErr(r)) return toast(r.message, true);
    toast(c.verses ? "Verses are off." : "Verses are on.");
    paintGateVerses();
  };
}

// S15b: quotes while locked: check for new ones + the built-in pack choice.
$("gate-quotes-link").addEventListener("click", async () => {
  showGate("quotes");
  const c = await call({ type: "get_content" });
  if (isErr(c)) return $("gate-quotes-body").replaceChildren(h("p", { class: "error" }, c.message));
  $("gate-quotes-body").replaceChildren(partnerQuotesBox(strip(c), true), packBox(strip(c)));
});
$("gate-quotes-back").addEventListener("click", () => showGate("unlock"));

async function start() {
  showGate("busy");
  const r = await call({ type: "get_status" });
  if (isErr(r)) {
    $("down-message").textContent = r.message;
    return showGate("down");
  }
  status = strip(r);
  if (await forUninstall()) {
    // No password yet: nothing to confirm (the service approves it freely).
    const free = !status.password_set;
    $("remove-pw").closest("label").hidden = free;
    $("remove-pw").required = !free;
    $("remove-token").hidden = free;
    $("remove-confirm").textContent = free
      ? "No password is set yet, so no password is needed."
      : "Type your password to confirm.";
    return showGate("remove");
  }
  if (await forStruggling()) return openSupport({ fromCard: true });
  if (!status.password_set) return showSetup();
  if (!status.unlocked) {
    if (await forPause()) $("unlock-why").textContent = status.paused_until_ms > Date.now()
      ? "Enter your block it. password to resume now. It's the one you set on this PC."
      : status.pause_phone_only
        ? "Pause is only on the parent's phone. Enter the block it. password to open settings."
        : "Enter your block it. password to pause (at most an hour). It's the one you set on this PC.";
    return showGate("unlock");
  }
  await openApp();
}

// Opened by a block card's "I'm struggling" (blockit.exe --struggling).
async function forStruggling() {
  if (forStruggling.asked) return false;
  forStruggling.asked = true;
  try {
    return !!(window.__TAURI__ && await window.__TAURI__.core.invoke("launched_for_struggling"));
  } catch {
    return false;
  }
}

// Opened by the tray's "Pause…" (blockit.exe --pause): say why on the
// unlock screen; Home (after the password) has the pause buttons.
async function forPause() {
  try {
    return !!(window.__TAURI__ && await window.__TAURI__.core.invoke("launched_for_pause"));
  } catch {
    return false;
  }
}

// Opened by Windows' Uninstall (blockit.exe --uninstall): ask once, at the
// first start, then behave like a normal launch ("Keep block it.").
async function forUninstall() {
  if (forUninstall.asked) return false;
  forUninstall.asked = true;
  try {
    return !!(window.__TAURI__ && await window.__TAURI__.core.invoke("launched_for_uninstall"));
  } catch {
    return false;
  }
}

async function openApp() {
  const r = await call({ type: "get_config" });
  if (isErr(r)) return handleError(r);
  saved = strip(r);
  draft = clone(saved);
  $("gate").hidden = true;
  $("setup").hidden = true;
  $("support").hidden = true;
  $("app").hidden = false;
  await refreshStatus();
  render();
  bumpIdle();
  clearInterval(statusTimer);
  statusTimer = setInterval(() => { if (!document.hidden) refreshStatus(true); }, 5000);
  checkUpdate();
}

// S17: one quiet check per app start for a newer release on GitHub (S21:
// the banner below can download and install it).
let update = null;      // { version, current, url, can_install } when newer
let updateChecking = null;
function checkUpdate() {
  if (!window.__TAURI__) return Promise.resolve();
  updateChecking ??= (async () => {
    try {
      update = await window.__TAURI__.core.invoke("update_check");
    } catch { update = null; }
    if (update) render();
  })();
  return updateChecking;
}

// S21: "Update available" banner. Update downloads the release's installer
// from GitHub and checks it (Rust side), then the password allows the update
// (the uninstall gate) and the installer starts. The state lives out here,
// so Home's re-renders (status every 5 s) don't lose a running download.
const upd = { step: "idle", pct: 0, error: "" }; // step: idle | downloading | ready
function updateInvoke(c, a) { return window.__TAURI__.core.invoke(c, a); }
async function updateDownload() {
  if (upd.step === "downloading") return;
  Object.assign(upd, { step: "downloading", pct: 0, error: "" });
  render();
  const poll = setInterval(async () => {
    try {
      const [done, total] = await updateInvoke("update_progress");
      if (total) upd.pct = Math.floor((done / total) * 100);
      const bar = document.querySelector(".update-progress");
      if (bar) bar.value = upd.pct;
    } catch { /* keep the last value */ }
  }, 300);
  try {
    await updateInvoke("update_download");
    upd.step = "ready";
  } catch (e) {
    Object.assign(upd, { step: "idle", error: String(e) });
  }
  clearInterval(poll);
  render();
}
function updatePanel() {
  if (!update) return null;
  const err = h("p", { class: "error", role: "alert" }, upd.error);
  const say = (t) => { upd.error = t; err.textContent = t; };
  async function page() {
    try { await updateInvoke("update_open", { url: update.url }); }
    catch (e) { say(String(e)); }
  }
  const title = h("h3", {}, "Update available");
  const intro = h("p", { class: "muted" },
    `block it. ${update.version} is out (this PC has ${update.current}). ` +
    "Update downloads it from block it.'s page on GitHub (github.com/cashroy/blockit) and checks it. " +
    "Then your password allows the update (the same as \"Allow an update\"), and Windows asks for an administrator's OK. Your settings and stats stay.");
  if (!update.can_install) {
    return h("section", { class: "note update-banner" }, title, intro, err,
      h("div", { class: "btn-row" },
        h("button", { class: "btn primary", type: "button", onclick: page }, "Open the release page"),
        h("button", { class: "textlink", type: "button", onclick: () => go("uninstall") }, "Allow an update")));
  }
  const pw = h("input", { type: "password", autocomplete: "off" });
  async function install() {
    if (!pw.value) return say("Type your password to allow the update.");
    btn.disabled = true;
    const r = await approveUninstall({ with: "password", password: pw.value });
    pw.value = "";
    if (isErr(r)) {
      btn.disabled = false;
      if (r.code === "internal") return handleError(r);
      return say(r.message);
    }
    say("");
    try { await updateInvoke("update_install"); }
    catch (e) {
      btn.disabled = false;
      say(String(e));
      if (String(e).includes("Press Update")) { upd.step = "idle"; render(); }
    }
  }
  const ready = upd.step === "ready";
  const busy = upd.step === "downloading";
  const btn = h("button", { class: "btn primary", type: "button", disabled: busy, onclick: ready ? install : updateDownload },
    ready ? "Install the update" : busy ? `Downloading…` : "Update");
  return h("section", { class: "note update-banner" }, title, intro,
    ready ? h("label", { class: "field" }, h("span", {}, "Downloaded and checked. Type your password to install it"), pw) : null,
    busy ? h("progress", { class: "update-progress", max: 100, value: upd.pct }) : null,
    err,
    h("div", { class: "btn-row" },
      btn,
      h("button", { class: "textlink", type: "button", onclick: page }, "What's new")));
}

async function refreshStatus(rerenderHome) {
  const r = await call({ type: "get_status" });
  if (isErr(r)) return;
  status = strip(r);
  if (!status.unlocked && !$("app").hidden) return lockNow("Locked after 5 minutes without use.");
  if (rerenderHome && page === "home") render();
}

function handleError(r) {
  if (r.code === "locked") return lockNow();
  if (r.code === "internal" && /isn't running|Lost the connection|answered/.test(r.message)) {
    $("down-message").textContent = r.message;
    return showGate("down");
  }
  toast(r.message, true);
}

async function lockNow(message) {
  clearTimeout(idleTimer);
  await call({ type: "lock" });
  saved = draft = null;
  page = "home";
  $("unlock-pw").value = "";
  $("unlock-error").textContent = message || "";
  showGate("unlock");
}

function bumpIdle() {
  clearTimeout(idleTimer);
  if ($("app").hidden) return;
  idleTimer = setTimeout(() => lockNow("Locked after 5 minutes without use."), IDLE_LOCK_MS);
}
for (const ev of ["pointerdown", "keydown", "wheel"]) document.addEventListener(ev, bumpIdle, { passive: true });

$("gate-unlock").addEventListener("submit", async (e) => {
  e.preventDefault();
  const pw = $("unlock-pw");
  const btn = e.submitter || e.target.querySelector("button");
  btn.disabled = true;
  const r = await call({ type: "unlock", password: pw.value });
  btn.disabled = false;
  pw.value = "";
  if (isErr(r)) {
    if (r.code === "internal") return handleError(r);
    $("unlock-error").textContent = r.message;
    return pw.focus();
  }
  $("unlock-error").textContent = "";
  await openApp();
});

$("gate-struggling").addEventListener("click", () => openSupport());

// ---------- uninstall (S11) ----------
// The service approves the uninstall for 10 minutes (password typed again,
// or a partner's one-time token); then the app starts the installer's
// uninstall and closes, so its own files aren't in use.

async function approveUninstall(proof) {
  return call({ type: "approve_uninstall", proof });
}

// keepStats: S16d "Keep my stats" (stats.json + recall.json stay).
async function startUninstaller(keepStats) {
  const tauri = window.__TAURI__;
  try {
    await tauri.core.invoke("run_uninstaller", { keepStats: !!keepStats });
    return null;
  } catch (e) {
    return String(e);
  }
}

$("to-token").addEventListener("click", () => { $("token-error").textContent = ""; showGate("token"); });
$("token-back").addEventListener("click", () => showGate("unlock"));
$("gate-token").addEventListener("submit", async (e) => {
  e.preventDefault();
  const input = $("token-input");
  const err = $("token-error");
  const btn = e.submitter || e.target.querySelector("button[type=submit]");
  btn.disabled = true;
  const r = await approveUninstall({ with: "token", token: input.value });
  btn.disabled = false;
  if (isErr(r)) {
    if (r.code === "internal") return handleError(r);
    err.textContent = r.message;
    return input.focus();
  }
  input.value = "";
  const problem = await startUninstaller($("keep-stats").checked);
  err.textContent = problem || "";
});

$("remove-token").addEventListener("click", () => { $("token-error").textContent = ""; showGate("token"); });
$("remove-cancel").addEventListener("click", start);
$("gate-remove").addEventListener("submit", async (e) => {
  e.preventDefault();
  const input = $("remove-pw");
  const err = $("remove-error");
  const btn = e.submitter || e.target.querySelector("button[type=submit]");
  btn.disabled = true;
  const r = await approveUninstall({ with: "password", password: input.value });
  input.value = "";
  btn.disabled = false;
  if (isErr(r)) {
    if (r.code === "internal") return handleError(r);
    err.textContent = r.message;
    return input.focus();
  }
  const problem = await startUninstaller($("keep-stats").checked);
  err.textContent = problem || "";
});

$("retry").addEventListener("click", start);
$("lock").addEventListener("click", async () => {
  if (dirty() && !(await ask({ title: "Lock without saving", body: "Your changes will be lost.", ok: "Lock" }))) return;
  lockNow();
});

// ---------- saving ----------

function updateSavebar() {
  $("savebar").hidden = !dirty();
  if (!dirty()) $("save-msg").textContent = "";
}

$("discard").addEventListener("click", () => { draft = clone(saved); render(); });
$("save").addEventListener("click", async () => {
  const btn = $("save");
  btn.disabled = true;
  const r = await call({ type: "set_config", ...draft });
  btn.disabled = false;
  if (isErr(r)) {
    if (r.code === "invalid_config") return ($("save-msg").textContent = r.message);
    return handleError(r);
  }
  const c = await call({ type: "get_config" });
  if (!isErr(c)) { saved = strip(c); draft = clone(saved); }
  render();
  toast("Saved.");
});

window.addEventListener("beforeunload", (e) => { if (dirty()) e.preventDefault(); });

// ---------- controls ----------

function changed() { updateSavebar(); }

function toggle(get, set) {
  return h("label", { class: "switch" },
    h("input", { type: "checkbox", role: "switch", checked: get(), onchange: (e) => { set(e.target.checked); changed(); } }),
    h("span", { class: "track" }));
}

function seg(options, get, set) {
  const wrap = h("div", { class: "seg", role: "group" });
  const paint = () => wrap.querySelectorAll("button").forEach((b) => b.setAttribute("aria-pressed", String(b.dataset.v === get())));
  for (const [value, label] of options) {
    wrap.append(h("button", { type: "button", "data-v": value, onclick: () => { set(value); paint(); changed(); } }, label));
  }
  paint();
  return wrap;
}

const TOGGLE3 = [["off", "Off"], ["auto", "Auto"], ["on", "On"]];

/** A label-column row: what it is, a one-line consequence, the control on the right. */
function row(title, sub, control) {
  return h("div", { class: "lrow" },
    h("div", { class: "what" }, h("b", {}, title), sub && h("span", {}, sub)),
    h("div", { class: "ctl" }, control));
}

/** A section: a heading, then its parts. Runs of rows share one ink rule on top. */
function panel(title, ...kids) {
  const out = h("section", { class: "block" }, title && h("h3", {}, title));
  let run = null;
  for (const k of kids) {
    if (!k) continue;
    if (k instanceof Element && k.classList.contains("lrow")) {
      if (!run) out.append((run = h("div", { class: "lrows" })));
      run.append(k);
    } else {
      run = null;
      out.append(k);
    }
  }
  return out;
}

function head(title, sub) {
  return h("header", { class: "page-head" },
    h("h1", {}, title),
    sub && h("p", { class: "muted" }, sub));
}

function choices(name, options, get, set) {
  const wrap = h("div", { class: "choices", role: "radiogroup" });
  for (const [value, title, sub] of options) {
    wrap.append(h("label", { class: "choice" },
      h("input", { type: "radio", name, value, checked: get() === value, onchange: () => { set(value); changed(); } }),
      h("strong", {}, title), h("span", {}, sub)));
  }
  return wrap;
}

/** Editable list of strings (apps, sites, games). */
function listEditor(list, placeholder, clean, validate) {
  const box = h("div", { class: "stack" });
  const chips = h("div", { class: "chips" });
  const paint = () => {
    chips.replaceChildren();
    if (!list.length) chips.append(h("span", { class: "empty" }, "Nothing here yet."));
    list.forEach((item, i) => chips.append(h("span", { class: "chip" }, item,
      h("button", { type: "button", "aria-label": "Remove " + item, title: "Remove", onclick: () => { list.splice(i, 1); paint(); changed(); } }, "×"))));
  };
  const input = h("input", { type: "text", placeholder, spellcheck: "false" });
  const msg = h("p", { class: "error" });
  const add = () => {
    const v = clean(input.value);
    if (!v) return;
    const bad = validate(v);
    if (bad) { msg.textContent = bad; return; }
    msg.textContent = "";
    if (!list.includes(v)) list.push(v);
    input.value = "";
    paint();
    changed();
  };
  input.addEventListener("keydown", (e) => { if (e.key === "Enter") { e.preventDefault(); add(); } });
  paint();
  box.append(chips, h("div", { class: "adder" }, input, h("button", { class: "btn small", type: "button", onclick: add }, "Add")), msg);
  return box;
}

const cleanApp = (v) => v.trim().toLowerCase().split(/[\\/]/).pop();
const validApp = (v) => (/^[^\s<>:"|?*]+\.exe$/.test(v) ? "" : "Use the program's file name, like blender.exe.");
const cleanDomain = (v) => v.trim().toLowerCase().replace(/^[a-z]+:\/\//, "").split(/[/?#]/)[0].replace(/^www\./, "").replace(/\.$/, "");
const validDomain = (v) => (/^([a-z0-9-]+\.)+[a-z]{2,}$/.test(v) ? "" : "Use a site name, like example.com.");

// ---------- pages ----------

// S16c: five places, named for what you want to do; rarely used settings
// are one level down (a sub-page with a back link to its tab).
const NAV = [
  ["home", "Home"],
  ["blocking", "Blocking"],
  ["people", "People"],
  ["card", "Block card"],
  ["settings", "Settings"],
];
const PARENT = { numbers: "home", schedules: "blocking", allowed: "blocking", locks: "blocking", speed: "settings", uninstall: "settings", improve: "settings", dev: "settings", storage: "settings" };
const tabOf = (id) => PARENT[id] || id;

function subHead(title, sub) {
  const up = tabOf(page);
  return h("header", { class: "page-head" },
    h("button", { class: "back", type: "button", onclick: () => go(up) }, "← " + NAV.find(([id]) => id === up)[1]),
    h("h1", {}, title),
    sub && h("p", { class: "muted" }, sub));
}

/** A row that opens a sub-page, with a short summary of what's in it. */
function linkRow(id, title, sub, value) {
  return h("button", { class: "lrow linkrow", type: "button", onclick: () => go(id) },
    h("span", { class: "what" }, h("b", {}, title), sub && h("span", {}, sub)),
    h("span", { class: "ctl go" }, value ? value + " " : "", "→"));
}

const STRICT = { relaxed: "Relaxed", standard: "Standard", strict: "Strict" };

function fmtTime(ms) {
  return new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

/** One row of a spec list: a label, the value, and an optional quiet line under it. */
function spec(label, value, how) {
  return h("div", {}, h("dt", {}, label), h("dd", {}, value, how ? h("span", { class: "how" }, how) : null));
}

const plural = (n, one, many) => `${n} ${n === 1 ? one : many}`;

function home() {
  const s = status || {};
  const paused = s.paused_until_ms && s.paused_until_ms > Date.now();
  const running = s.agents_connected > 0;
  const kind = paused ? "paused" : running ? "on" : "off";
  const title = paused ? `Protection is paused until ${fmtTime(s.paused_until_ms)}.` : running ? "Protection is on." : "Protection isn't running.";
  const line = h("p", { class: "lead" }, paused
    ? "It turns itself back on then."
    : running ? "Counting this week's blocks…"
      : "The service is up, but the screen watcher hasn't connected. It starts a few seconds after you sign in to Windows.");

  // Pausing is a quiet text link; "I'm struggling" is the one outline button.
  const actions = h("div", { class: "btn-row" },
    h("button", { class: "btn ghost", type: "button", onclick: () => openSupport() }, "I'm struggling"));
  if (paused) {
    actions.append(h("button", { class: "textlink", type: "button", onclick: () => pause(0) }, "Resume now"));
  } else if (s.pause_phone_only) {
    actions.append(h("span", { class: "hint" }, "Pausing is only possible from the parent's phone."));
  } else {
    actions.append(h("span", { class: "pauses" }, "Pause for",
      ...[[15, "15 min"], [30, "30 min"], [60, "1 hour"]].map(([m, t]) => h("button", { class: "textlink", type: "button", onclick: () => pause(m) }, t))));
  }

  const people = spec("Your people", "Checking…");
  const streak = spec("Streak", "Counting…");
  const specs = h("dl", { class: "specs" },
    spec("Strictness", `${STRICT[s.effective_strictness] || "Standard"} right now`, "Change it in Blocking."),
    spec("Who it's for", saved.mode === "parent" ? "A child. A parent holds the password." : "You. Your password guards the settings."),
    people,
    streak);

  const recent = h("section", { class: "home-days" });
  loadStats().then((st) => {
    if (page !== "home") return;
    if (!st) { line.textContent = running && !paused ? "Couldn't read this week's blocks." : line.textContent; streak.replaceWith(spec("Streak", "Couldn't read it.")); return; }
    const today = (st.days.find(([d]) => d === st.today_day) || [0, { blocks: 0 }])[1].blocks;
    if (running && !paused) {
      line.textContent = st.week.blocks
        ? `${plural(st.week.blocks, "block", "blocks")} this week, ${today ? plural(today, "block", "blocks").replace(/^1 block$/, "one") + " today" : "none today"}.`
        : "No blocks this week.";
    }
    streak.replaceWith(spec("Streak", h("b", {}, plural(st.streak_days, "day", "days")), `Best: ${plural(st.best_days, "day", "days")}.`));
    recent.replaceChildren(
      h("h3", {}, "Last 14 days"),
      dayBars(st, true),
      linkRow("numbers", "All your numbers", "This week, the last 30 days and how the screen check is doing.", null));
  });
  loadRemote().then((v) => {
    if (page !== "home") return;
    let row;
    if (!v || !v.enabled) row = spec("Your people", "No one", "Add a partner or parent in People.");
    else if (!v.partners.length) row = spec("Your people", "No one yet", "Online features are on. Show a pairing code in People.");
    else row = spec("Your people", v.partners.map((p) => p.display_name).join(", "),
      v.problem || (v.last_checkin_ms ? `In touch at ${fmtTime(v.last_checkin_ms)}.` : "Not in touch yet."));
    people.replaceWith(row);
  });

  return h("div", { class: "stack" },
    h("header", { class: "page-head state " + kind },
      h("h1", {}, h("span", { class: "live", "aria-hidden": "true" }), title),
      line,
      actions),
    permissionsMissing()
      ? h("section", { class: "note" }, h("h3", {}, "Two permissions left"), permissionsPanel(() => { if (page === "home") render(); }))
      : null,
    updatePanel(),
    specs,
    recent,
    h("p", { class: "hint" }, "A pause lasts at most an hour and ends by itself. It's written to this PC's log, and your people see it."));
}

// ---------- S15: streak + stats ----------

let stats = null;

async function loadStats() {
  const r = await call({ type: "get_stats" });
  if (isErr(r)) return null;
  stats = strip(r);
  return stats;
}

const dayDate = (d) => new Date(d * 86400000).toLocaleDateString([], { weekday: "short", day: "numeric", timeZone: "UTC" });

function dayBars(s, small) {
  const max = Math.max(1, ...s.days.map(([, c]) => c.blocks));
  return h("div", { class: "bars" + (small ? " small" : ""), role: "img", "aria-label": "Blocks per day, last 14 days" },
    ...s.days.map(([d, c]) => h("div", { class: "bar" + (d === s.today_day ? " today" : ""), title: `${dayDate(d)}: ${plural(c.blocks, "block", "blocks")}` },
      h("span", { class: "fill", style: `height:${Math.round((c.blocks / max) * 100)}%` }),
      small ? null : h("small", {}, String(new Date(d * 86400000).getUTCDate())))));
}

function numbers() {
  const body = h("div", { class: "stack" }, h("p", { class: "muted" }, "Counting…"));
  loadStats().then((s) => {
    if (page !== "numbers") return;
    if (!s) return body.replaceChildren(h("p", { class: "error" }, "Couldn't read the stats. Close the app and open it again."));
    const counts = (c) => h("dl", { class: "specs tight" },
      spec("Blocks", String(c.blocks)), spec("Adult sites", String(c.sites)), spec("Images", String(c.images)),
      spec("Text", String(c.text)), spec("Pauses", String(c.pauses)), spec("“I'm struggling”", String(c.struggling)),
      spec("Marked wrong", String(c.wrong || 0)));
    const rec = ["relaxed", "standard", "strict"].map((k) => [k, s.recall[k]]).filter(([, t]) => t && t.domain_blocks > 0);
    body.replaceChildren(
      h("dl", { class: "specs" },
        spec("Streak", h("b", {}, plural(s.streak_days, "day", "days")),
          "Whole days since the last blocked adult site or explicit text. Image-only blocks don't end it (the image check still makes the odd mistake), and pauses or “I'm struggling” never do."),
        spec("Best streak", plural(s.best_days, "day", "days"))),
      h("section", { class: "block" }, h("h3", {}, "Last 14 days"), dayBars(s)),
      h("section", { class: "block" }, h("h3", {}, "This week"), counts(s.week)),
      h("section", { class: "block" }, h("h3", {}, "Last 30 days"), counts(s.month)),
      h("section", { class: "block" }, h("h3", {}, "Screen check"),
        h("p", { class: "muted" }, "How often the image check also flagged a page that was blocked as a known adult site. Measured on this PC; nothing leaves it. It's a rough guide, not a recall figure."),
        rec.length
          ? h("dl", { class: "specs tight" }, ...rec.map(([k, t]) => spec(STRICT[k], `${Math.round((t.pixel_hits / t.domain_blocks) * 100)}%`, `${t.pixel_hits} of ${t.domain_blocks} known adult sites`)))
          : h("p", { class: "hint" }, "No measurements yet. They appear after the first known adult site is blocked.")));
  });
  return h("div", { class: "stack" }, subHead("Your numbers", "Counts only. Never what was on screen."), body);
}

async function pause(minutes) {
  const r = await call(minutes ? { type: "pause", minutes } : { type: "resume" });
  if (isErr(r)) return handleError(r);
  status = strip(r);
  render();
  toast(minutes ? `Paused for ${minutes} minutes.` : "Filtering is back on.");
}

function blocking() {
  const pr = draft.protection;
  const locks = [pr.safe_search, pr.family_dns, pr.disable_browser_doh, pr.block_incognito].filter(Boolean).length;
  const allowedN = draft.allowlist.apps.length + draft.allowlist.domains.length;
  return h("div", { class: "stack" },
    head("What gets blocked", "Text, sites and the screen are all checked. This sets how cautious they are. It can still miss things, and sometimes covers something fine: that's what “This is wrong” is for."),
    panel("How strict",
      choices("strictness", [
        ["relaxed", "Relaxed", "Fewer false blocks. Only clearly explicit content."],
        ["standard", "Standard", "The default. Explicit images, video and text."],
        ["strict", "Strict", "Also suggestive content. Best for children."],
      ], () => draft.strictness, (v) => (draft.strictness = v)),
      row("Close the tab", "When something is blocked, close the browser tab (or hide the window) at once, instead of only covering it.",
        toggle(() => pr.close_tab, (v) => (pr.close_tab = v)))),
    panel(null,
      linkRow("schedules", "Stricter at set times", "For example at night.", draft.schedules.length ? String(draft.schedules.length) : "None"),
      linkRow("allowed", "Apps and sites never scanned", "For art, anatomy or medicine.", allowedN ? String(allowedN) : "None"),
      linkRow("locks", "Browser and DNS locks", "SafeSearch, family DNS, private windows.", `${locks} of 4 on`)),
    wrongPanel());
}

// S17c: how "This is wrong" on a block card works.
function wrongPanel() {
  const w = draft.wrong;
  const parent = draft.mode === "parent";
  const paired = status && status.paired;
  const how = parent
    ? "After the wait, it asks you: the request goes to your phone, and you choose how long to let that page through."
    : paired
      ? (w.ask
        ? "After the wait, it asks your partner, who chooses on their phone. They set this."
        : "After the wait, it lets that one image or page through and tells your partner. They can switch this to asking first.")
      : "After the wait, it lets that one image or page through. Never the whole app or site.";
  return panel("“This is wrong”",
    h("p", { class: "hint" }, "The button on a block card, for when something harmless was blocked. Known adult sites never have it."),
    row("Wait first", "“Take a breath” before it does anything.",
      seg([["10", "10 s"], ["20", "20 s"], ["30", "30 s"], ["60", "1 min"]], () => String(w.wait_secs), (v) => (w.wait_secs = Number(v)))),
    row("Uses a day", "After that the button says “Used up for today”.",
      seg([["1", "1"], ["3", "3"], ["5", "5"], ["10", "10"]], () => String(w.daily_limit), (v) => (w.daily_limit = Number(v)))),
    h("p", { class: "hint" }, how));
}

const DAYS = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
const DAY_LABEL = { mon: "Mon", tue: "Tue", wed: "Wed", thu: "Thu", fri: "Fri", sat: "Sat", sun: "Sun" };

function schedules() {
  const list = h("div", { class: "stack" });
  const paint = () => {
    list.replaceChildren();
    if (!draft.schedules.length) list.append(h("p", { class: "empty" }, "No schedules. The base strictness applies all the time."));
    draft.schedules.forEach((s, i) => {
      const days = h("div", { class: "days" });
      for (const d of DAYS) {
        const b = h("button", { type: "button", "aria-pressed": String(s.days.includes(d)), onclick: () => {
          if (s.days.includes(d)) { if (s.days.length === 1) return toast("A schedule needs at least one day.", true); s.days = s.days.filter((x) => x !== d); }
          else s.days = DAYS.filter((x) => x === d || s.days.includes(x));
          b.setAttribute("aria-pressed", String(s.days.includes(d)));
          changed();
        } }, DAY_LABEL[d]);
        days.append(b);
      }
      const level = seg(Object.entries(STRICT), () => s.strictness, (v) => (s.strictness = v));
      list.append(h("div", { class: "sched" },
        h("div", { class: "top" },
          h("input", { type: "text", value: s.name, placeholder: "Name, e.g. Night", "aria-label": "Name", oninput: (e) => { s.name = e.target.value; changed(); } }),
          h("input", { type: "time", value: s.start, "aria-label": "From", onchange: (e) => { if (e.target.value) s.start = e.target.value; changed(); } }),
          h("span", { class: "to" }, "to"),
          h("input", { type: "time", value: s.end, "aria-label": "Until", onchange: (e) => { if (e.target.value) s.end = e.target.value; changed(); } }),
          level,
          h("button", { class: "btn small ghost", type: "button", onclick: () => { draft.schedules.splice(i, 1); paint(); changed(); } }, "Remove")),
        days));
    });
  };
  paint();
  return h("div", { class: "stack" },
    subHead("Stricter at set times", "For example at night. A window that ends before it starts runs past midnight. The same start and end means all day."),
    panel(null, list,
      h("div", {}, h("button", { class: "btn small primary", type: "button", onclick: () => {
        draft.schedules.push({ name: "Night", days: [...DAYS], start: "22:00", end: "06:00", strictness: "strict" });
        paint(); changed();
      } }, "Add a schedule"))));
}

function allowed() {
  return h("div", { class: "stack" },
    subHead("Never scanned", "Things block it. never scans, for work that needs it (art, anatomy, medicine)."),
    panel("Apps",
      h("p", { class: "hint" }, "The screen isn't scanned while these are in front. Use the program's file name."),
      listEditor(draft.allowlist.apps, "blender.exe", cleanApp, validApp)),
    panel("Sites",
      h("p", { class: "hint" }, "A site also covers its subdomains. Known adult sites stay blocked even if listed here."),
      listEditor(draft.allowlist.domains, "example.com", cleanDomain, validDomain)));
}

function speed() {
  const p = draft.performance;
  return h("div", { class: "stack" },
    subHead("Games and speed", "block it. is built to stay out of the way. These trade a little coverage for less work."),
    panel("Screen scanning",
      row("Scan the screen", "Look at images and video in every app. Turning this off leaves only site, title and text checks.", toggle(() => p.pixel_scan, (v) => (p.pixel_scan = v))),
      row("Read text in images", "Read words on screen outside browsers (Windows' own text recognition, on this device).", toggle(() => p.ocr, (v) => (p.ocr = v))),
      row("Use the graphics card", "Usually slower on small models. Leave off unless it helps on your PC.", toggle(() => p.use_gpu, (v) => (p.use_gpu = v))),
      row("Blur explicit words", "Blur single words on screen instead of covering the whole window when only a word or two is explicit.", toggle(() => p.word_blur, (v) => (p.word_blur = v))),
      h("p", { class: "hint" }, "Changing these restarts the screen watcher for a moment.")),
    panel("Modes",
      row("Game mode", "Auto: lighter checks while a known game is full screen. On: any full-screen app that isn't a browser or video app.", seg(TOGGLE3, () => p.game_mode, (v) => (p.game_mode = v))),
      row("Battery mode", "Auto: scan less often on battery.", seg(TOGGLE3, () => p.battery_mode, (v) => (p.battery_mode = v))),
      row("Show the card on streams", "Auto: while OBS or another recorder runs, the block card shows in the recording instead of what it covers.", seg(TOGGLE3, () => p.card_in_capture, (v) => (p.card_in_capture = v)))),
    panel("My games",
      h("p", { class: "hint" }, "Games block it. doesn't recognise by itself. Use the program's file name."),
      listEditor(p.games, "eldenring.exe", cleanApp, validApp)));
}

function locks() {
  const pr = draft.protection;
  return h("div", { class: "stack" },
    subHead("Browser and DNS locks", "Locks around the browser so the filter can't be stepped around."),
    panel("Search and DNS",
      row("SafeSearch", "Force SafeSearch on Google, Bing, DuckDuckGo and YouTube (YouTube is strict on Strict, moderate otherwise).", toggle(() => pr.safe_search, (v) => (pr.safe_search = v))),
      row("Allow YouTube", "Leave YouTube out of SafeSearch, so live streams and live chat work. Your other searches stay safe.", toggle(() => pr.allow_youtube, (v) => (pr.allow_youtube = v))),
      row("Family DNS", "Use Cloudflare for Families (1.1.1.3) for the whole device. Turning it off puts your old DNS back.", toggle(() => pr.family_dns, (v) => (pr.family_dns = v)))),
    panel("Browsers",
      row("Turn off secure DNS in browsers", "Browsers' own DNS would skip the checks above.", toggle(() => pr.disable_browser_doh, (v) => (pr.disable_browser_doh = v))),
      row("Block private windows", "No incognito, InPrivate or private windows.", toggle(() => pr.block_incognito, (v) => (pr.block_incognito = v))),
      h("p", { class: "hint" }, "Works in Chrome, Edge, Brave and Firefox. They'll say they're \"managed by your organization\": that's block it. A browser that was already open may need a restart."),
      h("p", { class: "hint" }, "If any of these are changed outside block it., they're put back within seconds.")),
    draft.mode === "parent" && panel("Pause",
      row("Pause only from my phone", "Hide Pause on this PC (the app and the tray). You can still pause from your phone.",
        toggle(() => pr.phone_pause_only, (v) => (pr.phone_pause_only = v)))));
}

/** "Sam", "Sam and Alex", "Sam, Alex and Jo"; "your people" when no one is paired. */
function whoName(v) {
  const n = v && v.enabled ? v.partners.map((p) => p.display_name) : [];
  if (!n.length) return null;
  return n.length === 1 ? n[0] : n.slice(0, -1).join(", ") + " and " + n[n.length - 1];
}

/** What the switches below let a partner see, in one line. */
function canSee() {
  const r = draft.reporting;
  const parts = [
    r.send_block_counts && (r.include_domains ? "block counts with site names" : "block counts"),
    r.weekly_summary && "a weekly summary",
    draft.content.struggling_notice && "when you press “I'm struggling”",
    "alerts if protection stops",
  ].filter(Boolean);
  const t = parts.length === 1 ? parts[0] : parts.slice(0, -1).join(", ") + " and " + parts[parts.length - 1];
  return t[0].toUpperCase() + t.slice(1) + ".";
}

function whatTheySee(v) {
  const r = draft.reporting;
  const who = whoName(v);
  const they = who || "Your people";
  return panel("What they see",
      row("Block counts", `${they} ${who && !who.includes(" and ") ? "sees" : "see"} how many blocks, when, and in which app.`, toggle(() => r.send_block_counts, (v) => (r.send_block_counts = v))),
      row("Site names", "Adds the site's name to blocks in a browser.", toggle(() => r.include_domains, (v) => (r.include_domains = v))),
      row("Weekly summary", "Once a week, the counts and your streak arrive on their phone.", toggle(() => r.weekly_summary, (v) => (r.weekly_summary = v))),
      row("“I'm struggling”", `${they} ${who && !who.includes(" and ") ? "is" : "are"} told when you press it (only that you did, and when).`, toggle(() => draft.content.struggling_notice, (v) => (draft.content.struggling_notice = v))),
      h("p", { class: "note" }, who
        ? `Always, whatever these say: ${who} ${who.includes(" and ") ? "are" : "is"} told if protection stops, is paused or is uninstalled. Never screenshots, never what was on screen.`
        : "Nothing is sent: no one is paired yet. Never screenshots, never what was on screen."));
}

// ---------- partner (S13: online features, pairing code) ----------

let remote = null;        // last RemoteView
let pairing = null;       // { code, expires_at_ms } while one is on screen
let remoteTimer = 0;

async function loadRemote() {
  const r = await call({ type: "get_remote" });
  if (isErr(r)) return null;
  remote = strip(r);
  return remote;
}

function people() {
  const box = h("div", { class: "stack" },
    head("Your people", "A partner or parent you trust can see counts and alerts, and help from their phone."));
  const body = h("div", { class: "stack" }, h("p", { class: "muted" }, "Checking…"));
  box.append(body);
  const fill = async () => {
    const v = await loadRemote();
    if (page !== "people") return;
    // What they see sits above "Turn off online features", the last part.
    const parts = partnerPanels(v);
    if (v && v.enabled) parts.splice(parts.length - 1, 0, whatTheySee(v));
    else parts.push(whatTheySee(v));
    body.replaceChildren(...parts);
  };
  fill();
  clearInterval(remoteTimer);
  // While a code is on screen, watch for the partner to appear.
  remoteTimer = setInterval(() => {
    if (page !== "people") return clearInterval(remoteTimer);
    if (pairing && !document.hidden) fill();
  }, 5000);
  return box;
}

function partnerPanels(v) {
  if (!v) return [panel(null, h("p", { class: "error" }, "Couldn't read the online status."))];
  if (!v.enabled) {
    const name = h("input", { type: "text", maxlength: "64", value: "My PC", autocomplete: "off" });
    const err = h("p", { class: "error", role: "alert" });
    return [panel("Online features are off",
      h("p", { class: "muted" }, "Turning them on lets a partner see block counts and alerts (for example if block it. is stopped), approve requests and help if you forget your password. Only counts, app names and times leave this PC."),
      h("label", { class: "field" }, h("span", {}, "Name for this PC (your partner sees it)"), name),
      err,
      h("div", {}, h("button", { class: "btn primary", type: "button", onclick: async (e) => {
        e.target.disabled = true;
        err.textContent = "";
        const r = await call({ type: "enable_remote", device_name: name.value });
        e.target.disabled = false;
        if (isErr(r)) return r.code === "locked" ? handleError(r) : (err.textContent = r.message);
        remote = strip(r);
        toast("Online features are on.");
        render();
      } }, "Turn on online features")))];
  }
  const out = [];
  const seen = v.last_checkin_ms ? `This PC last checked in at ${fmtTime(v.last_checkin_ms)}.` : "This PC hasn't checked in yet.";
  const arrives = v.live ? "What they do on their phone arrives at once." : "What they do on their phone arrives within a minute.";
  for (const p of v.partners) {
    out.push(panel(p.display_name,
      h("dl", { class: "specs tight" },
        spec("Who", `${p.role === "parent" ? "Parent" : "Accountability partner"} since ${new Date(p.paired_at_ms).toLocaleDateString()}`),
        spec("Last check-in", v.problem ? h("span", { class: "error" }, v.problem) : seen, arrives),
        spec("Can see", canSee(), "Change it under What they see.")),
      h("div", {}, h("button", { class: "textlink", type: "button", onclick: async () => {
        if (!(await ask({ title: `Remove ${p.display_name}`, body: "They'll be told, and your other people will see it.", ok: "Remove", danger: true }))) return;
        const r = await call({ type: "remove_partner", partner_id: p.user_id });
        if (isErr(r)) return handleError(r);
        remote = strip(r);
        toast(`${p.display_name} was removed.`);
        render();
      } }, `Remove ${p.display_name}`))));
  }

  const err = h("p", { class: "error", role: "alert" });
  const codeBox = h("div", { class: "stack" });
  const showCode = () => {
    if (!pairing || pairing.expires_at_ms < Date.now()) {
      pairing = null;
      codeBox.replaceChildren();
      return;
    }
    const site = window.BLOCKIT_SITE;
    const link = site ? `${site.siteUrl}/app/#/pair/${pairing.code}` : null;
    codeBox.replaceChildren(
      link ? pairQr(link) : null,
      h("p", { class: "pair-code", "aria-label": "Pairing code" }, pairing.code),
      h("p", { class: "hint" }, `Your partner or parent scans the QR code with their phone camera, or types the code at ${site?.host ?? "the block it. website"}. It works once, until ${fmtTime(pairing.expires_at_ms)}.`));
  };
  showCode();
  out.push(panel("Add someone",
    h("p", { class: "muted" }, (v.partners.length ? "You can have up to 5 people." : "No one yet. Show a code and give it to the person you trust.") + " Phones can't run block it. yet: they use the website on theirs to look after this PC."),
    codeBox, err,
    h("div", {}, h("button", { class: "btn primary", type: "button", onclick: async () => {
      err.textContent = "";
      const r = await call({ type: "create_pairing_code" });
      if (isErr(r)) return r.code === "locked" ? handleError(r) : (err.textContent = r.message);
      pairing = strip(r);
      showCode();
    } }, pairing ? "New code" : "Show a pairing code"))));

  if (v.partners.length) pairing = null;

  out.push(panel("Turn off online features",
    h("p", { class: "muted" }, v.partners.length ? `${whoName(v)} ${v.partners.length > 1 ? "are" : "is"} told first. Protection on this PC keeps working.` : "Protection on this PC keeps working."),
    h("div", {}, h("button", { class: "textlink", type: "button", onclick: async () => {
      if (!(await ask({ title: "Turn off online features", body: "Your people will be told. Protection on this PC keeps working.", ok: "Turn off", danger: true }))) return;
      const r = await call({ type: "disable_remote" });
      if (isErr(r)) return handleError(r);
      remote = strip(r);
      pairing = null;
      toast("Online features are off.");
      render();
    } }, "Turn off"))));
  return out;
}

// ---------- S15: quotes + verses ----------

function card() {
  const c = draft.content;
  // Own quotes: text (<= 200) + optional author.
  const ownList = h("div", { class: "vlist mine" });
  const paintOwn = () => {
    ownList.replaceChildren(...(c.own_quotes.length ? c.own_quotes.map((q, i) => h("div", { class: "vrow" },
      h("div", { class: "vtext" }, h("p", {}, `“${q.text}”`), q.author ? h("strong", { class: "by" }, "— " + q.author) : null),
      h("button", { class: "textlink", type: "button", onclick: () => { c.own_quotes.splice(i, 1); paintOwn(); changed(); } }, "Remove")))
      : [h("p", { class: "empty" }, "None yet. Add one below and it goes into the mix.")]));
  };
  paintOwn();
  const text = h("textarea", { rows: "3", maxlength: "200", placeholder: "Something that helps you", "aria-label": "Quote" });
  const author = h("input", { type: "text", maxlength: "60", placeholder: "Who said it (optional)", "aria-label": "Author" });
  const left = h("span", { class: "hint" }, "200 left");
  const qerr = h("p", { class: "error", role: "alert" });
  text.addEventListener("input", () => { left.textContent = `${200 - [...text.value].length} left`; });
  const addQuote = () => {
    const t = text.value.trim();
    if (!t) return (qerr.textContent = "Write the quote first.");
    if ([...t].length > 200) return (qerr.textContent = "At most 200 characters, so it fits the card.");
    if (c.own_quotes.length >= 200) return (qerr.textContent = "That's the most quotes you can add.");
    qerr.textContent = "";
    c.own_quotes.push({ text: t, author: author.value.trim() });
    text.value = author.value = "";
    left.textContent = "200 left";
    paintOwn();
    changed();
  };

  // Verses: the switch saves at once (no password needed); own picks are
  // part of the draft like other settings.
  const versesBox = h("div", { class: "stack" });
  const paintVerses = () => {
    versesBox.replaceChildren(
      row("Show Bible verses", "World English Bible verses on the card and the “I'm struggling” screen. No password needed for this switch.",
        h("label", { class: "switch" },
          h("input", { type: "checkbox", role: "switch", checked: saved.content.verses, onchange: async (e) => {
            const on = e.target.checked;
            const r = await call({ type: "set_verses", on });
            if (isErr(r)) { e.target.checked = !on; return handleError(r); }
            saved.content.verses = draft.content.verses = on;
            paintVerses();
            toast(on ? "Verses are on." : "Verses are off.");
          } }),
          h("span", { class: "track" }))),
      saved.content.verses ? versePicker({
        picked: () => c.own_verses,
        add: (v) => { if (c.own_verses.length < 200) { c.own_verses.push(v); changed(); } },
        remove: (v) => { const i = c.own_verses.findIndex((x) => verseKey(x) === verseKey(v)); if (i >= 0) { c.own_verses.splice(i, 1); changed(); } },
      }) : "");
  };
  paintVerses();

  return h("div", { class: "stack" },
    head("Quotes and verses", "A short quote on every block card and on the “I'm struggling” screen."),
    panel("The card, at real size", cardPreview(c),
      h("p", { class: "hint" }, "block it. has a few hundred built-in quotes. When a partner adds quotes, half of the cards show one of theirs; your own get half of the rest. The last few are never repeated.")),
    panel("Your own quotes", ownList,
      h("label", { class: "field" }, h("span", {}, "Quote"), text), left,
      h("label", { class: "field" }, h("span", {}, "Author"), author),
      qerr,
      h("div", {}, h("button", { class: "btn small primary", type: "button", onclick: addQuote }, "Add quote"))),
    panel("From your people", partnerQuotesBox(saved.content, status && status.paired)),
    panel("Built-in quotes", packBox(saved.content)),
    panel("Bible verses", versesBox));
}

/** The block card as the screen checker draws it (win/overlay.rs: 440 wide,
 *  28 padding, 20 radius, 56 px pills), showing the quotes in use. */
function cardPreview(c) {
  const pool = () => [
    ...c.own_quotes.map((q) => [q.text, q.author]),
    ...(saved.content.partner_quotes || []).map((q) => [q.text, q.author || ""]),
    ...(saved.content.pack_off ? [] : (packQuotes || []).filter((q) => !(saved.content.pack_hidden || []).includes(q.key)).map((q) => [q.text, q.author])),
  ];
  let i = 0;
  const quote = h("figure", { class: "bc-quote" });
  const paint = () => {
    const all = pool();
    if (!all.length) { quote.hidden = true; return; }
    quote.hidden = false;
    const [text, by] = all[i % all.length];
    quote.replaceChildren(h("blockquote", {}, "\u201C" + text + "\u201D"), by ? h("figcaption", {}, "\u2014 " + by) : "");
  };
  paint();
  if (!packQuotes) window.__TAURI__.core.invoke("quote_pack").then((q) => { packQuotes = q; paint(); }, () => {});
  return h("div", { class: "bc-wrap" },
    h("div", { class: "bc-veil" },
      h("div", { class: "bc", role: "img", "aria-label": "Preview of the block card" },
        h("p", { class: "bc-brand" }, h("span", { class: "bc-dot" }), "block it", h("span", { class: "red" }, ".")),
        h("p", { class: "bc-head" }, "This site is blocked."),
        h("p", { class: "bc-body" }, "It looks explicit, so we covered it. \"Get me out\" closes the tab. You've got this."),
        quote,
        h("div", { class: "bc-btns" },
          h("span", { class: "bc-btn primary" }, "Get me out"),
          h("span", { class: "bc-btn" }, "This is wrong"),
          h("span", { class: "bc-btn" }, "I'm struggling")),
        h("p", { class: "bc-hint" }, "Stuck? Ctrl+Alt+Backspace always gets you out."))),
    h("button", { class: "textlink", type: "button", onclick: () => { i++; paint(); } }, "Show another quote"));
}

// From partners (read-only; synced from their phones). "Check for new ones"
// works locked too (the service asks the server at most every 15 s).
function partnerQuotesBox(content, paired) {
  const theirs = h("div", { class: "vlist theirs" });
  const paint = (cc) => {
    const pq = cc.partner_quotes || [];
    const pv = cc.verses ? cc.partner_verses || [] : [];
    theirs.replaceChildren(...(pq.length || pv.length ? [
      ...pq.map((q) => h("div", { class: "vrow" }, h("div", { class: "vtext" }, h("p", {}, `“${q.text}”`), h("strong", { class: "by" }, "— " + [q.author, q.by && q.by !== q.author ? q.by : null].filter(Boolean).join(" — "))))),
      ...pv.map((v) => h("div", { class: "vrow" }, h("div", { class: "vtext" }, h("strong", {}, verseRefPlain(v)), h("span", { class: "by" }, "— " + (v.by || ""))))),
    ] : [h("p", { class: "empty" }, paired ? "Nothing from your people yet. They add quotes on their phone." : "A paired partner or parent can add quotes from their phone (see People).")]));
  };
  paint(content);
  const refresh = h("button", { class: "btn small ghost", type: "button", onclick: async () => {
    refresh.disabled = true;
    const r = await call({ type: "refresh_content" });
    refresh.disabled = false;
    if (isErr(r)) return toast(r.message, true);
    const cc = strip(r);
    for (const k of ["partner_quotes", "partner_verses", "pack_off", "pack_hidden"]) {
      content[k] = cc[k];
      if (saved && saved.content) saved.content[k] = cc[k];
      if (draft && draft.content) draft.content[k] = cc[k];
    }
    paint(cc);
    toast("Up to date.");
  } }, "Check for new ones");
  return h("div", { class: "stack" }, theirs, paired ? h("div", {}, refresh) : null);
}

// S15b: the built-in pack: turn it off, or hide single quotes. Saved at once
// without the password (like the verse switch) and shared by every device of
// this person; a parent/partner can change it from their phone too.
let packQuotes = null;
function packBox(content) {
  const box = h("div", { class: "stack" });
  let hidden = new Set(content.pack_hidden || []);
  let off = !!content.pack_off;
  let query = "";
  const save = async () => {
    const list = [...hidden].sort();
    const r = await call({ type: "set_pack", off, hidden: list });
    if (isErr(r)) { toast(r.message, true); return false; }
    content.pack_off = off;
    content.pack_hidden = list;
    for (const c of [saved && saved.content, draft && draft.content]) if (c) { c.pack_off = off; c.pack_hidden = list; }
    return true;
  };
  const list = h("div", { class: "vlist" });
  const count = h("p", { class: "hint" });
  const search = h("input", { type: "text", spellcheck: "false", placeholder: "Search the quotes", "aria-label": "Search the built-in quotes", oninput: () => { query = search.value.trim().toLowerCase(); paintList(); } });
  const showAll = h("button", { class: "btn small ghost", type: "button", onclick: async () => {
    const before = hidden;
    hidden = new Set();
    if (!(await save())) hidden = before;
    paintList();
  } }, "Show all again");
  const paintList = () => {
    const all = packQuotes || [];
    count.textContent = `${all.length - all.filter((q) => hidden.has(q.key)).length} of ${all.length} shown.`;
    showAll.hidden = hidden.size === 0;
    const rows = all.filter((q) => !query || q.text.toLowerCase().includes(query) || q.author.toLowerCase().includes(query));
    list.replaceChildren(...(rows.length ? rows.map((q) => {
      const shown = !hidden.has(q.key);
      const pill = h("button", { class: "pill", type: "button", "aria-pressed": String(shown), "aria-label": shown ? "Shown. Hide this quote" : "Hidden. Show this quote" }, shown ? "Shown" : "Hidden");
      pill.addEventListener("click", async () => {
        pill.disabled = true;
        if (shown) hidden.add(q.key); else hidden.delete(q.key);
        if (!(await save())) { if (shown) hidden.delete(q.key); else hidden.add(q.key); }
        pill.disabled = false;
        paintList();
      });
      return h("div", { class: "vrow" + (shown ? "" : " long") },
        h("div", { class: "vtext" }, h("p", {}, `“${q.text}”`), q.author ? h("strong", { class: "by" }, "— " + q.author) : null),
        pill);
    }) : [h("p", { class: "empty" }, "No quote matches that.")]));
  };
  const paint = () => {
    box.replaceChildren(
      row("Use the built-in quotes", off ? "Off: cards show only your own and your partners' quotes (and Suggested verses while verses are on)." : "Tap a quote to hide it. Your partners' share stays the same.",
        h("label", { class: "switch" },
          h("input", { type: "checkbox", role: "switch", checked: !off, onchange: async (e) => {
            off = !e.target.checked;
            if (!(await save())) { off = !off; e.target.checked = !off; return; }
            toast(off ? "Built-in quotes are off." : "Built-in quotes are on.");
            paint();
          } }),
          h("span", { class: "track" }))),
      off ? "" : h("div", { class: "stack" }, search, h("div", { class: "row-between" }, count, showAll), list));
    if (!off) paintList();
  };
  if (packQuotes) paint();
  else {
    box.append(h("p", { class: "muted" }, "Loading the quotes…"));
    window.__TAURI__.core.invoke("quote_pack").then((q) => { packQuotes = q; paint(); }, () => box.replaceChildren(h("p", { class: "error" }, "Couldn't load the built-in quotes.")));
  }
  return box;
}

// "1 Corinthians 10:13" before the picker's book list is loaded.
function verseRefPlain(v) {
  return typeof bible !== "undefined" && bible.books ? verseRef(v) : `${v.book} ${v.chapter}:${v.start}${v.end ? "–" + v.end : ""}`;
}

function settings() {
  const err = h("p", { class: "error", role: "alert" });
  const old = h("input", { type: "password", required: true, autocomplete: "off" });
  const a = h("input", { type: "password", required: true, minlength: "6", autocomplete: "off" });
  const b = h("input", { type: "password", required: true, minlength: "6", autocomplete: "off" });
  const form = h("form", { class: "stack", onsubmit: async (e) => {
    e.preventDefault();
    if (a.value.length < 6) return (err.textContent = "Use at least 6 characters.");
    if (a.value !== b.value) return (err.textContent = "The new passwords don't match.");
    const r = await call({ type: "change_password", old: old.value, new: a.value });
    old.value = a.value = b.value = "";
    if (isErr(r)) {
      if (r.code === "locked" || r.code === "internal") return handleError(r);
      return (err.textContent = r.message);
    }
    err.textContent = "";
    toast("Password changed.");
  } },
    h("label", { class: "field" }, h("span", {}, "Current password"), old),
    h("label", { class: "field" }, h("span", {}, "New password"), a),
    h("label", { class: "field" }, h("span", {}, "New password again"), b),
    err,
    h("div", {}, h("button", { class: "btn primary", type: "submit" }, "Change password")));
  return h("div", { class: "stack" },
    head("Settings"),
    panel("Who it's for",
      choices("mode", [
        ["self", "Myself", "I'm protecting myself, with an optional partner."],
        ["parent", "My child", "A parent holds the password and the remote controls."],
      ], () => draft.mode, (v) => (draft.mode = v))),
    panel("Password",
      h("p", { class: "hint" }, "Needed to change settings, pause, update or uninstall."),
      form,
      h("p", { class: "hint" }, "Forgot it? There's no reset link on purpose. A paired partner or parent can reset it from their phone, or give you a one-time uninstall token (enter it on the lock screen).")),
    panel(null,
      linkRow("speed", "Games and speed", "Screen scanning, game, battery and stream modes.", null),
      linkRow("improve", "Help improve block it.", "Share numbers (never what's on screen) to make blocking better.", draft.improve.share ? "On" : "Off"),
      linkRow("dev", "Developer mode", "Keep wrong blocks on this PC to test changes.", null),
      linkRow("storage", "Storage", "What block it. keeps on this PC, and deleting it.", null),
      linkRow("uninstall", "Uninstall or update", null, null)));
}

// ---------- S16d: help improve (opt-in numbers) + developer mode ----------

const IMPROVE_BODY = "When a block happens, or you press \u201cThis is wrong\u201d, block it. sends: the check that fired, its score, the kind of content, the app's name, your strictness, the time and whether you said it was wrong. Never screenshots, never what was on screen, never page titles or addresses, never your name or email. A random id groups your samples; it isn't tied to you.";

function improve() {
  const im = draft.improve;
  const sw = h("input", { type: "checkbox", role: "switch", checked: im.share, onchange: async (e) => {
    if (e.target.checked) {
      const yes = await ask({ title: "Share numbers to help", body: IMPROVE_BODY, ok: "Share numbers" });
      if (!yes) { e.target.checked = false; return; }
    }
    im.share = e.target.checked;
    changed();
  } });
  return h("div", { class: "stack" },
    subHead("Help improve block it.", "Off unless you turn it on. You can stop at any time."),
    panel("What's sent",
      h("p", { class: "muted" }, IMPROVE_BODY),
      h("p", { class: "hint" }, "Sent about every ten minutes, a few hundred bytes at a time, to block it.'s own database. Only the project can read it. Turning this off stops sending at once and drops anything not yet sent.")),
    panel(null, row("Share numbers", "Scores and counts only.", h("label", { class: "switch" }, sw, h("span", { class: "track" })))));
}

const fmtMB = (b) => (b / 1048576).toFixed(b < 10485760 ? 1 : 0) + " MB";

function dev() {
  const box = h("div", { class: "stack" },
    subHead("Developer mode", "For testing changes to blocking. Off by default."));
  const body = h("div", { class: "stack" }, panel(null, h("p", { class: "muted" }, "Checking…")));
  box.append(body);
  (async () => {
    const r = await call({ type: "get_dev" });
    if (isErr(r)) return handleError(r);
    body.replaceChildren(devPanels(strip(r), body));
  })();
  return box;
}

function devPanels(v, body) {
  const err = h("p", { class: "error", role: "alert" });
  const pw = h("input", { type: "password", required: true, autocomplete: "off" });
  const redraw = async () => {
    const r = await call({ type: "get_dev" });
    if (!isErr(r)) body.replaceChildren(devPanels(strip(r), body));
  };
  const flip = async () => {
    if (!pw.value) return (err.textContent = "Type your password to confirm.");
    const r = await call({ type: "set_dev_mode", password: pw.value, on: !v.enabled });
    pw.value = "";
    if (isErr(r)) {
      if (r.code === "internal") return handleError(r);
      return (err.textContent = r.message);
    }
    const c = await call({ type: "get_config" });
    if (!isErr(c)) { saved.dev = strip(c).dev; draft.dev = clone(saved.dev); }
    toast(v.enabled ? "Developer mode off." : "Developer mode on.");
    redraw();
  };
  const clear = async () => {
    if (!(await ask({ title: "Delete saved frames", body: "Every saved frame on this PC is deleted. This can't be undone.", ok: "Delete all", danger: true }))) return;
    const r = await call({ type: "clear_dev" });
    if (isErr(r)) return handleError(r);
    toast("Saved frames deleted.");
    body.replaceChildren(devPanels(strip(r), body));
  };
  return h("div", { class: "stack" },
    panel(v.enabled ? "On" : "Off",
      h("p", { class: "muted" }, "While it's on, pressing \u201cThis is wrong\u201d on a card saves that screen on this PC, with its scores, the check that fired, the app's name and the time. Only blocks you mark as wrong are saved, nothing else. Frames are encrypted, readable only by an administrator, and never leave this PC."),
      h("label", { class: "field" }, h("span", {}, "Password"), pw),
      err,
      h("div", {}, h("button", { class: "btn " + (v.enabled ? "ghost" : "primary"), type: "button", onclick: flip }, v.enabled ? "Turn off" : "Turn on"))),
    panel("Saved frames",
      row(`${v.frames} saved`, `${fmtMB(v.bytes)} of ${fmtMB(v.cap_bytes)}. The oldest go first when it's full.`,
        h("button", { class: "btn small ghost", type: "button", disabled: !v.frames, onclick: clear }, "Delete all")),
      h("p", { class: "hint" }, "Folder: C:\\ProgramData\\blockit\\dev. tools/eval can test changes against these (see its README).")));
}

// ---------- S16d: storage (what's on disk, sizes, caps, delete) ----------

// Same words in self and parent mode. `leaves`: what (if anything) is sent.
const STORES = {
  dev_frames: ["Developer mode frames", "Screens you marked as wrong while developer mode was on. Encrypted, readable only by an administrator. Never leave this PC."],
  events: ["Block history", "The time, kind and app of each block. With a partner, these counts are sent to them; nothing else leaves this PC. Anything not yet sent is kept when you delete."],
  stats: ["Stats and streaks", "Your streaks and daily counts. Only a weekly summary is sent, and only to a partner you paired. Deleting starts your streak again."],
  service_log: ["Service log", "What the background service did and when. No titles, addresses or screen text. Never leaves this PC."],
  agent_log: ["Screen checker log", "What the checker did on this Windows account. No titles, addresses or screen text. Never leaves this PC."],
  app_cache: ["App window cache", "This window's own browser data (no browsing history). Never leaves this PC."],
  settings: ["Settings and sign-in", "Your settings, the password check and the partner sign-in, encrypted. block it. can't run without them."],
  packs: ["Verse pack", "The Bible verses for the card (quotes are built into the app). Part of the install; never sent."],
  models: ["Detection models", "What checks the screen, on this PC. Part of the install; never sent."],
};
const ORDER = ["dev_frames", "events", "stats", "service_log", "agent_log", "app_cache", "settings", "packs", "models"];

function fmtSize(b) {
  if (b < 1024) return b + " B";
  if (b < 1048576) return Math.round(b / 1024) + " KB";
  if (b < 1073741824) return fmtMB(b);
  return (b / 1073741824).toFixed(1) + " GB";
}

function capText(it) {
  if (it.cap_bytes) return `Capped at ${fmtSize(it.cap_bytes)}; the oldest go first.`;
  if (it.cap_days) return `Keeps the last ${it.cap_days} days.`;
  return null;
}

async function localStorageItems() {
  try { return await window.__TAURI__.core.invoke("local_storage"); } catch { return []; }
}

function storage() {
  const box = h("div", { class: "stack" },
    subHead("Storage", "Everything block it. keeps on this PC. Sizes are checked only while this page is open."));
  const body = h("div", { class: "stack" }, panel(null, h("p", { class: "muted" }, "Checking…")));
  box.append(body);
  const load = async (req) => {
    const [r, local] = await Promise.all([call(req || { type: "get_storage" }), localStorageItems()]);
    if (isErr(r)) return handleError(r);
    body.replaceChildren(storagePanels([...strip(r).items, ...local], load));
  };
  load();
  return box;
}

function storagePanels(items, load) {
  const by = Object.fromEntries(items.map((it) => [it.id, it]));
  const total = items.reduce((a, it) => a + it.bytes, 0);
  const del = async (it) => {
    const [name] = STORES[it.id];
    const extra = it.id === "stats" ? " Your streak starts again." : it.id === "app_cache" ? " It's cleared the next time you open the app." : "";
    if (!(await ask({ title: "Delete " + name.toLowerCase(), body: `This deletes ${fmtSize(it.bytes)} from this PC.${extra} This can't be undone.`, ok: "Delete", danger: true }))) return;
    if (it.id === "agent_log" || it.id === "app_cache") {
      try { await window.__TAURI__.core.invoke("clear_local_store", { store: it.id }); }
      catch (e) { return toast(String(e), true); }
      toast(it.id === "app_cache" ? "Cleared the next time you open the app." : "Deleted.");
      return load();
    }
    toast("Deleted.");
    load({ type: "clear_store", store: it.id });
  };
  const rows = ORDER.filter((id) => by[id]).map((id) => {
    const it = by[id];
    const [name, line] = STORES[id];
    const cap = capText(it);
    const control = it.needed
      ? h("span", { class: "tag" }, "needed")
      : it.pending
        ? h("span", { class: "tag" }, "on next open")
        : h("button", { class: "btn small ghost", type: "button", disabled: !it.bytes, onclick: () => del(it) }, "Delete");
    return row(`${name} · ${fmtSize(it.bytes)}`, cap ? `${line} ${cap}` : line, control);
  });
  const frames = h("div", { class: "stack" });
  const showFrames = h("button", { class: "btn small ghost", type: "button", disabled: !(by.dev_frames && by.dev_frames.files), onclick: () => {
    showFrames.remove();
    devFrameList(frames, 0, load);
  } }, "Show saved frames");
  return h("div", { class: "stack" },
    panel(`${fmtSize(total)} in all`, ...rows,
      h("p", { class: "hint" }, "An installer downloaded by Update is deleted the next time the app opens. Uninstalling deletes all of this, unless you tick “Keep my stats”.")),
    panel("Developer mode frames",
      h("p", { class: "muted" }, "Frames are blurred until you tap them. A strong block keeps only its numbers, never the picture."),
      h("div", {}, showFrames), frames));
}

async function devFrameList(box, offset, load) {
  box.replaceChildren(h("p", { class: "muted" }, "Opening…"));
  const r = await call({ type: "list_dev_frames", offset });
  if (isErr(r)) return handleError(r);
  paintFrames(box, strip(r), load);
}

function paintFrames(box, v, load) {
  const SRC = { classifier: "image check", detector: "confirmed image check", window_title: "window title", process: "app", browser_url: "site", uia_text: "page text", ocr: "screen text" };
  const when = (ms) => new Date(ms).toLocaleString([], { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
  const cards = v.frames.map((f) => {
    const img = f.thumb
      ? h("img", { class: "devthumb blur", src: f.thumb, alt: "Saved frame", onclick: (e) => e.target.classList.toggle("blur") })
      : h("div", { class: "devthumb none" }, "numbers only");
    const score = f.score != null ? ` · score ${f.score.toFixed(2)}` : "";
    const rm = async () => {
      if (!(await ask({ title: "Delete this frame", body: "It's deleted from this PC. This can't be undone.", ok: "Delete", danger: true }))) return;
      const r = await call({ type: "delete_dev_frame", name: f.name, offset: v.offset });
      if (isErr(r)) return handleError(r);
      toast("Frame deleted.");
      paintFrames(box, strip(r), load);
      load();
    };
    return h("div", { class: "devframe" }, img,
      h("div", { class: "text" },
        h("strong", {}, f.app || "Unknown app"),
        h("span", {}, `${when(f.at_ms)} · ${SRC[f.source] || f.source}${score} · ${STRICT[f.strictness] || f.strictness} · ${fmtSize(f.bytes)}`)),
      h("button", { class: "btn small ghost", type: "button", onclick: rm }, "Delete"));
  });
  const pager = h("div", { class: "btn-row" },
    v.offset > 0 && h("button", { class: "btn small ghost", type: "button", onclick: () => devFrameList(box, Math.max(0, v.offset - 8), load) }, "← Newer"),
    v.offset + v.frames.length < v.total && h("button", { class: "btn small ghost", type: "button", onclick: () => devFrameList(box, v.offset + 8, load) }, "Older →"));
  box.replaceChildren(
    h("p", { class: "hint" }, v.total ? `${v.offset + 1}–${v.offset + v.frames.length} of ${v.total}, newest first.` : "No saved frames."),
    ...cards, pager);
}

// Same words in the app and in Windows' Uninstall (index.html #keep-stats).
const KEEP_STATS = "Keep my stats (streaks and daily counts) on this PC. Everything else block it. kept is deleted.";

function uninstall() {
  return h("div", { class: "stack" }, subHead("Uninstall or update"), uninstallPanel());
}

function uninstallPanel() {
  const err = h("p", { class: "error", role: "alert" });
  const pw = h("input", { type: "password", required: true, autocomplete: "off" });
  const keep = h("input", { type: "checkbox" });
  async function go(update) {
    if (!pw.value) return (err.textContent = "Type your password to confirm.");
    if (!update && !(await ask({ title: "Uninstall block it", body: "SafeSearch, the browser locks and family DNS are removed too.", ok: "Uninstall", danger: true }))) return;
    const r = await approveUninstall({ with: "password", password: pw.value });
    pw.value = "";
    if (isErr(r)) {
      if (r.code === "internal") return handleError(r);
      return (err.textContent = r.message);
    }
    err.textContent = "";
    if (update) return toast("Updates allowed for 10 minutes. Run the new installer now.");
    const problem = await startUninstaller(keep.checked);
    if (problem) err.textContent = problem;
  }
  return panel(null,
    h("p", { class: "muted" }, "Uninstalling removes block it. and what it changed on this PC: SafeSearch, the browser locks and family DNS. An update keeps everything. Either one needs your password, and Windows will ask for an administrator's OK."),
    h("label", { class: "field" }, h("span", {}, "Password"), pw),
    h("label", { class: "keep" }, keep, h("span", {}, KEEP_STATS)),
    err,
    h("div", { class: "btn-row" },
      h("button", { class: "btn primary", type: "button", onclick: () => go(false) }, "Uninstall block it."),
      h("button", { class: "btn ghost", type: "button", onclick: () => go(true) }, "Allow an update")));
}

const RENDER = { home, numbers, blocking, schedules, allowed, locks, people, card, settings, speed, uninstall, improve, dev, storage };

function render() {
  if (!draft) return;
  const nav = $("nav");
  nav.replaceChildren(...NAV.map(([id, label]) => h("li", {},
    h("a", { href: "#" + id, "aria-current": id === tabOf(page) ? "page" : false, onclick: (e) => { e.preventDefault(); go(id); } },
      label, id === "home" && status && status.paused_until_ms > Date.now() && h("span", { class: "pip", title: "Paused" })))));
  const main = $("page");
  const keep = main.scrollTop;
  main.replaceChildren(RENDER[page]());
  main.scrollTop = keep;
  updateSavebar();
}

function go(id) {
  page = id;
  $("page").scrollTop = 0;
  render();
  $("page").focus({ preventScroll: true });
}

start();

// QR code for the pairing link, drawn here (vendor/qrcode.js, MIT): no QR
// web service, nothing leaves the PC. The phone's camera opens the link.
function pairQr(text) {
  if (typeof qrcode !== "function") return null;
  const qr = qrcode(0, "M");
  qr.addData(text, "Byte");
  qr.make();
  const n = qr.getModuleCount();
  const size = n + 8;
  let d = "";
  for (let r = 0; r < n; r++) for (let c = 0; c < n; c++) if (qr.isDark(r, c)) d += `M${c + 4} ${r + 4}h1v1h-1z`;
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  svg.setAttribute("viewBox", `0 0 ${size} ${size}`);
  svg.setAttribute("class", "pair-qr");
  svg.setAttribute("role", "img");
  svg.setAttribute("aria-label", "Pairing QR code");
  svg.setAttribute("shape-rendering", "crispEdges");
  const bg = document.createElementNS(ns, "rect");
  bg.setAttribute("width", size);
  bg.setAttribute("height", size);
  bg.setAttribute("fill", "#fff");
  const p = document.createElementNS(ns, "path");
  p.setAttribute("d", d);
  p.setAttribute("fill", "#0b0b0b");
  svg.append(bg, p);
  return svg;
}
