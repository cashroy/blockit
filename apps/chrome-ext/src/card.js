// block it. card (and the "I'm struggling" support screen), in an iframe
// over the page or as the whole tab for a blocked site.

const q = new URLSearchParams(location.search);
const tab = q.get('tab');
const page = q.get('page') === '1';
const cat = q.get('cat');
const $ = (id) => document.getElementById(id);
const send = (m) => chrome.runtime.sendMessage({ tab, page, ...m });

$('heading').textContent =
  cat === 'adult_domain' ? 'This site is blocked.' : cat === 'explicit_image' ? 'Explicit content blocked.' : 'This page is blocked.';

let quotes = [];
let info = {};
function pick() {
  return quotes.length ? quotes[Math.floor(Math.random() * quotes.length)] : null;
}
function showQuote(qt, textEl, byEl) {
  if (!qt) return false;
  $(textEl).textContent = qt[0];
  $(byEl).textContent = qt[1] ? '— ' + qt[1] : '';
  return true;
}

send({ t: 'card' }).then((r) => {
  if (!r) return;
  info = r;
  quotes = r.quotes ?? [];
  $('quote').hidden = !showQuote(pick(), 'quote-text', 'quote-by');
  if (r.mode === 'parent') $('wrong').textContent = 'Ask a parent';
  if (r.asked) showAsked(r.asked);
});

// S26: a parent's answer from their phone (an approval uncovers the page).
function showAsked(state) {
  $('wrong').textContent = state === 'denied' ? 'Kept blocked' : 'Request sent';
  $('wrong').disabled = true;
  $('pw').hidden = !info.hasPassword;
  $('msg').textContent =
    state === 'denied'
      ? 'Your parent said no on their phone.'
      : 'Your parent can say yes on their phone' + (info.hasPassword ? ', or type the password here.' : '.');
}
chrome.runtime.onMessage.addListener((m) => {
  if (m?.t === 'answered' && m.tab === tab && !m.approved) showAsked('denied');
});

$('out').onclick = () => send({ t: 'getMeOut' });

$('wrong').onclick = async () => {
  if (info.mode === 'parent' && info.canAsk) {
    const r = await send({ t: 'ask' });
    if (r?.ok) return showAsked('sent');
    $('msg').textContent = r?.why ?? 'The request did not go.';
    $('pw').hidden = !info.hasPassword;
    return;
  }
  if (info.mode === 'parent') {
    $('pw').hidden = false;
    $('msg').textContent = 'A parent can type the password to unblock this page.';
    $('pw-in').focus();
    return;
  }
  const r = await send({ t: 'wrong' });
  if (r && !r.ok) $('msg').textContent = r.why;
};

$('pw').onsubmit = async (e) => {
  e.preventDefault();
  const r = await send({ t: 'wrong', password: $('pw-in').value });
  $('pw-in').value = '';
  if (r && !r.ok) $('msg').textContent = r.why;
};

// Support screen.
let cueTimer = null;
$('struggling').onclick = () => {
  send({ t: 'struggling' });
  $('block').hidden = true;
  $('support').hidden = false;
  showQuote(pick(), 's-quote', 's-by');
  let inhale = true;
  $('cue').textContent = 'Breathe in';
  cueTimer = setInterval(() => {
    inhale = !inhale;
    $('cue').textContent = inhale ? 'Breathe in' : 'Breathe out';
  }, 5000);
  $('ok').focus();
};
$('another').onclick = () => showQuote(pick(), 's-quote', 's-by');
$('ok').onclick = () => {
  clearInterval(cueTimer);
  $('support').hidden = true;
  $('block').hidden = false;
  $('out').focus();
};
