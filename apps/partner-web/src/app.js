// block it. dashboard for parents and accountability partners (single page, hash routes, no framework).

import './track.js'; // visit + download counts (owner-only /stats)
import * as api from './api.js';
import { SITE } from './site.gen.js';
import { h, brand, toast, field, busy, friendly, fmtDate, ask, askText, pillChoice, pinPad } from './ui.js';
import { wording, STRICTNESS, KINDS, kindMode } from './wording.js';
import { describe, openRequests, pauseState, timeAgo, updateRequest } from './events.js';
import { formatRef, versePicker } from './verses.js';
import { loadPack, searchPack } from './pack.js';
import { signinGuard } from './guard.js';
import { isNewer, loadVersions, needsUpdate } from './versions.js';
import { redirectIfOldAddress } from './redirect.js';
import { codeFromText, pairLink, qrSvg } from './qr.js';
import { canScan, scanQr } from './scan.js';
import { lockPrefs, setLockPrefs, createLockTimer, isPin, weakPin, PIN_DIGITS, cachedMethods, cacheMethods } from './lock.js';
import { pinLocal } from './pinlocal.js';
import { TABS, ICONS, routeInfo, navDirection, pushVisit, pullToRefresh, edgeSwipeBack, standalone, tick } from './shell.js';

const localPin = pinLocal();

redirectIfOldAddress();

const root = document.getElementById('app');
const guard = signinGuard(localStorage);
let session = null;
let recovering = false; // arrived from a "reset password" email
let channel = null;
let installEvent = null;
let booted = false;
let locked = false; // S14b app lock showing
const lockTimer = createLockTimer();

// ----------------------------------------------------------------- shell

function nav() {
  const queued = api.queue.items().length;
  const info = routeInfo(location.hash);
  const back = session && info.depth > 0
    ? h('button', { type: 'button', class: 'back', 'aria-label': 'Back', onclick: () => { tick(); goBack(); } })
    : null;
  if (back) back.innerHTML = `${ICONS.back}<span>Back</span>`;
  return h('header', { class: 'top' },
    back,
    h('a', { href: '#/', class: 'wordmark', 'aria-label': 'block it. home' }, brand()),
    session ? h('nav', {},
      h('a', { href: '#/' }, 'People'),
      h('a', { href: '#/account' }, 'Account')) : null,
    !navigator.onLine ? h('span', { class: 'tag offline' }, 'Offline') : null,
    queued ? h('span', { class: 'tag queued', title: "Sent when you're back online" }, `${queued} waiting`) : null);
}

// S17b: the bottom tab bar (phones; wide screens keep the header links).
function tabBar(info) {
  return h('nav', { class: 'tabbar', 'aria-label': 'Main' }, TABS.map((t) => {
    const a = h('a', {
      href: t.hash, class: 'tab', 'aria-current': info.tab === t.id ? 'page' : null,
      onclick: (e) => {
        tick();
        // Tapping the tab you're on: back to its top (or its first screen).
        if (info.tab === t.id) {
          e.preventDefault();
          if (info.depth > 0) go(t.hash);
          else window.scrollTo({ top: 0, behavior: 'smooth' });
        }
      },
    });
    a.innerHTML = ICONS[t.id];
    a.append(h('span', {}, t.label));
    return a;
  }));
}

// S17b: screen changes. `shownHash` is the screen on show; the first page()
// for a new hash slides it in (direction from the visit stack) and restores
// its scroll if we came back to it. Redraws of the same screen keep their
// place and don't animate.
let shownHash = null;
let enterDir = 'tab';
let loadTimer = null;
const visits = [];
const scrollMemo = new Map();
const hashNow = () => location.hash || '#/';
const view = () => root.querySelector('main.view');

function goBack() {
  if (visits.length >= 2) history.back();
  else {
    const info = routeInfo(location.hash);
    location.replace(info.path === 'd' ? '#/' : (TABS.find((t) => t.id === info.tab)?.hash ?? '#/'));
  }
}

function page(...kids) {
  if (locked && session) return; // a page that finished loading after the lock came up
  clearTimeout(loadTimer);
  const hash = hashNow();
  const info = routeInfo(hash);
  const fresh = hash !== shownHash;
  const main = h('main', { class: 'wrap view' }, ...kids);
  const withTabs = !!session && info.tabs;
  document.body.classList.toggle('tabs', withTabs);
  root.replaceChildren(nav(), main, withTabs ? tabBar(info) : '');
  if (!fresh) return;
  shownHash = hash;
  main.classList.add(`enter-${enterDir}`);
  main.addEventListener('animationend', () => main.classList.remove(`enter-${enterDir}`), { once: true });
  window.scrollTo(0, enterDir === 'back' ? (scrollMemo.get(hash) ?? 0) : 0);
}

// "Loading…" without a blank flash: moving to a new screen keeps the old
// one (dimmed, not tappable) for a moment; a redraw of the same screen
// keeps what's there. Only a slow load shows the spinner.
function loading() {
  if (locked && session) return;
  const hash = hashNow();
  const cur = view();
  if (cur && hash === shownHash) return;
  const spin = () => page(h('div', { class: 'spinner', role: 'status', 'aria-label': 'Loading' }, h('span', { class: 'ptr-dot' })));
  if (!cur) return spin();
  cur.classList.add('leaving');
  cur.inert = true;
  clearTimeout(loadTimer);
  loadTimer = setTimeout(() => { if (hashNow() === hash && view()?.classList.contains('leaving')) spin(); }, 350);
}

