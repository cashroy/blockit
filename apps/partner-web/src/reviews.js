// /reviews: the public reviews (newest first) and the form. A review goes to
// the `reviews` Edge Function, which checks for spam (honeypot, time on the
// form, Cloudflare Turnstile once its key is set), stores it and emails it to
// the owner. Public reviews show here at once; the owner can hide one from
// /stats. No supabase-js here: two plain requests.
import './track.js';
import './star.js'; // star count + after-download note
import { redirectIfOldAddress } from './redirect.js';
import { SITE } from './site.gen.js';
import { starText, summary, niceDate } from './stars.js';

redirectIfOldAddress();

const el = (tag, props = {}, ...kids) => {
  const e = Object.assign(document.createElement(tag), props);
  e.append(...kids.filter((k) => k != null));
  return e;
};

function reviewItem(r) {
  return el('li', { className: 'rv-item' },
    el('div', { className: 'rv-stars-shown', role: 'img', ariaLabel: `${r.stars} out of 5 stars` }, starText(r.stars)),
    el('p', { className: 'rv-body' }, r.body),
    el('p', { className: 'rv-meta' }, el('b', {}, r.name || 'Anonymous'), ` · ${niceDate(r.created_at)}`));
}

async function loadReviews() {
  const list = document.getElementById('rv-list');
  const sum = document.getElementById('rv-summary');
  if (!list) return;
  let rows;
  try {
    const r = await fetch(`${SITE.supabaseUrl}/rest/v1/rpc/public_reviews`, {
      method: 'POST',
      headers: { apikey: SITE.supabasePublishableKey, 'content-type': 'application/json' },
      body: '{}',
    });
    if (!r.ok) throw new Error(`HTTP ${r.status}`);
    rows = await r.json();
  } catch {
    list.replaceChildren(el('li', { className: 'rv-empty muted' }, "Couldn't load reviews just now."));
    return;
  }
  const s = summary(rows);
  if (s && sum) {
    sum.hidden = false;
    sum.replaceChildren(el('span', { className: 'rv-stars-shown', ariaHidden: 'true' }, starText(Math.round(s.avg))),
      el('b', {}, ` ${s.avg.toFixed(1)} out of 5`), ` from ${s.count} review${s.count === 1 ? '' : 's'}`);
  }
  list.replaceChildren(...(rows.length ? rows.map(reviewItem)
    : [el('li', { className: 'rv-empty muted' }, 'No public reviews yet. Be the first.')]));
}

// ------------------------------------------------------------- the form

let turnstileId = null;
function loadTurnstile() {
  const box = document.getElementById('rv-turnstile');
  if (!SITE.turnstileSiteKey || !box) return;
  window.onBlockitTurnstile = () => {
    turnstileId = window.turnstile.render(box, { sitekey: SITE.turnstileSiteKey, theme: 'light', action: 'review' });
  };
  document.head.append(el('script', {
    src: 'https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit&onload=onBlockitTurnstile', async: true, defer: true,
  }));
}

// What the form says, checked like the function checks it. Returns
// { error } or { review }.
export function readForm(f) {
  const stars = Number(f.stars);
  const body = String(f.body ?? '').trim();
  const name = String(f.name ?? '').trim();
  if (!(stars >= 1 && stars <= 5)) return { error: 'Pick a rating from 1 to 5 stars.' };
  if (!body) return { error: 'Write a few words about how it went.' };
  if (body.length > 1000) return { error: 'Keep it under 1000 characters.' };
  if (name.length > 40) return { error: 'Keep the name under 40 characters.' };
  if (f.vis !== 'public' && f.vis !== 'private') return { error: 'Choose public or private.' };
  return { review: { stars, body, name, public: f.vis === 'public' } };
}

function setupForm() {
  const form = document.getElementById('rv-form');
  if (!(form instanceof HTMLFormElement)) return;
  const err = document.getElementById('rv-error');
  const send = document.getElementById('rv-send');
  const body = document.getElementById('rv-body');
  const count = document.getElementById('rv-count');
  const opened = Date.now();
  body?.addEventListener('input', () => { count.textContent = `${body.value.length} / 1000`; });
  const showError = (m) => { err.textContent = m; err.hidden = !m; };

  form.addEventListener('submit', async (e) => {
    e.preventDefault();
    const fd = new FormData(form);
    const { error, review } = readForm(Object.fromEntries(fd));
    if (error) return showError(error);
    showError('');
    const token = turnstileId != null ? window.turnstile?.getResponse(turnstileId) : undefined;
    if (SITE.turnstileSiteKey && !token) return showError('Please finish the check above the button.');
    send.disabled = true;
    send.textContent = 'Sending…';
    try {
      const r = await fetch(SITE.reviewsUrl, {
        method: 'POST',
        headers: { apikey: SITE.supabasePublishableKey, 'content-type': 'application/json' },
        body: JSON.stringify({ ...review, token, website: fd.get('website') ?? '', ms: Date.now() - opened }),
      });
      const out = await r.json().catch(() => ({}));
      if (!r.ok) throw new Error(out.error || "Couldn't send it. Please try again.");
      form.hidden = true;
      const thanks = document.getElementById('rv-thanks');
      document.getElementById('rv-thanks-text').textContent = review.public
        ? 'Your review is up on this page now, and I got a copy.'
        : 'Your review went to me only. It won\'t be shown on the site.';
      thanks.hidden = false;
      thanks.focus();
      if (review.public) loadReviews();
    } catch (x) {
      showError(x instanceof TypeError ? 'No connection. Please try again.' : x.message);
      if (turnstileId != null) window.turnstile?.reset(turnstileId);
    } finally {
      send.disabled = false;
      send.textContent = 'Send review';
    }
  });
}

if (typeof document !== 'undefined') {
  loadReviews();
  setupForm();
  loadTurnstile();
}
