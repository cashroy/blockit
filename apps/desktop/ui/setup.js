// block it. app: first-run setup (S15).
//
// 1. One screen: sign in (a parent setting up a child's PC) beside a live
//    pairing QR for a phone, and "Use on my own (Self mode)" under both.
//    Signing in here uses the parent's session once to claim this PC's own
//    code, then signs it out (account.rs): the PC never keeps their login.
// 2. Who it's for (Myself / My child).
// 3. "Show Bible verses?" (Yes / No, nothing pre-chosen; changeable later
//    without the password).
// 4. The block it. password.
// 5. macOS only (S24): Screen Recording and Accessibility for the checker.
// Before a password exists the service lets the app set these up.
"use strict";

const setup = {
  step: "connect",
  mode: null,        // "self" | "parent" chosen or implied
  how: null,         // "account" | "qr" | "self"
  pairing: null,     // { code, expires_at_ms }
  timers: [],
  busy: false,
};

function setupClearTimers() {
  setup.timers.forEach((t) => clearInterval(t));
  setup.timers = [];
}

function showSetup(step) {
  setupClearTimers();
  if (step) setup.step = step;
  $("gate").hidden = true;
  $("app").hidden = true;
  $("support").hidden = true;
  const root = $("setup");
  root.hidden = false;
  const view = { connect: setupConnect, mode: setupMode, verses: setupVerses, password: setupPassword, permissions: setupPermissions }[setup.step]();
  root.replaceChildren(
    h("div", { class: "brand setup-brand" }, "block it", h("span", { class: "dot" }, ".")),
    view);
  const f = root.querySelector("[autofocus]");
  if (f) setTimeout(() => f.focus(), 30);
}

const invoke = (cmd, args) => window.__TAURI__.core.invoke(cmd, args);

// ---------- 1. sign in + QR ----------

