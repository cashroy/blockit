// Tiny DOM helpers (no framework).

export function h(tag, attrs = {}, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs ?? {})) {
    if (v === undefined || v === null || v === false) continue;
    if (k === 'class') el.className = v;
    else if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (k === 'value') el.value = v;
    else if (v === true) el.setAttribute(k, '');
    else el.setAttribute(k, v);
  }
  for (const kid of kids.flat(Infinity)) {
    if (kid === null || kid === undefined || kid === false) continue;
    el.append(kid instanceof Node ? kid : document.createTextNode(String(kid)));
  }
  return el;
}

export const brand = () => h('span', { class: 'brand' }, 'block it', h('span', { class: 'dot' }, '.'));

let toastTimer;
export function toast(text, tone = 'info') {
  let t = document.getElementById('toast');
  if (!t) {
    const msg = h('span', { class: 'toast-text' });
    const close = h('button', { type: 'button', class: 'toast-close', 'aria-label': 'Close' }, '×');
    t = h('div', { id: 'toast', role: 'status', 'aria-live': 'polite' }, msg, close);
    close.onclick = () => { clearTimeout(toastTimer); t.classList.remove('show'); };
    document.body.append(t);
  }
  t.className = `toast show ${tone}`;
  t.querySelector('.toast-text').textContent = text;
  clearTimeout(toastTimer);
  // Alerts stay longer: they usually say what to do next.
  toastTimer = setTimeout(() => t.classList.remove('show'), tone === 'alert' ? 7000 : 4200);
}

export function field(label, input, hint) {
  return h('label', { class: 'field' }, h('span', { class: 'label' }, label), input, hint ? h('span', { class: 'hint' }, hint) : null);
}

// Runs fn with the button busy; shows the error text if it throws.
export async function busy(btn, fn) {
  if (btn.disabled) return;
  btn.disabled = true;
  btn.classList.add('busy');
  try {
    return await fn();
  } catch (e) {
    toast(friendly(e), 'alert');
  } finally {
    btn.disabled = false;
    btn.classList.remove('busy');
  }
}

export function friendly(e) {
  const m = String(e?.message ?? e ?? 'Something went wrong.');
  if (/invalid login credentials/i.test(m)) return "That email and password don't match.";
  if (/email not confirmed/i.test(m)) return 'Confirm your email first: open the link we sent you.';
  if (/user already registered/i.test(m)) return 'There is already an account with that email. Sign in instead.';
  if (/rate limit|too many/i.test(m)) return 'Too many tries. Wait a few minutes and try again.';
  if (/NotAllowedError|not allowed|cancel/i.test(e?.name ?? '') || /The operation either timed out or was not allowed/i.test(m)) {
    return 'Cancelled.';
  }
  // S25: the PC withdrew the request (its block screen went), or another
  // partner answered first.
  if (/withdrawn/i.test(m)) return 'That request is closed: the block screen it came from is gone.';
  if (/already decided/i.test(m)) return 'That request was already answered.';
  if (/failed to fetch|network/i.test(m)) return "You're offline. Try again when you have signal.";
  return m;
}