function route() {
  const raw = location.hash.replace(/^#/, '');
  // Tokens from an email link are handled by supabase-js; don't route on them.
  if (/^(access_token|error)=/.test(raw)) return;
  const [path, ...rest] = raw.replace(/^\//, '').split('/');
  if (recovering) return newPasswordPage();
  if (session && locked) return lockPage();
  // A QR / invite link: #/pair/XXXX-XXXX. Keep the code through sign-in.
  if (path === 'pair' && rest[0]) {
    const c = codeFromText(rest[0]);
    if (session) return pairPage(c);
    if (c) savePending(c);
  }
  if (!session) {
    if (path === 'signup') return signUpPage();
    if (path === 'forgot') return forgotPage();
    if (path === 'recover') return recoverPage();
    return signInPage();
  }
  if (path === 'recovery-code') return recoveryCodePage(rest[0] === 'new');
  if (path === 'lock-setup') return lockSetupPage();
  if (path === 'role') return rolePage();
  if (path === 'pair') return pairPage(takePending());
  if (path === 'account') return accountPage();
  if (path === 'invite') return invitePage();
  if (path === 'd' && rest[0]) return devicePage(rest[0]);
  if (path === 'p' && rest[0]) return personPage(rest[0]);
  return homePage();
}

// A code from a scanned QR / invite link, kept (10 min) while the person
// signs in or makes an account.
const PENDING = 'blockit.pendingPair';
function savePending(code) {
  try { localStorage.setItem(PENDING, JSON.stringify({ code, at: Date.now() })); } catch { /* private mode */ }
}
function peekPending() {
  try {
    const v = JSON.parse(localStorage.getItem(PENDING) ?? 'null');
    return v && Date.now() - v.at < 10 * 60 * 1000 ? v.code : null;
  } catch { return null; }
}
function takePending() {
  const c = peekPending();
  try { localStorage.removeItem(PENDING); } catch { /* ignore */ }
  return c;
}
const nextHash = () => (peekPending() ? '#/pair' : '#/');

const go = (hash) => {
  if (location.hash === hash) route();
  else location.hash = hash;
};

// --------------------------------------------------------- sign in / up

function signInPage() {
  const email = h('input', { type: 'email', autocomplete: 'username webauthn', required: true, inputmode: 'email' });
  const pw = h('input', { type: 'password', autocomplete: 'current-password', required: true });
  const submit = h('button', { class: 'btn primary', type: 'submit' }, 'Sign in');
  const form = h('form', { class: 'stack', onsubmit: (e) => {
    e.preventDefault();
    busy(submit, async () => {
      const wait = guard.waitMs(email.value);
      if (wait) throw new Error(`Too many wrong passwords. Try again in ${Math.ceil(wait / 60000)} min, or use a passkey.`);
      try {
        await api.signIn(email.value.trim(), pw.value);
        guard.succeeded(email.value);
      } catch (err) {
        if (/invalid login/i.test(err.message)) guard.failed(email.value);
        throw err;
      }
    });
  } },
  field('Email', email), field('Password', pw), submit);

  const passkey = api.passkeysSupported()
    ? h('button', { class: 'btn', type: 'button', onclick: (e) => busy(e.currentTarget, () => api.signInWithPasskey()) },
      'Sign in with a passkey')
    : null;

  page(
    h('section', { class: 'hero small' },
      h('h1', {}, 'Sign in'),
      h('p', { class: 'muted' }, 'For parents and accountability partners.')),
    peekPending() ? h('p', { class: 'note' }, 'Sign in, or create an account, to add the device you scanned.') : null,
    h('div', { class: 'panel' }, form, passkey, googleButton(),
      h('p', { class: 'links' },
        h('a', { href: '#/signup' }, 'Create an account'), ' · ',
        h('a', { href: '#/forgot' }, 'Forgot password?'))));
}

// "Continue with Google" (only when config/site.json google_sign_in is on).
// kindOf: on the sign-up page, the role picked there (asked later if none).
function googleButton(kindOf = () => null) {
  if (!SITE.googleSignIn) return null;
  return h('button', { class: 'btn', type: 'button', onclick: (e) => busy(e.currentTarget, () => api.signInWithGoogle(kindOf())) },
    'Continue with Google');
}

// First sign-in with Google: parent or partner? (wording only)
function rolePage() {
  page(
    h('section', { class: 'hero small' }, h('h1', {}, 'I am a')),
    h('div', { class: 'panel' },
      KINDS.map((k) => h('button', { class: 'btn', onclick: (e) => busy(e.currentTarget, async () => {
        await api.setKind(k.value);
        afterSignIn();
      }) }, k.label)),
      h('p', { class: 'muted small' }, 'This sets the wording. You can change it in Account.')));
}

function signUpPage() {
  const email = h('input', { type: 'email', autocomplete: 'username', required: true, inputmode: 'email' });
  const pw = h('input', { type: 'password', autocomplete: 'new-password', required: true, minlength: 10 });
  const pw2 = h('input', { type: 'password', autocomplete: 'new-password', required: true, minlength: 10 });
  const submit = h('button', { class: 'btn primary', type: 'submit' }, 'Create account');
  const out = h('div');
  const kinds = KINDS.map((k) => h('label', { class: 'choice' },
    h('input', { type: 'radio', name: 'kind', value: k.value, required: true }),
    h('span', {}, h('strong', {}, k.label), h('span', { class: 'hint' }, k.hint))));
  const form = h('form', { class: 'stack', onsubmit: (e) => {
    e.preventDefault();
    busy(submit, async () => {
      if (pw.value.length < 10) throw new Error('Use at least 10 characters for your password.');
      if (pw.value !== pw2.value) throw new Error("The two passwords don't match.");
      const kind = kinds.map((l) => l.querySelector('input')).find((i) => i.checked)?.value;
      if (!kind) throw new Error('Choose parent or accountability partner.');
      const data = await api.signUp(email.value.trim(), pw.value, kind);
      if (!data.session) {
        out.replaceChildren(h('p', { class: 'note' },
          `Check ${email.value.trim()} for a confirmation link, then come back and sign in.`));
        form.remove();
      }
    });
  } },
  h('fieldset', { class: 'choices' }, h('legend', { class: 'label' }, 'I am a'), kinds),
  field('Email', email), field('Password', pw, 'At least 10 characters.'), field('Password again', pw2), submit);
  page(
    h('section', { class: 'hero small' }, h('h1', {}, 'Create an account')),
    h('div', { class: 'panel' }, form, googleButton(() => kinds.map((l) => l.querySelector('input')).find((i) => i.checked)?.value), out,
      h('p', { class: 'muted small' }, 'We only keep what you need to sign in. Parent or partner, you see what the PC reports (blocks, alerts, pauses), never screenshots or screen text. ',
        h('a', { href: '/privacy' }, 'Privacy')),
      h('p', { class: 'links' }, h('a', { href: '#/signin' }, 'I already have an account'))));
}

function forgotPage() {
  const email = h('input', { type: 'email', autocomplete: 'username', required: true, inputmode: 'email' });
  const submit = h('button', { class: 'btn primary', type: 'submit' }, 'Email me a reset link');
  const emailPart = SITE.emailConfirmations
    ? h('form', { class: 'stack', onsubmit: (e) => {
      e.preventDefault();
      busy(submit, async () => {
        await api.sendResetEmail(email.value.trim());
        toast('If that email has an account, a reset link is on its way.');
      });
    } }, field('Email', email), submit)
    : h('p', { class: 'note' }, "Reset emails aren't switched on yet. Use your recovery code.");
  page(
    h('section', { class: 'hero small' }, h('h1', {}, 'Forgot your password?')),
    h('div', { class: 'panel' }, emailPart,
      h('a', { class: 'btn', href: '#/recover' }, 'Use my recovery code'),
      h('p', { class: 'links' }, h('a', { href: '#/signin' }, 'Back to sign in'))));
}

function recoverPage() {
  const email = h('input', { type: 'email', autocomplete: 'username', required: true, inputmode: 'email' });
  const code = h('input', { type: 'text', autocomplete: 'off', autocapitalize: 'characters', spellcheck: 'false', required: true, class: 'mono' });
  const pw = h('input', { type: 'password', autocomplete: 'new-password', required: true, minlength: 10 });
  const submit = h('button', { class: 'btn primary', type: 'submit' }, 'Reset password');
  page(
    h('section', { class: 'hero small' }, h('h1', {}, 'Recovery code')),
    h('div', { class: 'panel' },
      h('form', { class: 'stack', onsubmit: (e) => {
        e.preventDefault();
        busy(submit, async () => {
          await api.recoverWithCode(email.value.trim(), code.value, pw.value);
          toast('Password changed. Your old recovery code is used up: save the new one.');
          go('#/recovery-code/new');
        });
      } },
      field('Email', email), field('Recovery code', code, 'The code you saved when you made your account.'),
      field('New password', pw, 'At least 10 characters.'), submit),
      h('p', { class: 'links' }, h('a', { href: '#/signin' }, 'Back to sign in'))));
}

function newPasswordPage() {
  const pw = h('input', { type: 'password', autocomplete: 'new-password', required: true, minlength: 10 });
  const submit = h('button', { class: 'btn primary', type: 'submit' }, 'Save new password');
  page(
    h('section', { class: 'hero small' }, h('h1', {}, 'New password')),
    h('div', { class: 'panel' }, h('form', { class: 'stack', onsubmit: (e) => {
      e.preventDefault();
      busy(submit, async () => {
        if (pw.value.length < 10) throw new Error('Use at least 10 characters.');
        await api.setPassword(pw.value);
        recovering = false;
        toast('Password saved.');
        // The lock was skipped for the reset: offer a new PIN while here
        // (the reset link counts as "confirmed it's you" for 5 minutes).
        if (!lockOn()) return go('#/');
        page(
          h('section', { class: 'hero small' }, h('h1', {}, 'Set a new PIN too?')),
          h('div', { class: 'panel stack' },
            h('p', {}, 'Optional. If you forgot your app lock PIN as well, set a new one here.'),
            pinSetup(() => go('#/')),
            h('button', { class: 'btn', onclick: () => go('#/') }, 'Skip, keep my PIN')));
      });
    } }, field('New password', pw, 'At least 10 characters.'), submit)));
}

async function recoveryCodePage(isNew) {
  page(h('p', { class: 'muted' }, 'Making your recovery code…'));
  let code;
  try {
    code = await api.newRecoveryCode();
  } catch (e) {
    return page(h('p', { class: 'note alert' }, friendly(e)), h('a', { class: 'btn', href: '#/' }, 'Continue'));
  }
  const saved = h('input', { type: 'checkbox' });
  const cont = h('button', { class: 'btn primary', disabled: true, onclick: () => go(nextHash()) }, 'Continue');
  saved.addEventListener('change', () => { cont.disabled = !saved.checked; });
  page(
    h('section', { class: 'hero small' },
      h('h1', {}, 'Save your recovery code')),
    h('div', { class: 'panel' },
      h('p', {}, 'If you forget your password and the reset email never arrives, this code gets you back in. It works once. We only keep a scrambled copy, so we can\'t show it again.'),
      h('p', { class: 'secret' }, code),
      h('button', { class: 'btn', onclick: async () => {
        try {
          await navigator.clipboard.writeText(code);
          toast('Copied. Paste it into your password manager.');
        } catch {
          toast('Copy it by hand, or take a photo of it.');
        }
      } }, 'Copy'),
      h('label', { class: 'check' }, saved, " I've saved it somewhere safe"),
      cont));
}

// ------------------------------------------------------------- devices

// S15b: people, each with their devices. The last list is kept on this
// phone (names, statuses: nothing from the screens) so the app opens on it at
// once; it's redrawn when the fresh one differs.
// S15b: rename in place. The pencil swaps the name for a field; Enter or
// Save keeps it, Esc puts it back. Names are 1 to 40 characters.
function renameButton(current, shown, save) {
  const btn = h('button', { type: 'button', class: 'pencil', 'aria-label': 'Rename', title: 'Rename' }, '✎');
  btn.onclick = () => {
    const input = h('input', { class: 'rename-input', value: current, maxlength: '40', 'aria-label': 'New name' });
    const ok = h('button', { type: 'button', class: 'btn small primary' }, 'Save');
    const form = h('span', { class: 'rename' }, input, ok);
    const back = () => { form.replaceWith(shown); btn.hidden = false; };
    const commit = () => busy(ok, async () => {
      const n = input.value.trim();
      if (!n || n === current) return back();
      if (n.length > 40) throw new Error('Up to 40 characters.');
      await save(n);
      current = n;
      (shown.querySelector('strong') ?? shown).textContent = n;
      back();
      toast('Renamed.');
    });
    ok.onclick = commit;
    input.onkeydown = (e) => { if (e.key === 'Enter') commit(); else if (e.key === 'Escape') back(); };
    shown.replaceWith(form);
    btn.hidden = true;
    input.focus();
    input.select();
  };
  return btn;
}
function renameable(name, tag, save) {
  const shown = h(tag, {}, name);
  return h('div', { class: 'renameable' }, shown, renameButton(name, shown, save));
}

const homeKey = () => `blockit.home.${session.user.id}`;
function cachedHome() {
  try { return JSON.parse(localStorage.getItem(homeKey()) ?? 'null'); } catch { return null; }
}
const onHome = () => /^(#\/?)?$/.test(location.hash);

async function homePage() {
  const cached = cachedHome();
  if (cached) drawHome(cached);
  else loading();
  let fresh;
  try {
    const [people, notes, versions] = await Promise.all([api.myPeople(session.user.id), api.notices(), loadVersions()]);
    const latest = await api.latestEvents(people.flatMap((x) => x.pairs.map((p) => p.device_id)));
    fresh = { people, notes, latest, versions };
  } catch (e) {
    if (cached) return toast(friendly(e), 'alert');
    return page(h('p', { class: 'note alert' }, friendly(e)), h('button', { class: 'btn', onclick: route }, 'Try again'));
  }
  const text = JSON.stringify(fresh);
  try { localStorage.setItem(homeKey(), text); } catch { /* private mode */ }
  if (!onHome() || locked) return;
  if (!cached || JSON.stringify(cached) !== text) drawHome(fresh);
}

function drawHome({ people, notes, latest, versions }) {
  const cards = people.map((person) => {
    const w = wording(person.pairs[0].device.mode);
    return h('section', { class: 'block person' },
      h('div', { class: 'person-head' },
        h('h3', {}, h('a', { href: `#/p/${person.id}` }, person.name)),
        h('a', { class: 'textlink', href: `#/p/${person.id}` }, 'Quotes and more')),
      h('p', { class: 'muted small' }, `${w.tag} · ${person.pairs.length === 1 ? '1 device' : `${person.pairs.length} devices`}`),
      h('ul', { class: 'devlist' }, person.pairs.map((p) => deviceRow(p.device, latest, versions))));
  });
  page(
    h('section', { class: 'hero small' }, h('h1', {}, 'People')),
    notes.map((n) => h('div', { class: 'note alert' },
      `"${n.device_name}" removed you from it (${fmtDate(n.created_at)}).`,
      h('button', { class: 'link', onclick: async () => { await api.dismissNotice(n.id); route(); } }, 'OK'))),
    cards.length ? h('div', { class: 'people' }, cards)
      : h('p', { class: 'note' }, `Nobody yet. ${myWords().pairHint}`),
    h('div', { class: 'row wrap-gap' },
      h('a', { class: 'btn primary', href: '#/pair' }, myKind() === 'parent' ? "Add a child's PC" : 'Add a device'),
      myKind() === 'parent' && people.some((x) => x.pairs.some((p) => p.device.mode === 'parent'))
        ? h('a', { class: 'btn', href: '#/invite' }, 'Add a parent') : null));
}

async function pairPage(prefill = null) {
  const code = h('input', { type: 'text', class: 'mono big', placeholder: 'XXXX-XXXX', maxlength: 12, autocomplete: 'off',
    autocapitalize: 'characters', spellcheck: 'false', required: true, value: prefill ?? '' });
  // S15b: one name per account (shown with your quotes and verses), never
  // the PC's or the child's. Your existing name, else the account's.
  let people = [];
  try { people = await api.myPeople(session.user.id); } catch { /* offline: a new person */ }
  const meta = session?.user?.user_metadata || {};
  const mine = people[0]?.pairs[0]?.display_name;
  const known = String(mine || meta.full_name || meta.name || '').trim().slice(0, 40);
  const name = h('input', { type: 'text', maxlength: 40, required: true, placeholder: 'e.g. Mum, Dad, Sam', value: known });
  // Who the PC is for: one of my people, or someone new (named here).
  let who = people.length ? null : 'new';
  const newName = h('input', { type: 'text', maxlength: 40, placeholder: myKind() === 'parent' ? "Your child's name, e.g. Sam" : 'Their name, e.g. Sam' });
  const newBox = h('div', { hidden: who !== 'new' }, field('Their name', newName, 'Only you and their other parents/partners see it. You can change it later.'));
  const whoPick = people.length ? pillChoice([...people.map((x) => [x.id, x.name]), ['new', 'Someone new']], null, 'Who is this PC for?',
    (v) => { who = v; newBox.hidden = v !== 'new'; }) : null;
  const submit = h('button', { class: 'btn primary', type: 'submit' }, 'Pair');
  const scan = canScan() ? h('button', { class: 'btn', type: 'button', onclick: async () => {
    const text = await scanQr();
    if (text === null) return;
    const c = codeFromText(text);
    if (!c) return toast("That isn't a block it. pairing code.", 'alert');
    code.value = c;
    name.focus();
  } }, 'Scan the QR code') : null;
  page(
    h('section', { class: 'hero small' }, h('h1', {}, prefill ? 'Almost there' : 'Scan or type the code')),
    h('div', { class: 'panel' },
      prefill ? h('p', {}, 'Code from the QR: ', h('strong', { class: 'mono' }, prefill), '. Check the details and tap Pair.')
        : h('p', { class: 'muted' }, `${myWords().pairHint} Online features must be on. Scan the QR code it shows, or type the code.`),
      prefill ? null : scan,
      h('form', { class: 'stack', onsubmit: (e) => {
        e.preventDefault();
        busy(submit, async () => {
          if (!who) throw new Error('Pick who this PC is for.');
          const typed = name.value.trim();
          if (mine && typed && typed !== mine) await api.setMyName(typed);
          const id = await api.claimCode(code.value, typed, who === 'new' ? null : who,
            who === 'new' ? newName.value.trim() || null : null);
          if (!id) throw new Error("That code didn't work. Check it, or show a new one on the PC.");
          toast('Paired.');
          go(`#/d/${id}`);
        });
      } },
        field('Pairing code', code, 'Works once, for 10 minutes from when the PC shows it.'),
        whoPick ? h('div', { class: 'stack' }, h('p', { class: 'label' }, 'Who is this PC for?'), whoPick.el,
          h('p', { class: 'muted small' }, "Their quotes and verses reach every PC of theirs. A PC that already has a partner stays with its person.")) : null,
        newBox,
        field('Your name (not theirs)', name, 'Shown with your quotes and verses, e.g. “— Mum”. One name for all your people.'),
        submit)));
}

// Parent: invite another parent to co-manage Parent-mode devices.
async function invitePage() {
  loading();
  let pairs = [];
  try {
    pairs = (await api.myDevices(session.user.id)).filter((p) => p.device.mode === 'parent' && p.role === 'parent');
    // S15b: invite to people (all of their Parent-mode PCs).
    const ppl = await api.myPeople(session.user.id);
    pairs = ppl.map((x) => ({ person: x, ids: x.pairs.filter((p) => pairs.some((q) => q.device_id === p.device_id)).map((p) => p.device_id) }))
      .filter((x) => x.ids.length);
  } catch (e) {
    return page(h('p', { class: 'note alert' }, friendly(e)));
  }
  if (!pairs.length) {
    return page(h('p', { class: 'note' }, 'Invites are for Parent-mode PCs you manage. Partners in Self mode are added from the PC itself.'),
      h('a', { class: 'btn', href: '#/' }, 'Back'));
  }
  const boxes = pairs.map((p) => h('label', { class: 'check' },
    h('input', { type: 'checkbox', value: p.ids.join(','), checked: true }), ` ${p.person.name}`));
  const out = h('div', { class: 'stack' });
  const make = h('button', { class: 'btn primary', onclick: () => busy(make, async () => {
    const ids = boxes.map((b) => b.querySelector('input')).filter((i) => i.checked).flatMap((i) => i.value.split(','));
    if (!ids.length) throw new Error('Pick at least one person.');
    const { code, expires_at } = await api.createInvite(ids);
    const link = pairLink(code);
    out.replaceChildren(
      h('p', {}, 'The other parent scans this with their phone camera, or opens the link, then signs in or makes an account.'),
      h('div', { class: 'qr-wrap' }, qrSvg(link, 'Invite QR code')),
      codeBlock(code, `Works once, until ${fmtDate(expires_at)}.`),
      h('div', { class: 'row wrap-gap' },
        navigator.share ? h('button', { class: 'btn small', onclick: () => navigator.share({ title: 'block it. invite', url: link }).catch(() => {}) }, 'Share link') : null,
        h('button', { class: 'btn small', onclick: async () => {
          try { await navigator.clipboard.writeText(link); toast('Link copied.'); } catch { toast(link); }
        } }, 'Copy link')));
  }) }, 'Make an invite');
  page(
    h('section', { class: 'hero small' }, h('h1', {}, 'Add a parent')),
    h('div', { class: 'panel' },
      h('p', { class: 'muted' }, 'Another parent or carer gets the same controls and alerts for the children you pick, on all their PCs.'),
      h('fieldset', { class: 'choices' }, h('legend', { class: 'label' }, 'Children to share'), boxes),
      make, out));
}

// Wording before a device is known: the account's own choice at sign-up.
const myKind = () => (session?.user?.user_metadata?.kind === 'parent' ? 'parent' : 'partner');
const myWords = () => wording(kindMode(myKind()));

const MINUTES = [15, 30, 60, 120, 240];
const minLabel = (m) => (m < 60 ? `${m} min` : `${m / 60} h`);

async function devicePage(id) {
  loading();
  let pair;
  try {
    pair = (await api.myDevices(session.user.id)).find((p) => p.device_id === id);
  } catch (e) {
    return page(h('p', { class: 'note alert' }, friendly(e)));
  }
  if (!pair) return page(h('p', { class: 'note' }, "This device isn't paired with you."), h('a', { class: 'btn', href: '#/' }, 'Back'));
  const d = pair.device;
  const w = wording(d.mode);

  const sections = {
    status: h('div'), requests: h('div'), controls: h('div'), commands: h('div'),
    summary: h('div'), events: h('div'), me: h('div'),
  };
  page(
    h('section', { class: 'hero small' },
      renameable(d.name, 'h1', async (n) => { await api.setDeviceName(d.id, n); d.name = n; }),
      h('p', { class: 'muted' }, `${w.Their} ${({ macos: 'Mac', chromeos: 'Chromebook' })[d.platform] ?? 'PC'} · `,
        h('a', { href: `#/p/${d.person_id}` }, 'Quotes, verses and their other devices'))),
    Object.values(sections));

  const refresh = async () => {
    try {
      const [ev, req, cmds, sums, versions] = await Promise.all([
        api.events(id), api.unblockRequests(id), api.myCommands(id),
        api.weeklySummaries(id).catch(() => []), loadVersions(),
      ]);
      const fresh = (await api.myDevices(session.user.id)).find((p) => p.device_id === id)?.device ?? d;
      renderStatus(sections.status, fresh, ev, w, versions, refresh);
      renderRequests(sections.requests, req, w, refresh);
      renderCommands(sections.commands, cmds);
      renderSummaries(sections.summary, sums, w);
      renderEvents(sections.events, ev);
    } catch (e) {
      toast(friendly(e), 'alert');
    }
  };
  renderControls(sections.controls, d, w, refresh);
  renderDevicePartners(sections.me, pair, w);
  await refresh();

  // Live updates while this page is open (RLS applies to Realtime).
  channel?.unsubscribe();
  let timer;
  const soon = () => { clearTimeout(timer); timer = setTimeout(refresh, 400); };
  channel = api.sb.channel(`device-${id}`);
  for (const table of ['device_events', 'commands', 'unblock_requests', 'weekly_summaries']) {
    channel.on('postgres_changes', { event: '*', schema: 'public', table, filter: `device_id=eq.${id}` }, soon);
  }
  channel.subscribe();
}

// S23: sections are unboxed, like the desktop app; settings are label rows.
function section(title, ...kids) {
  return h('section', { class: 'sect' }, h('h3', {}, title), ...kids);
}

function lrow(title, hint, ...ctl) {
  return h('div', { class: 'lrow' }, h('div', { class: 'what' }, h('b', {}, title), hint ? h('span', {}, hint) : null),
    h('div', { class: 'ctl' }, ...ctl));
}
const lrowStack = (title, hint, ...ctl) => {
  const r = lrow(title, hint, ...ctl);
  r.classList.add('lstack'); // not .stack: that's a flex column here
  return r;
};

// A one-time code in large tabular type, with how long it lasts under it.
function codeBlock(code, life) {
  return h('div', { class: 'code-block' }, h('p', { class: 'secret' }, code), h('p', { class: 'code-life' }, life));
}

function renderStatus(el, d, ev, w, versions, refresh) {
  const asked = updateRequest(d, ev, isNewer);
  const st = deviceState(d, [], versions);
  const paused = pauseState(ev);
  const upd = needsUpdate(d, versions);
  const spec = (k, v) => h('div', {}, h('dt', {}, k), h('dd', {}, v));
  el.replaceChildren(section('Status',
    h('dl', { class: 'specs tight' },
      spec('Last check-in', st.seen),
      spec('Protection', paused ? 'Paused' : 'On'),
      spec('Version', d.app_version
        ? (upd ? h('span', { class: 'act-line' }, `v${d.app_version}, needs updating to ${upd.version}`) : `v${d.app_version}, up to date`)
        : 'Not known yet')),
    asked ? h('div', { class: 'note update-note' },
      h('p', {}, h('strong', {}, `${w.Them} asked to update block it. to ${asked}.`)),
      h('p', { class: 'small' }, 'Allowing it lets the update install for the next 10 minutes. It can\'t be used for an uninstall. If block it. is open on their screen, it starts right away.'),
      h('button', { class: 'btn primary small', onclick: sendCmd(d, 'approve_update', { version: asked }, `Allow update ${asked}`, refresh) }, 'Allow update')) : null,
    upd ? h('div', { class: 'note update-note' },
      h('p', {}, h('strong', {}, `block it. ${upd.version} is out.`), ` This device has v${d.app_version}. Updates bring fixes and better blocking.`),
      h('p', { class: 'small' }, upd.steps),
      h('a', { href: upd.url, target: '_blank', rel: 'noopener' }, "What's new")) : null,
    !st.online && d.last_seen_at ? h('p', { class: 'muted small' },
      `Commands wait until ${w.them}'s PC is back online.`) : null));
}

// S23: one plain card per request, newest first: what and where, when,
// how long, then Approve / Keep blocked.
function renderRequests(el, reqs, w, refresh) {
  const pending = openRequests(reqs);
  if (!pending.length) return el.replaceChildren();
  el.replaceChildren(section(w.requests, pending.map((r) => {
    const mins = pillChoice(MINUTES.map((m) => [m, minLabel(m)]), 30, 'How long');
    const decide = (approve) => (e) => busy(e.currentTarget, () => guarded(async () => {
      let s;
      try {
        s = await api.act({ t: 'decide', id: r.id, approve, minutes: Number(mins.value) },
          approve ? 'Approve request' : 'Keep blocked');
      } catch (err) {
        // S25: closed meanwhile (withdrawn by the PC or answered): drop the card.
        if (/withdrawn|already decided/i.test(err?.message ?? '')) refresh();
        throw err;
      }
      toast(s === 'queued' ? "Saved. It's sent when you're back online." : approve ? 'Approved.' : 'Kept blocked.');
      refresh();
    }));
    const when = h('time', { datetime: r.created_at, title: fmtDate(r.created_at) }, timeAgo(Date.now() - new Date(r.created_at)));
    return h('div', { class: 'request' },
      h('p', { class: 'req-what' }, h('strong', {}, r.domain ?? r.app_name),
        r.domain && r.app_name ? h('span', { class: 'muted' }, ` in ${r.app_name}`) : null),
      h('p', { class: 'muted small num' }, 'Asked ', when),
      h('div', { class: 'req-how' }, h('span', { class: 'small' }, 'Let it through for'), mins.el),
      h('div', { class: 'row wrap-gap' },
        h('button', { class: 'btn primary small', onclick: decide(true) }, 'Approve'),
        h('button', { class: 'btn small', onclick: decide(false) }, 'Keep blocked')));
  })));
}

function sendCmd(d, kind, payload, label, refresh) {
  return async (e) => busy(e.currentTarget, () => guarded(async () => {
    const s = await api.act({ t: 'cmd', device: d.id, kind, payload }, label);
    toast(s === 'queued' ? "Saved. It's sent when you're back online." : `${label}: sent. The PC applies it within a minute.`);
    refresh();
  }));
}

function renderControls(el, d, w, refresh) {
  const allow = h('input', { type: 'text', placeholder: 'app.exe or example.com', autocomplete: 'off', autocapitalize: 'none', spellcheck: 'false' });
  const strict = pillChoice(STRICTNESS.map((s) => [s.value, s.label]), 'standard', 'Strictness');
  const secretOut = h('div');
  const secret = (kind, label, hint) => (e) => busy(e.currentTarget, () => guarded(async () => {
    const yes = await ask(kind === 'uninstall_token'
      ? { title: 'Make an uninstall token', body: `A one-time token for ${d.name}. Anyone with it can remove block it.`, ok: 'Make token', danger: true }
      : { title: 'Reset their password', body: `A new block it. password for ${d.name}.`, ok: 'Reset', danger: true });
    if (!yes) return;
    const { secret: s, status, expires_at_ms } = await api.makeSecretCommand(d.id, kind);
    secretOut.replaceChildren(h('div', { class: 'note' },
      h('p', {}, h('strong', {}, label)),
      codeBlock(s, `Works until ${fmtDate(expires_at_ms)}.`),
      h('p', { class: 'small muted' }, `${hint} Type it exactly as shown, dashes included.`),
      status === 'queued' ? h('p', { class: 'small' }, "Saved. It's sent when you're back online.") : null,
      h('p', { class: 'small muted' }, "It's shown only now. We never store it: only a scrambled copy goes to the PC.")));
    refresh();
  }));
  el.replaceChildren(section('Controls',
    h('p', { class: 'muted small' }, "Pausing, loosening and removal ask you to confirm it's you (Face ID, fingerprint or your password). Every command is signed on this phone."),
    h('div', { class: 'lrows' },
      lrowStack('Pause protection', 'Blocking stops for this long, then comes back on by itself.',
        MINUTES.map((m) => h('button', { class: 'btn small', onclick: sendCmd(d, 'pause', { minutes: m }, `Pause ${minLabel(m)}`, refresh) }, minLabel(m))),
        h('button', { class: 'btn small primary', onclick: sendCmd(d, 'resume', {}, 'Resume', refresh) }, 'Resume now')),
      lrowStack('Strictness', STRICTNESS.map((s) => `${s.label}: ${s.hint}`).join(' '),
        strict.el,
        h('button', { class: 'btn small', onclick: (e) => sendCmd(d, 'set_strictness', { strictness: strict.value }, 'Strictness', refresh)(e) }, 'Set strictness')),
      lrowStack('Always allow an app or site', 'An app like krita.exe or a site like example.com.', allow,
        h('button', { class: 'btn small', onclick: (e) => {
          const v = allow.value.trim().toLowerCase().replace(/\.$/, '');
          if (!/^[a-z0-9._-]{1,253}$/.test(v)) return toast('Type an app like "krita.exe" or a site like "example.com".', 'alert');
          const payload = v.endsWith('.exe') ? { app: v } : { domain: v };
          return sendCmd(d, 'add_allow', payload, `Allow ${v}`, refresh)(e);
        } }, 'Allow')),
      ['macos', 'chromeos'].includes(d.platform) ? null : lrowStack('YouTube',
        'SafeSearch puts YouTube in Restricted Mode, which hides live streams and live chat. Allow turns that off for YouTube only: Google, Bing and DuckDuckGo stay on SafeSearch.',
        h('button', { class: 'btn small', onclick: sendCmd(d, 'set_allow_youtube', { allow: true }, 'Allow YouTube', refresh) }, 'Allow YouTube'),
        h('button', { class: 'btn small', onclick: sendCmd(d, 'set_allow_youtube', { allow: false }, 'Restrict YouTube', refresh) }, 'Restrict again')),
      wrongPolicy(d, w, refresh),
      lrowStack('Removal and passwords', 'Each code works once and is shown only here.',
        h('button', { class: 'btn small', onclick: secret('uninstall_token', 'Uninstall token', w.tokenHint) }, 'Make uninstall token'),
        h('button', { class: 'btn small', onclick: secret('reset_password', 'New block it. password', w.resetHint) }, 'Reset their password'))),
    secretOut));
}

// S17c: the PC's "This is wrong" button (a 20 s wait, a few uses a day, only
// that page or image). The partner picks: told after, or asked first.
const WRONG_WAIT = [10, 20, 30, 60];
const WRONG_LIMIT = [1, 3, 5, 10];
function wrongPolicy(d, w, refresh) {
  const parent = d.mode === 'parent';
  const how = pillChoice([[false, 'Tell me'], [true, 'Ask me']], false, 'Tell me or ask me');
  const wait = pillChoice(WRONG_WAIT.map((s) => [s, `${s} s`]), 20, 'Wait before it works');
  const limit = pillChoice(WRONG_LIMIT.map((n) => [n, `${n} a day`]), 3, 'Uses a day');
  return lrowStack('"This is wrong" button', parent
    ? `When ${w.them} says a block is wrong, they wait, then it asks you here. Only that page or image is let off, never the app or site.`
    : `When ${w.them} says a block is wrong, they wait first, and only that page or image is let off. Tell me: you get a push after. Ask me: you approve it here first.`,
    h('div', { class: 'stack tight' },
      parent ? null : how.el,
      h('p', { class: 'muted small' }, 'Wait before it works'), wait.el,
      h('p', { class: 'muted small' }, 'Uses a day'), limit.el),
    h('div', { class: 'row wrap-gap' },
      h('button', { class: 'btn small', onclick: (e) => sendCmd(d, 'set_wrong_policy',
        { ask: parent ? true : how.value, daily_limit: limit.value, wait_secs: wait.value }, '"This is wrong" settings', refresh)(e) },
      'Save')));
}

const CMD_LABEL = {
  pause: (p) => `Pause ${minLabel(p.minutes)}`, resume: () => 'Resume', set_strictness: (p) => `Strictness: ${p.strictness}`,
  add_allow: (p) => `Allow ${p.app ?? p.domain}`, uninstall_token: () => 'Uninstall token', reset_password: () => 'Password reset',
  approve_unblock: (p) => `Approve request (${minLabel(p.minutes)})`, deny_unblock: () => 'Keep blocked',
  set_allow_youtube: (p) => (p.allow ? 'Allow YouTube' : 'Restrict YouTube'),
  approve_update: (p) => `Allow update ${p.version}`,
  set_wrong_policy: (p) => `"This is wrong": ${p.ask ? 'ask me' : 'tell me'}, ${p.wait_secs} s, ${p.daily_limit} a day`,
};

function renderCommands(el, cmds) {
  const queued = api.queue.items();
  if (!cmds.length && !queued.length) return el.replaceChildren();
  const now = Date.now();
  el.replaceChildren(section('Your recent commands', h('ul', { class: 'list' },
    queued.map((q) => h('li', {}, h('span', {}, q.label ?? q.op.t), h('span', { class: 'tag warn' }, 'Waiting for signal'))),
    cmds.map((c) => {
      const status = c.status === 'applied' ? h('span', { class: 'tag ok' }, 'Done')
        : c.status === 'rejected' ? h('span', { class: 'tag alert', title: c.result ?? '' }, `Refused${c.result ? `: ${c.result}` : ''}`)
          : new Date(c.expires_at) < now ? h('span', { class: 'tag' }, 'Expired')
            : h('span', { class: 'tag' }, 'Waiting for the PC');
      return h('li', {}, h('span', {}, (CMD_LABEL[c.kind] ?? (() => c.kind))(c.payload ?? {}), h('span', { class: 'muted small' }, ` · ${fmtDate(c.created_at)}`)), status);
    }))));
}

// S15: the weekly summary the PC sends (counts only).
function renderSummaries(el, sums, w) {
  if (!sums.length) return el.replaceChildren();
  const s = sums[0];
  const n = (x, one, many) => `${x} ${x === 1 ? one : many}`;
  const end = new Date(`${s.week_end}T12:00:00`);
  const start = new Date(end.getTime() - 6 * 86400000);
  const day = (d) => d.toLocaleDateString(undefined, { day: 'numeric', month: 'short' });
  // S23: a spec list with tabular numbers and one sentence, no tiles.
  const row = (k, v) => h('div', {}, h('dt', {}, k), h('dd', { class: 'num' }, v));
  const sentence = s.struggling
    ? `${w.Them} pressed "I'm struggling" ${n(s.struggling, 'time', 'times')} this week: a kind message could help.`
    : s.streak_days >= 7 ? `A full week without a block. That's worth saying out loud.`
      : s.blocks === 0 ? 'No blocks this week.'
        : `${n(s.blocks, 'block', 'blocks')} this week, and a ${n(s.streak_days, 'day', 'day')} streak so far.`;
  el.replaceChildren(section('This week',
    h('p', { class: 'lead-s' }, sentence),
    h('dl', { class: 'specs tight' },
      row('Streak', n(s.streak_days, 'day', 'days')),
      row('Best streak', n(s.best_days, 'day', 'days')),
      row('Blocks', String(s.blocks)),
      row('Adult sites', String(s.sites)),
      row('Images', String(s.images)),
      row('Text', String(s.text_blocks)),
      row('Pauses', String(s.pauses)),
      row('"I\'m struggling"', String(s.struggling)),
      row('Marked wrong', String(s.wrong ?? 0))),
    h('p', { class: 'muted small' }, `${day(start)} to ${day(end)}. Counts only, never what was on screen.`),
    sums.length > 1 ? h('div', { class: 'block' },
      h('h4', {}, 'Earlier weeks'),
      h('dl', { class: 'specs tight' }, sums.slice(1, 6).map((x) =>
        row(`Week to ${day(new Date(`${x.week_end}T12:00:00`))}`, `${n(x.blocks, 'block', 'blocks')} · ${n(x.streak_days, 'day', 'days')} streak`)))) : null));
}

function renderEvents(el, ev) {
  const only = h('input', { type: 'checkbox' });
  const list = h('ul', { class: 'list events' });
  const draw = () => list.replaceChildren(...ev
    .filter((e) => !only.checked || describe(e).tone === 'alert')
    .map((e) => {
      const x = describe(e);
      return h('li', { class: x.tone }, h('span', {}, x.text), h('span', { class: 'muted small' }, fmtDate(e.occurred_at)));
    }));
  only.addEventListener('change', draw);
  draw();
  el.replaceChildren(section('Activity',
    h('label', { class: 'check small' }, only, ' Alerts only'),
    ev.length ? list : h('p', { class: 'muted' }, 'Nothing yet. Leave the PC on and online, and blocks and alerts show up here.'),
    h('p', { class: 'muted small' }, 'Counts and app names only. Never screenshots or screen text.')));
}

function renderQuotes(el, qs, person, refresh) {
  const text = h('textarea', { maxlength: 200, rows: 3, placeholder: 'Something short and kind they will see when something is blocked.' });
  const author = h('input', { type: 'text', maxlength: 60, placeholder: 'Author (e.g. your name)' });
  let editing = null;
  const left = h('span', { class: 'hint' }, '200 left');
  text.addEventListener('input', () => { left.textContent = `${200 - text.value.length} left`; });
  const save = h('button', { class: 'btn small primary', type: 'submit' }, 'Add quote');
  const form = h('form', { class: 'stack', onsubmit: (e) => {
    e.preventDefault();
    busy(save, async () => {
      const t = text.value.trim();
      const a = author.value.trim();
      if (!t || !a) throw new Error('Add the quote and who said it.');
      const op = editing
        ? { t: 'quote_edit', id: editing, text: t, author: a }
        : { t: 'quote_add', person: person.id, partner: session.user.id, text: t, author: a };
      const s = await api.act(op, editing ? 'Edit quote' : 'Add quote');
      toast(s === 'queued' ? "Saved. It's sent when you're back online." : 'Saved. It reaches their PCs in a moment.');
      refresh();
    });
  } }, field('Quote', text), left, field('Author', author), save);
  el.replaceChildren(section('Quotes on the block card',
    h('p', { class: 'muted small' }, 'When you add quotes, half of their block cards show one of yours.'),
    h('ul', { class: 'list' }, qs.map((q) => h('li', {},
      h('span', {}, `"${q.text}" — ${q.author}`),
      h('span', { class: 'row' },
        h('button', { class: 'link', onclick: () => {
          editing = q.id;
          text.value = q.text;
          author.value = q.author;
          save.textContent = 'Save changes';
          text.focus();
        } }, 'Edit'),
        h('button', { class: 'link', onclick: async (e) => {
          if (!(await ask({ title: 'Delete this quote', ok: 'Delete', danger: true }))) return;
          await busy(e.currentTarget, async () => { await api.act({ t: 'quote_del', id: q.id }, 'Delete quote'); refresh(); });
        } }, 'Delete'))))),
    form));
}

function renderVerses(el, picks, person, refresh) {
  if (!person.pairs.some((p) => p.device.verses_enabled)) {
    return el.replaceChildren(section('Bible verses',
      h('p', { class: 'muted small' }, 'Verses are off on their PCs. They can be turned on in block it. on the PC (Quotes page, no password needed).')));
  }
  // Keep the picker (and its place) across refreshes; only its lists repaint.
  el.replaceChildren(section('Bible verses',
    h('p', { class: 'muted small' }, 'Any verse of the World English Bible, with suggestions first. Shown on their block card as "verse" — reference — your name.'),
    versePicker({
      picked: picks,
      add: (v, btn) => busy(btn, async () => {
        const s = await api.act({ t: 'verse_add', person: person.id, partner: session.user.id, ...v }, `Verse ${formatRef(v)}`);
        toast(s === 'queued' ? "Saved. It's sent when you're back online." : `Added ${formatRef(v)}.`);
        refresh();
      }),
      remove: (p, btn) => busy(btn, async () => {
        await api.act({ t: 'verse_del', id: p.id }, 'Remove verse');
        refresh();
      }),
    })));
}

// Parent mode: who else manages this PC (co-parents see each other).
async function renderDevicePartners(el, pair, w) {
  if (pair.device.mode !== 'parent') return el.replaceChildren();
  let others = [];
  try { others = await api.devicePartners(pair.device_id); } catch { /* offline */ }
  el.replaceChildren(section('Parents on this PC',
    h('ul', { class: 'list' }, others.map((o) => h('li', {},
      h('span', {}, o.display_name, o.is_me ? h('span', { class: 'muted small' }, ' (you)') : null),
      h('span', { class: 'muted small' }, `since ${fmtDate(o.paired_at)}`)))),
    h('p', { class: 'muted small' }, 'To remove someone, use block it. on the PC (Partner page), or they can leave on the person\'s page.'),
    pair.role === 'parent' ? h('a', { class: 'btn small', href: '#/invite' }, 'Add a parent') : null));
}

// S15b: a person: their devices, quotes, verse picks, built-in pack choice.
async function personPage(id) {
  loading();
  let person, versions;
  try {
    [person, versions] = await Promise.all([
      api.myPeople(session.user.id).then((all) => all.find((x) => x.id === id)), loadVersions()]);
  } catch (e) {
    return page(h('p', { class: 'note alert' }, friendly(e)));
  }
  if (!person) return page(h('p', { class: 'note' }, "You don't look after this person."), h('a', { class: 'btn', href: '#/' }, 'Back'));
  const w = wording(person.pairs[0].device.mode);
  const title = h('h1', {}, person.name);
  const sections = { devices: h('div'), quotes: h('div'), verses: h('div'), pack: h('div'), me: h('div') };
  page(
    h('section', { class: 'hero small' },
      title,
      h('button', { class: 'link', onclick: async () => {
        const n = await askText({ title: 'Their name', value: person.name, max: 40 });
        if (!n || n === person.name) return;
        try { await api.setPersonName(person.id, n); person.name = n; title.textContent = n; toast('Saved.'); } catch (e) { toast(friendly(e), 'alert'); }
      } }, 'Rename')),
    Object.values(sections));

  sections.devices.replaceChildren(section(person.pairs.length === 1 ? 'Device' : 'Devices',
    h('ul', { class: 'devlist' }, person.pairs.map((p) => deviceRow(p.device, [], versions,
      (link) => renameButton(p.device.name, link, async (n) => { await api.setDeviceName(p.device_id, n); p.device.name = n; })))),
    h('p', { class: 'muted small' }, 'To add another PC of theirs, tap "Add a device" on the People page and pick them.')));

  const refresh = async () => {
    try {
      const fresh = (await api.myPeople(session.user.id)).find((x) => x.id === id) ?? person;
      const [qs, vs] = await Promise.all([
        api.quotes(id),
        fresh.pairs.some((p) => p.device.verses_enabled) ? api.versePicks(id) : Promise.resolve([]),
      ]);
      renderQuotes(sections.quotes, qs, fresh, refresh);
      renderVerses(sections.verses, vs, fresh, refresh);
    } catch (e) {
      toast(friendly(e), 'alert');
    }
  };
  renderPack(sections.pack, person);
  renderMe(sections.me, person, w);
  await refresh();
}

// S15b: the built-in quote pack: on/off and single quotes hidden. Saved at
// once; their PCs pick it up within seconds (or at the latest in an hour).
async function renderPack(el, person) {
  let off = !!person.pack_off;
  let hidden = new Set(person.pack_hidden || []);
  let list = [];
  let query = '';
  const rows = h('ul', { class: 'list pack' });
  const count = h('p', { class: 'muted small' });
  const search = h('input', { type: 'text', placeholder: 'Search the quotes', 'aria-label': 'Search the built-in quotes', spellcheck: 'false',
    oninput: () => { query = search.value; paintRows(); } });
  const save = async () => {
    await api.setPersonPack(person.id, off, [...hidden].sort());
    person.pack_off = off;
    person.pack_hidden = [...hidden];
  };
  const showAll = h('button', { class: 'btn small', type: 'button', onclick: (e) => busy(e.currentTarget, async () => {
    const before = hidden;
    hidden = new Set();
    try { await save(); } catch (x) { hidden = before; throw x; }
    paintRows();
  }) }, 'Show all again');
  const paintRows = () => {
    const n = list.filter((q) => hidden.has(q.key)).length;
    count.textContent = `${list.length - n} of ${list.length} shown.`;
    showAll.hidden = n === 0;
    const found = searchPack(list, query);
    rows.replaceChildren(...(found.length ? found.map((q) => {
      const shown = !hidden.has(q.key);
      const pill = h('button', { type: 'button', class: 'pill', 'aria-pressed': String(shown),
        'aria-label': shown ? 'Shown. Hide this quote' : 'Hidden. Show this quote' }, shown ? 'Shown' : 'Hidden');
      pill.addEventListener('click', () => busy(pill, async () => {
        if (shown) hidden.add(q.key); else hidden.delete(q.key);
        try { await save(); } catch (x) { if (shown) hidden.delete(q.key); else hidden.add(q.key); throw x; }
        paintRows();
      }));
      return h('li', { class: shown ? '' : 'off' },
        h('span', {}, `"${q.text}"`, q.author ? h('span', { class: 'muted small' }, ` — ${q.author}`) : null), pill);
    }) : [h('li', {}, h('span', { class: 'muted' }, 'No quote matches that. Try a shorter word.'))]));
  };
  const paint = () => {
    const toggle = pillChoice([['on', 'Use them'], ['off', 'Turn off']], off ? 'off' : 'on', 'Built-in quotes', (v) => {
      const was = off;
      off = v === 'off';
      save().then(() => { toast(off ? 'Built-in quotes are off.' : 'Built-in quotes are on.'); paint(); },
        (x) => { off = was; toast(friendly(x), 'alert'); paint(); });
    });
    el.replaceChildren(section('Built-in quotes',
      h('p', { class: 'muted small' }, off
        ? 'Off: their cards show only their own quotes and yours (and Suggested verses while verses are on).'
        : `block it. has ${list.length || 'a few hundred'} built-in quotes. Tap one to hide it. Your quotes still get half of all cards.`),
      toggle.el,
      off ? null : h('div', { class: 'stack' }, search, h('div', { class: 'row wrap-gap' }, count, showAll), rows)));
    if (!off) paintRows();
  };
  try { list = await loadPack(); } catch (e) { return el.replaceChildren(section('Built-in quotes', h('p', { class: 'note alert' }, friendly(e)))); }
  paint();
}

// You and this person: leave (your quotes and verses for them go too).
function renderMe(el, person, w) {
  el.replaceChildren(section('You',
    h('p', { class: 'muted small' }, `You show as "${person.pairs[0].display_name}" on their cards. Change it on the Account page (one name for everyone you look after).`),
    h('button', { class: 'btn small danger', onclick: (e) => busy(e.currentTarget, async () => {
      if (!(await ask({ title: `Stop looking after ${person.name}`, body: `You stop being a ${w.you} on all their devices. Your quotes and verses for them are removed too.`, ok: 'Leave', danger: true }))) return;
      await api.leavePerson(person, session.user.id);
      toast('Done.');
      go('#/');
    }) }, `Leave ${person.name}`)));
}

// -------------------------------------------------------------- account

async function accountPage() {
  loading();
  let keys = [];
  let myName = '';
  try {
    const [k, pairs] = await Promise.all([api.listPasskeys(), api.myDevices(session.user.id)]);
    keys = k;
    myName = pairs[0]?.display_name ?? '';
  } catch (e) {
    toast(friendly(e), 'alert');
  }
  // S15b: one name for everyone you look after.
  const nameIn = h('input', { type: 'text', maxlength: 40, value: myName, placeholder: 'e.g. Mum, Dad, Sam' });
  const nameSection = myName ? section('Your name',
    field('Shown with your quotes and verses', nameIn, 'The same for everyone you look after, e.g. “— Mum”.'),
    h('button', { class: 'btn small', onclick: (e) => busy(e.currentTarget, async () => {
      const n = nameIn.value.trim();
      if (!n) throw new Error('Type your name.');
      await api.setMyName(n);
      toast('Saved.');
    }) }, 'Save name')) : null;
  const keyName = h('input', { type: 'text', maxlength: 40, placeholder: 'e.g. My iPhone' });
  const pw = h('input', { type: 'password', autocomplete: 'new-password', minlength: 10, 'aria-label': 'New password' });
  const passkeys = section('Passkeys',
    h('p', { class: 'muted small' }, 'Sign in with Face ID, Touch ID, your fingerprint or Windows Hello. Your password always still works.'),
    keys.length ? h('ul', { class: 'list' }, keys.map((k) => h('li', {},
      h('span', {}, k.name, h('span', { class: 'muted small' }, ` · ${k.last_used_at ? `used ${fmtDate(k.last_used_at)}` : `added ${fmtDate(k.created_at)}`}`)),
      h('span', { class: 'row' },
        h('button', { class: 'link', onclick: async () => {
          const n = await askText({ title: 'Rename passkey', value: k.name });
          if (n) { await api.renamePasskey(k.id, n.slice(0, 40)); route(); }
        } }, 'Rename'),
        h('button', { class: 'link', onclick: async (e) => {
          if (!(await ask({ title: `Remove "${k.name}"`, body: 'You can still sign in with your password.', ok: 'Remove', danger: true }))) return;
          await busy(e.currentTarget, async () => { await api.removePasskey(k.id); route(); });
        } }, 'Remove'))))) : null,
    api.passkeysSupported()
      ? h('div', { class: 'row wrap-gap' }, keyName,
        h('button', { class: 'btn small primary', onclick: (e) => busy(e.currentTarget, () => guarded(async () => {
          await api.addPasskey(keyName.value.trim() || guessDeviceName());
          toast('Passkey added. Next time, tap "Sign in with a passkey".');
          route();
        })) }, 'Add a passkey'))
      : h('p', { class: 'muted small' }, "This browser can't make passkeys."),
    h('p', { class: 'muted small' }, `Passkeys belong to this address (${SITE.host}). If the site moves, add them again.`));

  const install = installEvent
    ? h('button', { class: 'btn small', onclick: async () => { installEvent.prompt(); installEvent = null; } }, 'Install the app')
    : /iphone|ipad/i.test(navigator.userAgent) && !navigator.standalone
      ? h('p', { class: 'muted small' }, 'To install: tap Share, then "Add to Home Screen".') : null;

  page(
    h('section', { class: 'hero small' }, h('h1', {}, session.user.email)),
    section('Account', h('div', { class: 'lrows' },
      lrow('I use block it. as a', "Sets the wording before a device is paired. Each device's own mode decides its page.",
        h('div', { class: 'pills', role: 'radiogroup', 'aria-label': 'I use block it. as a' }, KINDS.map((k) => h('button', {
          type: 'button', class: 'pill', role: 'radio', 'aria-checked': String(myKind() === k.value), 'aria-pressed': String(myKind() === k.value),
          onclick: (e) => busy(e.currentTarget, async () => { await api.setKind(k.value); toast('Saved.'); route(); }),
        }, k.label)))),
      lrow('Recovery code', 'A one-time code that resets your password if email fails. A new one cancels the old one.',
        h('a', { class: 'btn small', href: '#/recovery-code/new' }, 'Make a new one')),
      lrowStack('Password', 'At least 10 characters.', pw,
        h('button', { class: 'btn small', onclick: (e) => busy(e.currentTarget, async () => {
          if (pw.value.length < 10) throw new Error('Use at least 10 characters.');
          await api.setPassword(pw.value);
          pw.value = '';
          toast('Password changed.');
        }) }, 'Change password')))),
    nameSection,
    passkeys,
    lockSection(),
    pushSection(),
    keysSection(),
    section('This app', h('div', { class: 'lrows' },
      install ? lrow('Install', 'Opens like an app, with notifications.', install) : null,
      lrow('Sign out', 'On this phone only. Your PCs stay protected.',
        h('button', { class: 'btn small', onclick: async () => { await api.signOut(); } }, 'Sign out')))),
    deleteSection());
}

// ------------------------------------------------- S14b: confirm it's you

// Runs fn; if the server wants a fresh check first, asks for one and runs
// fn again (once).
async function guarded(fn) {
  try {
    return await fn();
  } catch (e) {
    if (!api.needsStepup(e)) throw e;
    if (!(await confirmIt())) throw new Error('Cancelled.');
    return fn();
  }
}

// "Confirm it's you": a passkey (Face ID / fingerprint) if the account has
// one, else the password. Opens a 5-minute window. Resolves true/false.
async function confirmIt() {
  let keys = [];
  try { keys = await api.listPasskeys(); } catch { /* offline: the password path still shows */ }
  const usePasskey = keys.length > 0 && api.passkeysSupported();
  const usePassword = api.hasPasswordLogin(session?.user);
  return new Promise((resolve) => {
    const close = (ok) => { box.remove(); resolve(ok); };
    const pw = h('input', { type: 'password', autocomplete: 'current-password' });
    const passkeyBtn = usePasskey ? h('button', { class: 'btn primary', onclick: (e) => busy(e.currentTarget, async () => {
      await api.stepupWithPasskey();
      close(true);
    }) }, 'Use Face ID / fingerprint') : null;
    const pwBtn = h('button', { class: `btn ${usePasskey ? '' : 'primary'}`, onclick: (e) => busy(e.currentTarget, async () => {
      if (!pw.value) throw new Error('Type your password.');
      const until = await api.stepupWithPassword(session.user.email, pw.value);
      if (!until) throw new Error("That didn't work. Try again.");
      close(true);
    }) }, 'Confirm with password');
    const box = h('div', { class: 'scan', role: 'dialog', 'aria-modal': 'true', 'aria-label': "Confirm it's you" },
      h('div', { class: 'scan-box' },
        h('h3', {}, "Confirm it's you"),
        h('p', { class: 'muted small' }, 'This loosens protection, so we check first. It stays confirmed for 5 minutes.'),
        passkeyBtn,
        usePassword ? h('div', { class: 'stack' }, field('Password', pw), pwBtn) : null,
        !usePasskey && !usePassword ? h('p', { class: 'note' },
          'Sign out, sign in again with Google, then try again within 5 minutes. Adding a passkey in Account makes this one tap.') : null,
        h('button', { class: 'btn', onclick: () => close(false) }, 'Cancel')));
    document.body.append(box);
    (passkeyBtn ?? pw).focus?.();
  });
}

// ------------------------------------------------------ S14b: app lock

const lockOn = () => !!session && lockPrefs(localStorage, session.user.id).on;

// S15b: the lock screen draws at once from what this phone remembers
// (PIN length, passkeys), then checks with the server in the background.
// The PIN is tried as soon as its last digit is typed.
let lockDrawnFor = null;
const splash = () => h('div', { class: 'splash' }, brand());

async function lockPage() {
  const uid = session.user.id;
  if (lockDrawnFor === uid && root.querySelector('[data-lock]')) return; // keep what's typed
  const cached = cachedMethods(localStorage, uid);
  if (cached) drawLock(cached);
  else { document.body.classList.remove('tabs'); shownHash = null; root.replaceChildren(splash()); }
  let fresh = null;
  try {
    const [keys, digits] = await Promise.all([api.listPasskeys(), api.appPinDigits()]);
    fresh = { pin: digits, passkeys: keys.length };
    cacheMethods(localStorage, uid, fresh);
  } catch { /* offline: use what we know */ }
  if (!locked || session?.user?.id !== uid) return;
  // The lock is on but nothing is left to unlock with (the PIN was wiped
  // after 5 wrong tries and there's no passkey): don't leave a dead end,
  // turn it off and offer to set it up again.
  if (fresh && !fresh.passkeys && !fresh.pin) {
    setLockPrefs(localStorage, uid, { on: false });
    locked = false;
    lockDrawnFor = null;
    toast('Nothing to unlock with is set up any more, so the lock is off. Set it up again.', 'alert');
    return recovering ? route() : go('#/lock-setup');
  }
  const m = fresh ?? cached ?? { pin: 0, passkeys: 0 };
  if (!cached || m.pin !== cached.pin || m.passkeys !== cached.passkeys) drawLock(m);
}

// The server's view, after an instant unlock: a PIN changed (or removed,
// or locked out) on another phone wipes this phone's copy and locks again.
function confirmPinLater(uid, pin) {
  api.verifyAppPin(pin).catch(async (err) => {
    const msg = String(err?.message ?? '');
    if (!/wrong pin|no pin|too many|sign in again/i.test(msg)) return; // offline etc.
    await localPin.wipe(uid);
    if (session?.user?.id !== uid) return;
    if (/too many|sign in again/i.test(msg)) {
      toast(msg, 'alert');
      await api.signOut();
      return;
    }
    toast('Your PIN was changed on another device. Enter the new one.', 'alert');
    cacheMethods(localStorage, uid, { pin: /no pin/i.test(msg) ? 0 : PIN_DIGITS, passkeys: cachedMethods(localStorage, uid)?.passkeys ?? 0 });
    locked = false;
    lockNow();
  });
}

function unlockNow() {
  locked = false;
  lockDrawnFor = null;
  route();
}

function lockShell(...kids) {
  document.body.classList.remove('tabs');
  shownHash = null;
  enterDir = 'tab';
  root.replaceChildren(h('header', { class: 'top' }, h('span', { class: 'wordmark' }, brand())),
    h('main', { class: 'wrap', 'data-lock': '' }, ...kids));
}

function drawLock(m) {
  lockDrawnFor = session.user.id;
  const usePasskey = api.passkeysSupported() && (m.passkeys > 0 || !navigator.onLine);
  const pad = m.pin ? pinPad({
    digits: m.pin,
    label: m.pin === 6 ? 'Enter your 6-digit PIN' : 'Enter your PIN',
    onComplete: async (pin) => {
      const uid = session.user.id;
      // S15b: checked on this phone first (instant), the server after.
      const local = await localPin.check(uid, pin);
      if (local.result === 'ok') {
        unlockNow();
        confirmPinLater(uid, pin);
        return;
      }
      if (local.result === 'wrong') throw new Error(`Wrong PIN. ${local.left} ${local.left === 1 ? 'try' : 'tries'} left.`);
      if (local.result === 'locked') {
        toast('Too many wrong PINs. Sign in again.', 'alert');
        await api.signOut();
        return;
      }
      // Nothing on this phone yet: the server checks, then we remember it.
      try {
        await api.verifyAppPin(pin);
      } catch (err) {
        if (/sign in again/i.test(err.message)) {
          toast(err.message, 'alert');
          await api.signOut();
          return;
        }
        throw err;
      }
      // S15b: a PIN from before is 6 digits: swap it for 4 now.
      if (pin.length === 6) return newPinAfterUnlock(pin);
      await localPin.save(uid, pin).catch(() => {});
      unlockNow();
    },
  }) : null;
  const passkeyBtn = usePasskey ? h('button', { class: `btn ${pad ? '' : 'primary'}`, onclick: (e) => busy(e.currentTarget, async () => {
    // Online: checked by the server (also confirms it's you for 5 min).
    if (navigator.onLine) await api.stepupWithPasskey();
    else await api.localPasskeyCheck();
    unlockNow();
  }) }, 'Use Face ID / fingerprint') : null;
  lockShell(
    h('section', { class: 'hero small lock-hero' }, h('h1', {}, 'Unlock')),
    h('div', { class: 'panel lock-panel' },
      pad?.el, passkeyBtn,
      !passkeyBtn && !pad ? h('p', { class: 'note' }, navigator.onLine
        ? 'No way to unlock is set up on this phone. Sign out and sign in again.'
        : "You're offline. Unlocking with a PIN needs a connection.") : null,
      h('p', { class: 'links' }, h('button', { class: 'link', onclick: () => api.signOut() }, 'Sign out'))));
  pad?.focus();
}

// S15b: after unlocking with an old 6-digit PIN, pick a 4-digit one (the old
// PIN is the proof, so no extra check). "Later" asks again next time.
function newPinAfterUnlock(oldPin) {
  let first = null;
  const pad = pinPad({
    digits: PIN_DIGITS,
    label: 'Choose a new 4-digit PIN',
    onComplete: async (pin) => {
      if (!first) {
        if (weakPin(pin)) throw new Error("Pick a PIN that's harder to guess.");
        first = pin;
        pad.reset('', 'Enter it again');
        return;
      }
      if (pin !== first) { first = null; pad.reset(); pad.fail("They didn't match. Start again."); return; }
      await api.setAppPin(pin, oldPin);
      await localPin.save(session.user.id, pin).catch(() => {});
      cacheMethods(localStorage, session.user.id, { pin: PIN_DIGITS, passkeys: cachedMethods(localStorage, session.user.id)?.passkeys ?? 0 });
      toast('New PIN set.');
      unlockNow();
    },
  });
  lockShell(
    h('section', { class: 'hero small lock-hero' }, h('h1', {}, 'New PIN')),
    h('div', { class: 'panel lock-panel' },
      h('p', { class: 'muted small' }, 'PINs are 4 digits now, and checked as soon as you type the last one.'),
      pad.el,
      h('p', { class: 'links' }, h('button', { class: 'link', onclick: unlockNow }, 'Later'))));
  pad.focus();
}

function lockNow() {
  if (!lockOn() || locked) return;
  locked = true;
  document.querySelector('.scan')?.remove();
  route();
}

// First sign-in on this phone: offer the app lock and notifications.
async function lockSetupPage() {
  loading();
  let keys = [];
  let pin = 0;
  try {
    [keys, pin] = await Promise.all([api.listPasskeys(), api.appPinDigits()]);
    cacheMethods(localStorage, session.user.id, { pin, passkeys: keys.length });
  } catch { /* offline */ }
  const done = (on) => {
    setLockPrefs(localStorage, session.user.id, { on });
    go(nextHash());
  };
  page(
    h('section', { class: 'hero small' }, h('h1', {}, 'Lock this app')),
    h('div', { class: 'panel' },
      h('p', {}, 'Ask for Face ID, your fingerprint or a PIN when the app opens or comes back after 5 minutes. Recommended: this app can pause protection.'),
      api.passkeysSupported() && !keys.length ? h('button', { class: 'btn primary', onclick: (e) => busy(e.currentTarget, () => guarded(async () => {
        await api.addPasskey(guessDeviceName());
        toast('Passkey added.');
        done(true);
      })) }, 'Use Face ID / fingerprint') : null,
      keys.length && api.passkeysSupported() ? h('button', { class: 'btn primary', onclick: () => done(true) }, 'Lock with my passkey') : null,
      pin ? h('button', { class: 'btn', onclick: () => done(true) }, 'Lock with my PIN') : pinSetup(() => done(true)),
      h('button', { class: 'btn', onclick: () => done(false) }, 'Not now')),
    pushSection());
}

// Set (or change) the 4-digit PIN: type it, type it again. Needs a fresh
// check ("Confirm it's you"); checked and stored by our server only.
function pinSetup(onDone, label = 'Set a 4-digit PIN') {
  let first = null;
  const pad = pinPad({
    digits: PIN_DIGITS,
    label,
    onComplete: async (pin) => {
      if (!first) {
        if (!isPin(pin)) throw new Error('The PIN is 4 digits.');
        if (weakPin(pin)) throw new Error("Pick a PIN that's harder to guess.");
        first = pin;
        pad.reset('', 'Enter it again');
        return;
      }
      if (pin !== first) { first = null; pad.reset('', label); pad.fail("They didn't match. Start again."); return; }
      try {
        await guarded(() => api.setAppPin(pin));
        await localPin.save(session.user.id, pin).catch(() => {});
      } catch (e) {
        first = null;
        pad.reset('', label);
        throw e;
      }
      cacheMethods(localStorage, session.user.id, { pin: PIN_DIGITS, passkeys: cachedMethods(localStorage, session.user.id)?.passkeys ?? 0 });
      toast('PIN set.');
      onDone();
    },
  });
  return h('div', { class: 'stack' }, pad.el,
    h('p', { class: 'muted small center' }, 'Checked by our server; 5 wrong tries sign you out.'));
}

function lockSection() {
  const uid = session.user.id;
  const prefs = lockPrefs(localStorage, uid);
  const el = section('App lock', h('p', { class: 'muted small' }, 'Loading…'));
  (async () => {
    let keys = [];
    let pin = 0;
    try {
      [keys, pin] = await Promise.all([api.listPasskeys(), api.appPinDigits()]);
      cacheMethods(localStorage, uid, { pin, passkeys: keys.length });
    } catch { /* offline */ }
    const canLock = (keys.length && api.passkeysSupported()) || pin;
    el.replaceChildren(h('h3', {}, 'App lock'),
      h('p', { class: 'muted small' }, 'Asks for Face ID, your fingerprint or your PIN when the app opens or comes back after 5 minutes. On this phone only.'),
      canLock ? h('label', { class: 'check' }, h('input', { type: 'checkbox', checked: prefs.on, onchange: (e) => {
        setLockPrefs(localStorage, uid, { on: e.currentTarget.checked });
        toast(e.currentTarget.checked ? 'App lock on.' : 'App lock off.');
      } }), ' Lock this app') : h('p', { class: 'note' }, 'Add a passkey above or set a PIN first.'),
      pin ? h('div', { class: 'row wrap-gap' },
        h('span', { class: 'tag ok' }, pin === 6 ? 'Old 6-digit PIN set' : 'PIN set'),
        h('button', { class: 'btn small', onclick: (e) => busy(e.currentTarget, async () => {
          await api.clearAppPin();
          await localPin.wipe(uid);
          cacheMethods(localStorage, uid, { pin: 0, passkeys: keys.length });
          toast('PIN removed.');
          route();
        }) }, 'Remove PIN')) : null,
      pinSetup(() => route(), pin ? 'Change to a new 4-digit PIN' : 'Set a 4-digit PIN'));
  })();
  return el;
}

function pushSection() {
  const el = section('Notifications', h('p', { class: 'muted small' }, 'Loading…'));
  (async () => {
    let state = 'unsupported';
    try { state = await api.pushState(); } catch { /* offline */ }
    const ios = /iphone|ipad/i.test(navigator.userAgent) && !navigator.standalone;
    el.replaceChildren(h('h3', {}, 'Notifications'),
      h('p', { class: 'muted small' }, 'Get a notification on this phone when a PC asks to unblock something or something looks like tampering. It says which PC and what happened, never what was on screen.'),
      state === 'unsupported' ? h('p', { class: 'note' }, ios
        ? 'On iPhone, install the app first: tap Share, then "Add to Home Screen", and open it from there.'
        : SITE.vapidPublicKey ? "This browser can't show notifications." : "Notifications aren't switched on yet.")
        : state === 'denied' ? h('p', { class: 'note' }, 'Notifications are blocked for this site. Allow them in the browser settings.')
          : state === 'on'
            ? h('div', { class: 'row wrap-gap' }, h('span', { class: 'tag ok' }, 'On for this phone'),
              h('button', { class: 'btn small', onclick: (e) => busy(e.currentTarget, async () => {
                await api.disablePush();
                toast('Notifications off.');
                el.replaceWith(pushSection());
              }) }, 'Turn off'))
            : h('button', { class: 'btn small primary', onclick: (e) => busy(e.currentTarget, async () => {
              await api.enablePush();
              toast('Notifications on.');
              el.replaceWith(pushSection());
            }) }, 'Turn on notifications'));
  })();
  return el;
}

function keysSection() {
  const el = section('Phones that can send commands', h('p', { class: 'muted small' }, 'Loading…'));
  (async () => {
    let keys = [];
    let mine = null;
    try { [keys, mine] = await Promise.all([api.listSigningKeys(), api.thisPhoneKey()]); } catch { /* offline */ }
    el.replaceChildren(h('h3', {}, 'Phones that can send commands'),
      h('p', { class: 'muted small' }, 'Each phone signs your commands with its own key, and the PC checks it. Remove a phone you lost.'),
      keys.length ? h('ul', { class: 'list' }, keys.map((k) => h('li', {},
        h('span', {}, k.name, mine?.publicB64 === k.public_key ? h('span', { class: 'muted small' }, ' (this phone)') : null,
          h('span', { class: 'muted small' }, ` · added ${fmtDate(k.created_at)}`)),
        h('button', { class: 'link', onclick: (e) => busy(e.currentTarget, async () => {
          if (!(await ask({ title: `Remove "${k.name}"`, body: "Commands it signed before still count; it can't send new ones.", ok: 'Remove', danger: true }))) return;
          await api.removeSigningKey(k.id);
          if (mine?.publicB64 === k.public_key) await api.dropThisPhoneKey();
          route();
        }) }, 'Remove')))) : h('p', { class: 'muted small' }, 'None yet. This phone gets one the first time you send a command.'));
  })();
  return el;
}

function deleteSection() {
  const email = h('input', { type: 'email', autocomplete: 'off', inputmode: 'email', placeholder: session.user.email });
  return section('Delete my account',
    h('p', { class: 'muted small' }, 'Deletes your account and everything in it: your pairings, quotes, verse picks, passkeys and notifications. It can\'t be undone. The PCs you were paired with keep protecting with their own settings and password; their other partners see that you left.'),
    field('Type your email to confirm', email),
    h('button', { class: 'btn small danger', onclick: (e) => busy(e.currentTarget, () => guarded(async () => {
      if (email.value.trim().toLowerCase() !== String(session.user.email).toLowerCase()) {
        throw new Error("That isn't the email of this account.");
      }
      if (!(await ask({ title: 'Delete your account', body: "Everything in it goes for good. This can't be undone.", ok: 'Delete', danger: true }))) return;
      await api.deleteAccount(email.value.trim());
      toast('Your account is deleted.');
    })) }, 'Delete my account'));
}

function guessDeviceName() {
  const ua = navigator.userAgent;
  if (/iphone/i.test(ua)) return 'iPhone';
  if (/ipad/i.test(ua)) return 'iPad';
  if (/android/i.test(ua)) return 'Android phone';
  if (/windows/i.test(ua)) return 'Windows Hello';
  if (/mac/i.test(ua)) return 'Mac';
  return 'Passkey';
}

// ----------------------------------------------------------------- boot

async function afterSignIn() {
  // New Google accounts: apply the role picked on the sign-up page, or ask.
  if (!session.user.user_metadata?.kind) {
    const k = api.takePendingKind();
    if (k) {
      try { await api.setKind(k); } catch { /* asked again next time */ }
    } else {
      return go('#/role');
    }
  }
  // S15b: checked in the background (it used to hold up every launch).
  api.hasRecoveryCode().then((has) => { if (!has && !locked) go('#/recovery-code'); }, () => { /* offline */ });
  if (!lockPrefs(localStorage, session.user.id).asked) return go('#/lock-setup');
  if (peekPending()) return go('#/pair');
  if (/^#\/(signin|signup|forgot|recover)?$/.test(location.hash) || !location.hash) go('#/');
  else route();
}

async function boot() {
  api.sb.auth.onAuthStateChange((event, s) => {
    const was = session;
    session = s;
    if (event === 'PASSWORD_RECOVERY') {
      // Owner decision 2026-12-01: a reset link skips the app lock (the
      // email itself is the check).
      recovering = true;
      locked = false;
      api.stepupFromSignin().catch(() => {});
      return setTimeout(route, 0);
    }
    if (event === 'SIGNED_OUT') {
      locked = false;
      lockDrawnFor = null;
      localPin.wipeAll();
      try {
        for (const k of Object.keys(localStorage)) if (k.startsWith('blockit.home.')) localStorage.removeItem(k);
      } catch { /* private mode */ }
      channel?.unsubscribe();
      return setTimeout(() => go('#/signin'), 0);
    }
    // A fresh sign-in counts as "confirmed it's you" for 5 minutes.
    if (event === 'SIGNED_IN') api.stepupFromSignin().catch(() => {});
    if (event === 'SIGNED_IN' && !was && booted) setTimeout(afterSignIn, 0);
  });
  // S15b: draw at once from what this phone remembers (lock screen, or the
  // last People list), before any network: the real session is checked
  // right after and replaces this.
  const emailLink = /token_hash=|access_token=|[?&]code=/.test(location.href);
  const hint = emailLink ? null : api.peekUser();
  if (hint) {
    session = { user: hint, provisional: true };
    if (lockOn()) { locked = true; lockPage(); } else if (onHome()) {
      const c = cachedHome();
      if (c) drawHome(c); // the fresh list is fetched once the session is checked
    }
  }
  // A link from one of our emails (confirm, reset, …): check it first.
  await api.takeEmailLink().catch(() =>
    setTimeout(() => toast('That email link has run out or was already used. Ask for a new one.', 'alert'), 0));
  const { data } = await api.sb.auth.getSession();
  if (hint && data.session?.user?.id !== hint.id) { locked = false; lockDrawnFor = null; }
  session = data.session;
  if ('scrollRestoration' in history) history.scrollRestoration = 'manual';
  visits.push(hashNow());
  window.addEventListener('hashchange', () => {
    if (!location.hash.startsWith('#/d/')) { channel?.unsubscribe(); channel = null; }
    const to = hashNow();
    if (shownHash && shownHash !== to) scrollMemo.set(shownHash, window.scrollY);
    enterDir = navDirection(visits, shownHash, to);
    pushVisit(visits, to, enterDir);
    route();
  });
  // S17b: pull to refresh on screens that show live data, and the iOS edge
  // swipe back in the installed app.
  pullToRefresh({
    enabled: () => !!session && !locked && !recovering && ['', 'p', 'd', 'account'].includes(routeInfo(location.hash).path),
    onRefresh: () => { flush(); return route(); },
  });
  edgeSwipeBack({
    enabled: () => standalone() && !!session && !locked && routeInfo(location.hash).depth > 0,
    view,
    onBack: () => { enterDir = 'back'; goBack(); },
  });
  // iOS only shows :active (tap feedback) with a touch listener present.
  document.addEventListener('touchstart', () => {}, { passive: true });
  const flush = () => api.queue.flush((item, e) => toast(`"${item.label}" was refused: ${friendly(e)}`, 'alert'))
    .then((n) => { if (n) { toast(`Sent ${n} saved action${n === 1 ? '' : 's'}.`); route(); } });
  window.addEventListener('online', () => { flush(); route(); });
  window.addEventListener('offline', route);
  api.queue.onChange(() => document.querySelector('header.top')?.replaceWith(nav()));
  window.addEventListener('beforeinstallprompt', (e) => { e.preventDefault(); installEvent = e; });
  // App lock: on open, and after 5 minutes in the background.
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'hidden') lockTimer.hidden();
    else {
      if (lockTimer.visible()) lockNow();
      // An installed app can stay open for days: look for a new version.
      navigator.serviceWorker?.getRegistration().then((r) => r?.update()).catch(() => {});
    }
  });
  if (session && lockOn() && !recovering) locked = true;
  booted = true;
  if (session) {
    flush();
    await afterSignIn();
  } else {
    route();
  }
  if ('serviceWorker' in navigator) {
    // A new version took over (sw.js skips waiting): reload once so the page
    // isn't left running the old code.
    const hadController = !!navigator.serviceWorker.controller;
    let reloaded = false;
    navigator.serviceWorker.addEventListener('controllerchange', () => {
      if (hadController && !reloaded) { reloaded = true; location.reload(); }
    });
    navigator.serviceWorker.register('/sw.js').catch(() => {});
  }
}

boot();

// S23: a device's state in words, and the one thing (if any) that needs
// action: a recent alert, else an update.
function deviceState(d, latest, versions, now = Date.now()) {
  const ago = d.last_seen_at ? now - new Date(d.last_seen_at).getTime() : null;
  const online = ago !== null && ago < 12 * 60 * 1000;
  const seen = ago === null ? 'Not yet' : `${timeAgo(ago)}${online ? '' : ', offline now'}`;
  const state = ago === null ? 'Not checked in yet' : online ? `On · checked in ${timeAgo(ago)}` : `Offline · last checked in ${timeAgo(ago)}`;
  const alert = latest.find((e) => e.device_id === d.id && describe(e).tone === 'alert');
  const upd = needsUpdate(d, versions);
  const action = alert ? `${describe(alert).text} · ${timeAgo(now - new Date(alert.occurred_at))}`
    : upd ? `Needs updating to ${upd.version}` : null;
  return { online, seen, state, action };
}

// One row per device: name, state, and the action line with a red dot.
function deviceRow(d, latest, versions, extra = null) {
  const { state, action } = deviceState(d, latest, versions);
  const link = h('a', { href: `#/d/${d.id}`, class: 'what' }, h('strong', {}, d.name), h('span', {}, state),
    action ? h('span', { class: 'act-line' }, action) : null);
  return h('li', { class: action ? 'act' : null }, link, extra ? extra(link) : null);
}
