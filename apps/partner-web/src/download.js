// /download page: the hero offers this device's download (Windows MSI,
// Chromebook zip, Mac pkg) or its setup steps (iPhone, Android); its card is
// marked "Your device" and its install steps open. Without JavaScript the
// hero offers Windows and every card and step list is still there.
// The release links and sizes live in download.html only (the cards); the
// hero copies them from the card, so a release updates one place.
import './track.js'; // visit + download counts (owner-only /stats)
import './star.js'; // star count + after-download note
import { redirectIfOldAddress } from './redirect.js';
import { PLATFORMS, LABELS, detectPlatform } from './platform.js';

redirectIfOldAddress();

const GLYPH = { windows: 'pc', mac: 'apple', chromebook: 'chromebook', iphone: 'phone', android: 'android' };

// Hero for platforms with nothing to download: [button, meta lines, note].
const SETUP = {
  iphone: ['Download for iPhone', ['Uses Screen Time', 'Dashboard runs on iPhone'],
    "Apple doesn't let apps see what other apps show, so block it. can't run on iPhone. Screen Time's filter, locked with a passcode, helps."],
  android: ['Download for Android', ['Uses Private DNS', 'Dashboard runs on Android'],
    'No Android app yet. A family DNS filter blocks adult sites in every app.'],
};

function setHero(p) {
  const btn = document.getElementById('hero-btn');
  const label = document.getElementById('hero-label');
  const glyph = document.getElementById('hero-glyph');
  const meta = document.getElementById('hero-meta');
  const note = document.getElementById('hero-note');
  const card = document.getElementById(`card-${p}`);
  if (!btn || !label || !meta || !note || !card) return;
  glyph?.setAttribute('href', `/glyphs.svg#${GLYPH[p]}`);
  glyph?.parentNode?.classList.toggle('brand', p === 'mac');
  if (p === 'windows') return; // the page's own markup
  const setup = SETUP[p];
  if (setup) {
    btn.href = `/download/${p}`;
    btn.removeAttribute('rel');
    label.textContent = setup[0];
    meta.replaceChildren(...setup[1].map((t) => Object.assign(document.createElement('li'), { textContent: t })));
    note.textContent = setup[2];
    return;
  }
  // Chromebook and Mac: copy the download and its spec line from the card.
  const dl = card.querySelector('.actions .btn.primary');
  const spec = card.querySelector('.spec');
  btn.href = dl.href;
  label.textContent = `Download for ${LABELS[p]}`;
  meta.replaceChildren(...spec.textContent.split('·').map((t) => Object.assign(document.createElement('li'), { textContent: t.trim() })));
  const b = (t) => Object.assign(document.createElement('b'), { textContent: t });
  const lead = p === 'mac'
    ? ["The installer isn't signed by Apple yet. If macOS stops it, open it from ", b('Privacy & Security'), ' with ', b('Open Anyway'), '. ']
    : ['Not in the Chrome Web Store yet: you load it with ', b('Load unpacked'), '. '];
  note.replaceChildren(...lead, Object.assign(document.createElement('a'), { href: `#${p}`, textContent: 'Install steps' }));
}

function openGuide(id, scroll) {
  const d = document.getElementById(id);
  if (!(d instanceof HTMLDetailsElement)) return;
  d.open = true;
  if (scroll) d.scrollIntoView({ block: 'start' });
}

const fromHash = location.hash.slice(1);
const here = PLATFORMS.includes(fromHash) ? fromHash : detectPlatform();
document.getElementById(`card-${here}`)?.classList.add('here');
setHero(here);
openGuide(here, PLATFORMS.includes(fromHash));
// "Install steps" links and the hero's setup buttons open their step list.
// (A click, not hashchange: the same link twice must open it again.)
document.addEventListener('click', (e) => {
  const a = e.target instanceof Element ? e.target.closest('a[href^="#"]') : null;
  if (a) openGuide(a.getAttribute('href').slice(1), false);
});
