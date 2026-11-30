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
let page = "overview";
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
  for (const v of ["busy", "unlock", "token", "setup", "down", "remove"]) $("gate-" + v).hidden = v !== view;
  clearInterval(statusTimer);
  const focus = { unlock: "unlock-pw", setup: "setup-pw", token: "token-input", remove: "remove-pw" }[view];
  if (focus) setTimeout(() => $(focus).focus(), 30);
}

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
  if (!status.password_set) return showGate("setup");
  if (!status.unlocked) return showGate("unlock");
  await openApp();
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
  $("app").hidden = false;
  await refreshStatus();
  render();
  bumpIdle();
  clearInterval(statusTimer);
  statusTimer = setInterval(() => { if (!document.hidden) refreshStatus(true); }, 5000);
}

async function refreshStatus(rerenderOverview) {
  const r = await call({ type: "get_status" });
  if (isErr(r)) return;
  status = strip(r);
  if (!status.unlocked && !$("app").hidden) return lockNow("Locked after 5 minutes without use.");
  if (rerenderOverview && page === "overview") render();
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

$("gate-setup").addEventListener("submit", async (e) => {
  e.preventDefault();
  const a = $("setup-pw").value, b = $("setup-pw2").value;
  const err = $("setup-error");
  if (a.length < 6) return (err.textContent = "Use at least 6 characters.");
  if (a !== b) return (err.textContent = "The two passwords don't match.");
  const btn = e.submitter || e.target.querySelector("button");
  btn.disabled = true;
  const r = await call({ type: "setup_password", password: a });
  btn.disabled = false;
  $("setup-pw").value = $("setup-pw2").value = "";
  if (isErr(r)) {
    if (r.code === "password_already_set") return start();
    return (err.textContent = r.message);
  }
  err.textContent = "";
  const mode = document.querySelector('input[name="setup-mode"]:checked').value;
  const c = await call({ type: "get_config" });
  if (!isErr(c) && mode === "parent") {
    const cfg = strip(c);
    cfg.mode = "parent";
    cfg.strictness = "strict";
    cfg.protection.block_incognito = true;
    await call({ type: "set_config", ...cfg });
  }
  await openApp();
  toast("Password set. block it. is protecting this device.");
});

// ---------- uninstall (S11) ----------
// The service approves the uninstall for 10 minutes (password typed again,
// or a partner's one-time token); then the app starts the installer's
// uninstall and closes, so its own files aren't in use.

async function approveUninstall(proof) {
  return call({ type: "approve_uninstall", proof });
}

async function startUninstaller() {
  const tauri = window.__TAURI__;
  try {
    await tauri.core.invoke("run_uninstaller");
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
  const problem = await startUninstaller();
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
  const problem = await startUninstaller();
  err.textContent = problem || "";
});

$("retry").addEventListener("click", start);
$("lock").addEventListener("click", () => {
  if (dirty() && !confirm("Lock without saving your changes?")) return;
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

function row(title, sub, control) {
  return h("div", { class: "row" },
    h("div", { class: "text" }, h("strong", {}, title), sub && h("span", {}, sub)),
    control);
}

function panel(title, ...kids) {
  return h("section", { class: "panel" }, title && h("h3", {}, title), ...kids);
}

function head(eyebrow, title, sub) {
  return h("header", { class: "page-head" },
    h("span", { class: "eyebrow" }, eyebrow),
    h("h1", {}, title, h("span", { class: "red" }, ".")),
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

const PAGES = [
  ["overview", "Overview"],
  ["protection", "Protection"],
  ["schedules", "Schedules"],
  ["allowed", "Allowed"],
  ["performance", "Performance"],
  ["system", "System"],
  ["partner", "Partner"],
  ["reporting", "Reporting"],
  ["quotes", "Quotes"],
  ["password", "Password"],
];

const STRICT = { relaxed: "Relaxed", standard: "Standard", strict: "Strict" };

function fmtTime(ms) {
  return new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

function overview() {
  const s = status || {};
  const paused = s.paused_until_ms && s.paused_until_ms > Date.now();
  const running = s.agents_connected > 0;
  const kind = paused ? "paused" : running ? "on" : "off";
  const title = paused ? `Paused until ${fmtTime(s.paused_until_ms)}` : running ? "Protecting" : "Not running";
  const sub = paused
    ? "Filtering is off for now. It turns itself back on."
    : running
      ? "block it. is watching the screen on this device."
      : "The service is up, but no screen watcher is connected yet. It starts within a few seconds of signing in.";

  const actions = h("div", { class: "actions" });
  if (paused) {
    actions.append(h("button", { class: "btn small", type: "button", onclick: () => pause(0) }, "Resume now"));
  } else {
    for (const m of [15, 30, 60]) actions.append(h("button", { class: "btn small ghost", type: "button", onclick: () => pause(m) }, `Pause ${m} min`));
  }

  return h("div", { class: "stack" },
    head("Status", "Overview"),
    h("section", { class: "hero " + kind },
      h("h2", {}, h("span", { class: "live" }), title, h("span", { class: kind === "on" ? "red" : "" }, ".")),
      h("p", {}, sub),
      h("div", { class: "facts" },
        h("span", { class: "tag" }, `${STRICT[s.effective_strictness] || "Standard"} now`),
        h("span", { class: "tag" }, saved.mode === "parent" ? "Parent mode" : "Self mode"),
        s.paired && h("span", { class: "tag" }, "Partner paired")),
      actions),
    panel("Pausing",
      h("p", { class: "muted" }, "A pause lasts at most an hour and ends by itself. Each pause is written to this device's log, and a paired partner sees it.")));
}

async function pause(minutes) {
  const r = await call(minutes ? { type: "pause", minutes } : { type: "resume" });
  if (isErr(r)) return handleError(r);
  status = strip(r);
  render();
  toast(minutes ? `Paused for ${minutes} minutes.` : "Filtering is back on.");
}

function protection() {
  return h("div", { class: "stack" },
    head("Protection", "How strict", "What gets covered. Text, sites and the screen are all checked; this sets how cautious they are."),
    panel("Strictness",
      choices("strictness", [
        ["relaxed", "Relaxed", "Fewer false blocks. Only clearly explicit content."],
        ["standard", "Standard", "The default. Explicit images, video and text."],
        ["strict", "Strict", "Also suggestive content. Best for children."],
      ], () => draft.strictness, (v) => (draft.strictness = v)),
      h("p", { class: "hint" }, "Schedules can make it stricter at set times, never looser.")),
    panel("Who it's for",
      choices("mode", [
        ["self", "Myself", "I'm protecting myself, with an optional partner."],
        ["parent", "My child", "A parent holds the password and the remote controls."],
      ], () => draft.mode, (v) => (draft.mode = v))),
    panel("When something is blocked",
      row("Close the tab", "Close the browser tab (or hide the window) at once, instead of only covering it.",
        toggle(() => draft.protection.close_tab, (v) => (draft.protection.close_tab = v)))));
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
      const level = h("select", { "aria-label": "Strictness", onchange: (e) => { s.strictness = e.target.value; changed(); } },
        ...Object.entries(STRICT).map(([v, l]) => h("option", { value: v, selected: s.strictness === v }, l)));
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
    head("Protection", "Schedules", "Stricter at set times, for example at night. A window that ends before it starts runs past midnight. The same start and end means all day."),
    panel(null, list,
      h("div", {}, h("button", { class: "btn small primary", type: "button", onclick: () => {
        draft.schedules.push({ name: "Night", days: [...DAYS], start: "22:00", end: "06:00", strictness: "strict" });
        paint(); changed();
      } }, "Add a schedule"))));
}

function allowed() {
  return h("div", { class: "stack" },
    head("Exceptions", "Allowed", "Things block it. never scans, for work that needs it (art, anatomy, medicine)."),
    panel("Apps",
      h("p", { class: "hint" }, "The screen isn't scanned while these are in front. Use the program's file name."),
      listEditor(draft.allowlist.apps, "blender.exe", cleanApp, validApp)),
    panel("Sites",
      h("p", { class: "hint" }, "A site also covers its subdomains. Known adult sites stay blocked even if listed here."),
      listEditor(draft.allowlist.domains, "example.com", cleanDomain, validDomain)));
}

function performance() {
  const p = draft.performance;
  return h("div", { class: "stack" },
    head("Performance", "Performance", "block it. is built to stay out of the way. These trade a little coverage for less work."),
    panel("Screen scanning",
      row("Scan the screen", "Look at images and video in every app. Turning this off leaves only site, title and text checks.", toggle(() => p.pixel_scan, (v) => (p.pixel_scan = v))),
      row("Read text in images", "Read words on screen outside browsers (Windows' own text recognition, on this device).", toggle(() => p.ocr, (v) => (p.ocr = v))),
      row("Use the graphics card", "Usually slower on small models. Leave off unless it helps on your PC.", toggle(() => p.use_gpu, (v) => (p.use_gpu = v))),
      h("p", { class: "hint" }, "Changing these restarts the screen watcher for a moment.")),
    panel("Modes",
      row("Game mode", "Auto: lighter checks while a known game is full screen. On: any full-screen app that isn't a browser or video app.", seg(TOGGLE3, () => p.game_mode, (v) => (p.game_mode = v))),
      row("Battery mode", "Auto: scan less often on battery.", seg(TOGGLE3, () => p.battery_mode, (v) => (p.battery_mode = v))),
      row("Show the card on streams", "Auto: while OBS or another recorder runs, the block card shows in the recording instead of what it covers.", seg(TOGGLE3, () => p.card_in_capture, (v) => (p.card_in_capture = v)))),
    panel("My games",
      h("p", { class: "hint" }, "Games block it. doesn't recognise by itself. Use the program's file name."),
      listEditor(p.games, "eldenring.exe", cleanApp, validApp)));
}

function system() {
  const pr = draft.protection;
  return h("div", { class: "stack" },
    head("System", "System", "Locks around the browser so the filter can't be stepped around."),
    panel("Search and DNS",
      row("SafeSearch", "Force SafeSearch on Google, Bing, DuckDuckGo and YouTube (YouTube is strict on Strict, moderate otherwise).", toggle(() => pr.safe_search, (v) => (pr.safe_search = v))),
      row("Family DNS", "Use Cloudflare for Families (1.1.1.3) for the whole device. Turning it off puts your old DNS back.", toggle(() => pr.family_dns, (v) => (pr.family_dns = v)))),
    panel("Browsers",
      row("Turn off secure DNS in browsers", "Browsers' own DNS would skip the checks above.", toggle(() => pr.disable_browser_doh, (v) => (pr.disable_browser_doh = v))),
      row("Block private windows", "No incognito, InPrivate or private windows.", toggle(() => pr.block_incognito, (v) => (pr.block_incognito = v))),
      h("p", { class: "hint" }, "Works in Chrome, Edge, Brave and Firefox. They'll say they're \"managed by your organization\": that's block it. A browser that was already open may need a restart."),
      h("p", { class: "hint" }, "If any of these are changed outside block it., they're put back within seconds.")));
}

function reporting() {
  const r = draft.reporting;
  return h("div", { class: "stack" },
    head("Partner", "Reporting", "What a paired partner can see. Never screenshots, never what was on screen."),
    panel(null,
      row("Block counts", "How many blocks, when, and in which app.", toggle(() => r.send_block_counts, (v) => (r.send_block_counts = v))),
      row("Site names", "Also the site's name, for blocks in a browser.", toggle(() => r.include_domains, (v) => (r.include_domains = v))),
      row("Weekly summary", "A short weekly email with the counts.", toggle(() => r.weekly_summary, (v) => (r.weekly_summary = v))),
      h("p", { class: "hint" }, status && status.paired ? "A partner is paired." : "Nothing is sent: no partner is paired yet (see Partner).")));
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

function partnerPage() {
  const box = h("div", { class: "stack" },
    head("Partner", "Partner", "Someone you trust can see counts and alerts, and help from their phone. Never screenshots, never what was on screen."));
  const body = h("div", { class: "stack" }, panel(null, h("p", { class: "muted" }, "Checking…")));
  box.append(body);
  const fill = async () => {
    const v = await loadRemote();
    if (page !== "partner") return;
    body.replaceChildren(...partnerPanels(v));
  };
  fill();
  clearInterval(remoteTimer);
  // While a code is on screen, watch for the partner to appear.
  remoteTimer = setInterval(() => {
    if (page !== "partner") return clearInterval(remoteTimer);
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
  const seen = v.last_checkin_ms ? `Last in touch at ${fmtTime(v.last_checkin_ms)}.` : "Not in touch yet.";
  out.push(panel("Online",
    h("p", { class: v.problem ? "error" : "muted" }, v.problem || `${seen} ${v.live ? "Partner actions arrive instantly." : "Partner actions arrive within a minute."}`)));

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
  out.push(panel("Add a partner",
    h("p", { class: "muted" }, v.partners.length ? "Up to 5 partners." : "No partner yet. Make a code and give it to them."),
    codeBox, err,
    h("div", {}, h("button", { class: "btn primary", type: "button", onclick: async () => {
      err.textContent = "";
      const r = await call({ type: "create_pairing_code" });
      if (isErr(r)) return r.code === "locked" ? handleError(r) : (err.textContent = r.message);
      pairing = strip(r);
      showCode();
    } }, pairing ? "New code" : "Show a pairing code"))));

  if (v.partners.length) {
    pairing = null;
    out.push(panel("Partners", ...v.partners.map((p) => row(p.display_name,
      `${p.role === "parent" ? "Parent" : "Accountability partner"} since ${new Date(p.paired_at_ms).toLocaleDateString()}`,
      h("button", { class: "btn small ghost", type: "button", onclick: async () => {
        if (!confirm(`Remove ${p.display_name}? They'll be told, and your other partners will see it.`)) return;
        const r = await call({ type: "remove_partner", partner_id: p.user_id });
        if (isErr(r)) return handleError(r);
        remote = strip(r);
        toast(`${p.display_name} was removed.`);
        render();
      } }, "Remove")))));
  }

  out.push(panel("Turn off online features",
    h("p", { class: "muted" }, "Your partners are told first. Protection on this PC keeps working."),
    h("div", {}, h("button", { class: "btn ghost", type: "button", onclick: async () => {
      if (!confirm("Turn off online features? Your partners will be told.")) return;
      const r = await call({ type: "disable_remote" });
      if (isErr(r)) return handleError(r);
      remote = strip(r);
      pairing = null;
      toast("Online features are off.");
      render();
    } }, "Turn off"))));
  return out;
}

function quotes() {
  return h("div", { class: "stack" },
    head("Block card", "Quotes", "A short quote on every block card."),
    h("section", { class: "panel soon" },
      h("h3", {}, "Your own quotes ", h("span", { class: "tag red" }, "Coming soon")),
      h("p", { class: "muted" }, "block it. will ship with a large pack of encouraging quotes. Here you'll be able to add your own, and a partner can add theirs from their phone.")));
}

function password() {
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
    head("Security", "Password", "Needed to change settings, pause, update or uninstall."),
    panel(null, form),
    uninstallPanel(),
    panel("Forgot it?", h("p", { class: "muted" }, "There's no reset link on purpose. A paired partner can reset it from their phone, or give you a one-time uninstall token (enter it on the lock screen).")));
}

function uninstallPanel() {
  const err = h("p", { class: "error", role: "alert" });
  const pw = h("input", { type: "password", required: true, autocomplete: "off" });
  async function go(update) {
    if (!pw.value) return (err.textContent = "Type your password to confirm.");
    if (!update && !confirm("Uninstall block it.? SafeSearch, the browser locks and family DNS are removed too.")) return;
    const r = await approveUninstall({ with: "password", password: pw.value });
    pw.value = "";
    if (isErr(r)) {
      if (r.code === "internal") return handleError(r);
      return (err.textContent = r.message);
    }
    err.textContent = "";
    if (update) return toast("Updates allowed for 10 minutes. Run the new installer now.");
    const problem = await startUninstaller();
    if (problem) err.textContent = problem;
  }
  return panel("Uninstall or update",
    h("p", { class: "muted" }, "Uninstalling removes block it. and what it changed on this PC: SafeSearch, the browser locks and family DNS. An update keeps everything. Either one needs your password, and Windows will ask for an administrator's OK."),
    h("label", { class: "field" }, h("span", {}, "Password"), pw),
    err,
    h("div", { class: "btn-row" },
      h("button", { class: "btn primary", type: "button", onclick: () => go(false) }, "Uninstall block it."),
      h("button", { class: "btn ghost", type: "button", onclick: () => go(true) }, "Allow an update")));
}

const RENDER = { overview, protection, schedules, allowed, performance, system, partner: partnerPage, reporting, quotes, password };

function render() {
  if (!draft) return;
  const nav = $("nav");
  nav.replaceChildren(...PAGES.map(([id, label]) => h("li", {},
    h("a", { href: "#" + id, "aria-current": id === page ? "page" : false, onclick: (e) => { e.preventDefault(); go(id); } },
      label, id === "overview" && status && status.paused_until_ms > Date.now() && h("span", { class: "pip", title: "Paused" })))));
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