function setupConnect() {
  let signUp = false;
  const email = h("input", { type: "text", autocomplete: "off", spellcheck: "false", inputmode: "email", autofocus: true, "aria-label": "Email" });
  const pw = h("input", { type: "password", autocomplete: "off", "aria-label": "Password" });
  const msg = h("p", { class: "error", role: "alert" });
  const submit = h("button", { class: "btn primary wide", type: "submit" }, "Sign in");
  const toggle = h("button", { class: "textlink", type: "button" }, "New here? Create an account");
  const google = h("button", { class: "btn ghost wide", type: "button" }, "Continue with Google");

  const qrBox = h("div", { class: "qr-box" }, h("div", { class: "qr-wait" }, "Getting a code…"));

  const setBusy = (on, text) => {
    setup.busy = on;
    for (const b of [submit, google]) b.disabled = on;
    msg.className = on ? "hint" : "error";
    msg.textContent = text || "";
  };

  toggle.addEventListener("click", () => {
    signUp = !signUp;
    submit.textContent = signUp ? "Create account" : "Sign in";
    toggle.textContent = signUp ? "Have an account? Sign in" : "New here? Create an account";
    msg.textContent = "";
  });

  const form = h("form", { class: "setup-form", autocomplete: "off", onsubmit: async (e) => {
    e.preventDefault();
    if (setup.busy) return;
    const em = email.value.trim();
    if (!/^[^@\s]+@[^@\s]+\.[^@\s]+$/.test(em)) return (msg.textContent = "Type your email address.");
    if (!pw.value) return (msg.textContent = "Type your password.");
    if (signUp) {
      if (pw.value.length < 10) return (msg.textContent = "Use at least 10 characters.");
      setBusy(true, "Creating your account…");
      try {
        await invoke("account_sign_up", { email: em, password: pw.value });
        pw.value = "";
        signUp = false;
        submit.textContent = "Sign in";
        toggle.textContent = "New here? Create an account";
        setBusy(false);
        msg.className = "hint";
        msg.textContent = `We emailed ${em} a link. Open it, then sign in here.`;
      } catch (err) {
        setBusy(false, String(err));
      }
      return;
    }
    if (!setup.pairing) return (msg.textContent = "Still getting this PC online. Try again in a moment.");
    setBusy(true, "Signing in…");
    try {
      const out = await invoke("account_pair", { email: em, password: pw.value, code: setup.pairing.code });
      pw.value = "";
      signedIn(out);
    } catch (err) {
      pw.value = "";
      setBusy(false, String(err));
    }
  } },
    h("label", { class: "field" }, h("span", {}, "Email"), email),
    h("label", { class: "field" }, h("span", {}, "Password"), pw),
    msg, submit, google, toggle);

  google.addEventListener("click", async () => {
    if (setup.busy) return;
    if (!setup.pairing) return (msg.textContent = "Still getting this PC online. Try again in a moment.");
    setBusy(true, "Finish signing in in your web browser…");
    try {
      signedIn(await invoke("google_pair", { code: setup.pairing.code }));
    } catch (err) {
      setBusy(false, String(err));
    }
  });

  // S15b: paired at once, or "Who is this PC for?" when the account already
  // looks after someone (one of their people, or someone new).
  function signedIn(out) {
    if (out.name) return paired("account", out.name);
    const err = h("p", { class: "error", role: "alert" });
    const pick = (person) => async (e) => {
      if (setup.busy) return;
      setup.busy = true;
      e.currentTarget.disabled = true;
      err.textContent = "";
      try {
        paired("account", await invoke("account_pair_finish", { code: setup.pairing.code, person }));
      } catch (x) {
        setup.busy = false;
        e.currentTarget.disabled = false;
        err.textContent = String(x);
      }
    };
    form.replaceChildren(
      h("h2", {}, "Who is this PC for?"),
      h("p", { class: "hint" }, "Their quotes and verses will show here too."),
      ...out.people.map((p) => h("button", { class: "btn ghost wide", type: "button", onclick: pick(p.id) }, p.name)),
      h("button", { class: "btn ghost wide", type: "button", onclick: pick(null) }, "Someone new"),
      err,
      h("button", { class: "textlink", type: "button", onclick: async () => {
        await invoke("account_pair_cancel").catch(() => {});
        showSetup("connect");
      } }, "Back"));
    setup.busy = false;
  }

  // Live code: online features on, a fresh code, refreshed before it ends.
  async function freshCode() {
    const r = await call({ type: "create_pairing_code" });
    if (isErr(r)) {
      qrBox.replaceChildren(h("p", { class: "hint qr-wait" }, r.code === "offline" ? "Offline, so the phone code isn't available. You can still use block it. on your own." : r.message));
      return;
    }
    setup.pairing = strip(r);
    const site = window.BLOCKIT_SITE;
    const link = site ? `${site.siteUrl}/app/#/pair/${setup.pairing.code}` : null;
    qrBox.replaceChildren(
      link ? pairQr(link) : h("div", { class: "qr-wait" }),
      h("p", { class: "qr-line" }, "or scan with your phone"),
      h("p", { class: "qr-code", "aria-label": "Pairing code" }, setup.pairing.code));
  }
  (async () => {
    let v = await loadRemote();
    if (v && !v.enabled) {
      let name = MAC ? "Mac" : "Windows PC";
      try { name = await invoke("computer_name"); } catch { /* default */ }
      const r = await call({ type: "enable_remote", device_name: name });
      if (isErr(r)) {
        qrBox.replaceChildren(h("p", { class: "hint qr-wait" }, r.code === "offline" ? "Offline, so the phone code isn't available. You can still use block it. on your own." : r.message));
        return;
      }
      v = strip(r);
    }
    if (setup.step !== "connect") return;
    await freshCode();
    setup.timers.push(setInterval(freshCode, 9 * 60 * 1000));
    // Someone scanned it (or the sign-in above went through).
    setup.timers.push(setInterval(async () => {
      if (setup.step !== "connect" || document.hidden) return;
      const r = await loadRemote();
      if (r && r.partners.length && !setup.busy) paired("qr", r.partners[0].display_name);
    }, 3000));
  })();

  return h("section", { class: "setup-connect" },
    h("h1", {}, "Who's looking out for you?"),
    h("p", { class: "lead" }, "Setting up a child's PC? Sign in. Got a partner you trust? They scan the code with their phone. They'll see counts and alerts, never what was on your screen."),
    h("div", { class: "setup-split" }, form, qrBox),
    h("button", { class: "textlink small", type: "button", onclick: selfMode }, "Use on my own (Self mode)"));
}