export function fmtDate(iso) {
  const d = new Date(iso);
  return d.toLocaleString(undefined, { day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' });
}

// S15: our own confirm dialog (no browser confirm()). Resolves true/false.
export function ask({ title, body, ok = 'OK', cancel = 'Cancel', danger = false }) {
  return new Promise((resolve) => {
    const no = h('button', { type: 'button', class: 'btn small' }, cancel);
    const yes = h('button', { type: 'button', class: `btn small ${danger ? 'primary' : 'ink'}` }, ok);
    const box = h('div', { class: 'dialog', role: 'alertdialog', 'aria-modal': 'true', 'aria-labelledby': 'dialog-title' },
      h('h2', { id: 'dialog-title' }, title, h('span', { class: 'dot' }, '.')),
      body ? h('p', { class: 'muted' }, body) : null,
      h('div', { class: 'row wrap-gap' }, no, yes));
    const back = h('div', { class: 'dialog-back' }, box);
    const prev = document.activeElement;
    const done = (v) => {
      document.removeEventListener('keydown', key, true);
      back.remove();
      prev?.focus?.();
      resolve(v);
    };
    const key = (e) => {
      if (e.key === 'Escape') { e.preventDefault(); done(false); }
      if (e.key === 'Tab') {
        e.preventDefault();
        (document.activeElement === no ? yes : no).focus();
      }
    };
    no.addEventListener('click', () => done(false));
    yes.addEventListener('click', () => done(true));
    back.addEventListener('pointerdown', (e) => { if (e.target === back) done(false); });
    document.addEventListener('keydown', key, true);
    document.body.append(back);
    setTimeout(() => no.focus(), 20);
  });
}

// S15: a row of pill buttons, one chosen (instead of a <select>).
// options: [[value, label], ...]. Returns { el, get value() }.
export function pillChoice(options, initial, label, onChange = null) {
  let value = initial;
  const el = h('div', { class: 'pills', role: 'radiogroup', 'aria-label': label });
  const paint = () => el.replaceChildren(...options.map(([v, l]) => h('button', {
    type: 'button', class: 'pill', role: 'radio', 'aria-checked': String(v === value), 'aria-pressed': String(v === value),
    onclick: () => { value = v; paint(); onChange?.(v); },
  }, l)));
  paint();
  return { el, get value() { return value; } };
}

// S15: ask for a short text (no browser prompt()). Resolves the text or null.
export function askText({ title, value = '', ok = 'Save', max = 40 }) {
  return new Promise((resolve) => {
    const input = h('input', { type: 'text', maxlength: max, value, 'aria-label': title });
    const no = h('button', { type: 'button', class: 'btn small' }, 'Cancel');
    const yes = h('button', { type: 'submit', class: 'btn small ink' }, ok);
    const form = h('form', { class: 'dialog', role: 'dialog', 'aria-modal': 'true', 'aria-labelledby': 'dialog-title' },
      h('h2', { id: 'dialog-title' }, title, h('span', { class: 'dot' }, '.')),
      input, h('div', { class: 'row wrap-gap' }, no, yes));
    const back = h('div', { class: 'dialog-back' }, form);
    const done = (v) => { document.removeEventListener('keydown', key, true); back.remove(); resolve(v); };
    const key = (e) => { if (e.key === 'Escape') { e.preventDefault(); done(null); } };
    form.addEventListener('submit', (e) => { e.preventDefault(); done(input.value.trim() || null); });
    no.addEventListener('click', () => done(null));
    document.addEventListener('keydown', key, true);
    document.body.append(back);
    setTimeout(() => input.focus(), 20);
  });
}

// S15b: a PIN pad like a phone's: dots, a big 3×4 keypad, the hardware
// keyboard too. `onComplete(pin)` runs as soon as the last digit is typed;
// if it throws, the dots shake, clear, and its message shows.
export function pinPad({ digits = 4, label = 'Enter your PIN', onComplete }) {
  let value = '';
  let busyNow = false;
  const dots = h('div', { class: 'pin-dots', 'aria-hidden': 'true' });
  const live = h('p', { class: 'pin-msg', role: 'status', 'aria-live': 'polite' });
  const title = h('p', { class: 'pin-label' }, label);
  const paint = () => dots.replaceChildren(...Array.from({ length: digits }, (_, i) =>
    h('span', { class: `pin-dot${i < value.length ? ' on' : ''}` })));
  const fail = (msg) => {
    dots.classList.remove('shake');
    void dots.offsetWidth; // restart the animation
    dots.classList.add('shake');
    navigator.vibrate?.(120);
    value = '';
    paint();
    live.textContent = msg || '';
  };
  const press = async (d) => {
    if (busyNow) return;
    if (d === 'del') { value = value.slice(0, -1); paint(); return; }
    if (value.length >= digits) return;
    value += d;
    live.textContent = '';
    paint();
    if (value.length < digits) return;
    busyNow = true;
    pad.classList.add('busy');
    const pin = value;
    try {
      await onComplete(pin);
    } catch (e) {
      fail(e?.message || String(e));
    } finally {
      busyNow = false;
      pad.classList.remove('busy');
    }
  };
  const key = (d, text = d, aria = `Digit ${d}`) => h('button', { type: 'button', class: 'pin-key', 'aria-label': aria, onclick: () => press(d) }, text);
  const pad = h('div', { class: 'pin-pad' },
    ...['1', '2', '3', '4', '5', '6', '7', '8', '9'].map((d) => key(d)),
    h('span', { class: 'pin-key blank' }), key('0'),
    key('del', '⌫', 'Delete'));
  const el = h('div', { class: 'pin', tabindex: '-1' }, title, dots, live, pad);
  el.addEventListener('keydown', (e) => {
    if (/^[0-9]$/.test(e.key)) { e.preventDefault(); press(e.key); }
    else if (e.key === 'Backspace') { e.preventDefault(); press('del'); }
  });
  paint();
  return {
    el,
    focus: () => el.focus({ preventScroll: true }),
    reset(msg = '', newLabel = null) { value = ''; paint(); live.textContent = msg; if (newLabel) title.textContent = newLabel; },
    fail,
  };
}
