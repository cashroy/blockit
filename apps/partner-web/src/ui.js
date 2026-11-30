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
    t = h('div', { id: 'toast', role: 'status', 'aria-live': 'polite' });
    document.body.append(t);
  }
  t.className = `toast show ${tone}`;
  t.textContent = text;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => t.classList.remove('show'), 4200);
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
  if (/failed to fetch|network/i.test(m)) return "You're offline. Try again when you have signal.";
  return m;
}

export function fmtDate(iso) {
  const d = new Date(iso);
  return d.toLocaleString(undefined, { day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' });
}