async function paired(how, name) {
  setupClearTimers();
  setup.how = how;
  setup.partnerName = name;
  // Signing in on this PC = a parent setting up a child's PC.
  setup.mode = how === "account" ? "parent" : null;
  showSetup("mode");
}

async function selfMode() {
  if (setup.busy) return;
  setupClearTimers();
  setup.how = "self";
  setup.mode = "self";
  // No account: online features off again (nothing was paired).
  const v = await loadRemote();
  if (v && v.enabled && !v.partners.length) await call({ type: "disable_remote" });
  await applyMode("self");
  showSetup("verses");
}

// ---------- 2. who it's for ----------

async function applyMode(mode) {
  const c = await call({ type: "get_config" });
  if (isErr(c)) return;
  const cfg = strip(c);
  if (cfg.mode === mode) return;
  cfg.mode = mode;
  cfg.strictness = mode === "parent" ? "strict" : "standard";
  cfg.protection.block_incognito = mode === "parent";
  await call({ type: "set_config", ...cfg });
}

function setupMode() {
  const err = h("p", { class: "error", role: "alert" });
  const go = h("button", { class: "btn primary", type: "button", onclick: async () => {
    if (!setup.mode) return (err.textContent = "Choose one.");
    go.disabled = true;
    await applyMode(setup.mode);
    showSetup("verses");
  } }, "Continue");
  const opt = (value, title, sub) => h("label", { class: "choice" },
    h("input", { type: "radio", name: "setup-mode", value, checked: setup.mode === value, onchange: () => { setup.mode = value; err.textContent = ""; } }),
    h("strong", {}, title), h("span", {}, sub));
  const who = setup.partnerName || "your partner";
  return h("section", { class: "setup-step" },
    setup.partnerName ? h("p", { class: "lead" }, `Paired with ${setup.partnerName}.`) : "",
    h("h1", {}, "Who is this PC for?"),
    h("div", { class: "choices stacked", role: "radiogroup", "aria-label": "Who it's for" },
      opt("self", "Myself", setup.how === "self"
        ? "You hold the password. You can add a partner later from People."
        : `You hold the password. If you forget it, ${who} can reset it from their phone.`),
      opt("parent", "My child", "It starts at Strict and blocks private windows. The parent holds the password.")),
    err, h("div", {}, go));
}

// ---------- 3. verses ----------

function setupVerses() {
  const err = h("p", { class: "error", role: "alert" });
  // Nothing pre-chosen (owner): both options carry equal weight.
  let on = null;
  const go = h("button", { class: "btn primary", type: "button", onclick: async () => {
    if (on === null) return (err.textContent = "Choose one.");
    go.disabled = true;
    const r = await call({ type: "set_verses", on });
    go.disabled = false;
    if (isErr(r)) return (err.textContent = r.message);
    showSetup("password");
  } }, "Continue");
  const opt = (value, title, sub) => h("label", { class: "choice" },
    h("input", { type: "radio", name: "setup-verses", onchange: () => { on = value; err.textContent = ""; } }),
    h("strong", {}, title), h("span", {}, sub));
  return h("section", { class: "setup-step" },
    h("h1", {}, "Show Bible verses?"),
    h("div", { class: "choices stacked", role: "radiogroup", "aria-label": "Bible verses" },
      opt(true, "Yes, show verses", "Short verses from the World English Bible, on the block card and the “I'm struggling” screen, next to the quotes."),
      opt(false, "No, just quotes", "The card shows quotes only.")),
    h("p", { class: "hint" }, "You can change this later in Block card, without the password."),
    err, h("div", {}, go));
}

// ---------- 4. password ----------

function setupPassword() {
  const a = h("input", { type: "password", required: true, minlength: "6", autofocus: true, autocomplete: "off" });
  const b = h("input", { type: "password", required: true, minlength: "6", autocomplete: "off" });
  const err = h("p", { class: "error", role: "alert" });
  const form = h("form", { class: "setup-step", autocomplete: "off", onsubmit: async (e) => {
    e.preventDefault();
    if (a.value.length < 6) return (err.textContent = "Use at least 6 characters.");
    if (a.value !== b.value) return (err.textContent = "The two passwords don't match.");
    const btn = e.submitter || form.querySelector("button[type=submit]");
    btn.disabled = true;
    const r = await call({ type: "setup_password", password: a.value });
    a.value = b.value = "";
    btn.disabled = false;
    if (isErr(r)) {
      if (r.code === "password_already_set") return start();
      return (err.textContent = r.message);
    }
    if (permissionsMissing()) return showSetup("permissions");
    $("setup").hidden = true;
    await openApp();
    toast("Password set. block it. is protecting this PC.");
  } },
    h("h1", {}, "Set a password"),
    h("p", { class: "lead" }, setup.mode === "parent"
      ? "It's needed to change settings, pause or uninstall. Keep it to yourself."
      : setup.partnerName
        ? `It's needed to change settings, pause or uninstall. If you forget it, ${setup.partnerName} can reset it from their phone.`
        : "It's needed to change settings, pause or uninstall. Without a partner, no one can reset it, so pick one you'll remember."),
    // Owner, 2026-12-02: signed in with Google, then thought the passkey was
    // the password. Say it plainly.
    h("p", { class: "hint" }, "This is separate from your Google or website sign-in: it only unlocks block it. on this PC."),
    h("label", { class: "field" }, h("span", {}, "Password"), a),
    h("label", { class: "field" }, h("span", {}, "Password again"), b),
    err,
    h("div", {}, h("button", { class: "btn primary", type: "submit" }, "Set password")));
  return form;
}

// ---------- 5. macOS: two permissions (S24) ----------
// The screen checker (blockit-agent) needs Screen Recording to see the
// screen and Accessibility to read the browser's address and place its
// cards. Only the user can allow them, in System Settings; the agent tells
// the service, so these rows tick themselves.

/** True on a Mac whose screen checker is still missing a permission. */
function permissionsMissing() {
  const p = status && status.permissions;
  return !!(MAC && p && !(p.screen && p.accessibility));
}

const PERMISSIONS = [
  ["screen", "Screen Recording", "So it can check what's on screen. Nothing is saved or sent."],
  ["accessibility", "Accessibility", "So it can read the address in your browser and put its cards over the right window."],
];

/** The two rows with their buttons; refreshes itself every 2 s while shown. */
function permissionsPanel(onAll) {
  const rows = h("div", { class: "perm-rows" });
  const paint = () => {
    const p = (status && status.permissions) || {};
    rows.replaceChildren(...PERMISSIONS.map(([key, name, why]) => h("div", { class: "perm-row" },
      h("div", {}, h("b", {}, name), h("p", { class: "muted" }, why)),
      p[key]
        ? h("span", { class: "perm-ok" }, "Allowed")
        : h("button", { class: "btn ghost", type: "button", onclick: () => openPermission(key) }, "Open settings"))));
  };
  paint();
  const t = setInterval(async () => {
    if (!rows.isConnected) return clearInterval(t);
    const r = await call({ type: "get_status" });
    if (isErr(r)) return;
    status = strip(r);
    paint();
    if (!permissionsMissing() && onAll) { clearInterval(t); onAll(); }
  }, 2000);
  return h("div", { class: "perm" },
    rows,
    h("p", { class: "hint" }, "In System Settings › Privacy & Security, open the page, turn on blockit-agent (add it with + if it isn't listed: it's in /Library/Application Support/blockit/bin) and come back. If macOS asks, let it quit and reopen."));
}

async function openPermission(which) {
  try { await window.__TAURI__.core.invoke("open_permission", { which }); }
  catch (e) { toast(String(e), true); }
}

function setupPermissions() {
  const done = async () => {
    setupClearTimers();
    $("setup").hidden = true;
    await openApp();
    toast(permissionsMissing()
      ? "Password set. Allow the two permissions to finish: Home shows what's left."
      : "Password set. block it. is protecting this Mac.");
  };
  return h("div", { class: "setup-step" },
    h("h1", {}, "Two permissions"),
    h("p", { class: "lead" }, "macOS asks you to allow block it.'s screen checker yourself. It checks the screen on this Mac only."),
    permissionsPanel(done),
    h("div", {}, h("button", { class: "textlink", type: "button", onclick: done }, "Later")));
}
