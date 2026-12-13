// S17b: what makes the dashboard feel like a phone app: where each screen
// sits (tab, depth), which way a screen change slides, pull to refresh, the
// iOS edge swipe back, and the tab bar's icons. No framework.

// Tabs of the bottom bar, in order. `match` says which screens belong to it.
export const TABS = [
  { id: 'people', hash: '#/', label: 'People' },
  { id: 'add', hash: '#/pair', label: 'Add' },
  { id: 'account', hash: '#/account', label: 'Account' },
];

// Screens with no tab bar: first-run steps that must be finished first.
const NO_TABS = new Set(['role', 'recovery-code', 'signin', 'signup', 'forgot', 'recover']);

// { path, tab, depth, tabs } for a location hash. Depth 0 = a tab's own
// screen; deeper screens get a back button and slide in from the right.
export function routeInfo(hash) {
  const raw = String(hash ?? '').replace(/^#/, '').replace(/^\//, '');
  const [path = '', id] = raw.split('/');
  if (path === 'p' && id) return { path, tab: 'people', depth: 1, tabs: true };
  if (path === 'd' && id) return { path, tab: 'people', depth: 2, tabs: true };
  if (path === 'invite') return { path, tab: 'people', depth: 1, tabs: true };
  if (path === 'pair') return { path, tab: 'add', depth: 0, tabs: true };
  if (path === 'account') return { path, tab: 'account', depth: 0, tabs: true };
  if (path === 'lock-setup') return { path, tab: 'account', depth: 1, tabs: true };
  if (NO_TABS.has(path)) return { path, tab: null, depth: 0, tabs: false };
  return { path: '', tab: 'people', depth: 0, tabs: true };
}

// 'forward' | 'back' | 'tab' for a move from one hash to another. `stack`
// is the hashes visited this session (newest last, `to` not yet added).
export function navDirection(stack, from, to) {
  if (!from) return 'tab';
  const a = routeInfo(from);
  const b = routeInfo(to);
  if (stack.length >= 2 && stack[stack.length - 2] === to && b.depth <= a.depth) return 'back';
  if (a.tab !== b.tab && b.depth === 0) return 'tab';
  if (b.depth < a.depth) return 'back';
  if (b.depth > a.depth) return 'forward';
  return 'tab';
}

// Keeps the visit stack in step with a move (a back move pops).
export function pushVisit(stack, to, dir) {
  if (dir === 'back' && stack[stack.length - 2] === to) stack.pop();
  else if (stack[stack.length - 1] !== to) stack.push(to);
  if (stack.length > 50) stack.splice(0, stack.length - 50);
  return stack;
}

// Pull distance after rubber-band resistance (px).
export const pullDistance = (dy) => (dy <= 0 ? 0 : Math.min(110, dy * 0.45));
export const PULL_TRIGGER = 62;

export const tick = () => { try { navigator.vibrate?.(8); } catch { /* not allowed */ } };

// True if the touch began inside something that scrolls on its own and
// isn't at its top (a verse list, the quote pack): that one scrolls instead.
function innerScrolled(el) {
  for (let n = el; n && n !== document.body; n = n.parentElement) {
    if (n.scrollTop > 0) return true;
  }
  return false;
}

const modalOpen = () => !!document.querySelector('.dialog-back, .scan');

// Pull down at the top of a screen to reload it. `enabled()` says whether
// the current screen has it; `onRefresh()` returns a promise.
export function pullToRefresh({ enabled, onRefresh }) {
  const ind = document.createElement('div');
  ind.className = 'ptr';
  ind.setAttribute('aria-hidden', 'true');
  ind.innerHTML = '<span class="ptr-dot"></span>';
  document.body.append(ind);
  let y0 = null;
  let x0 = 0;
  let d = 0;
  let busyNow = false;
  const show = (px, anim) => {
    ind.style.transition = anim ? 'transform .3s var(--ease), opacity .3s' : 'none';
    ind.style.transform = `translate(-50%, ${px - 56}px) rotate(${px * 3}deg)`;
    ind.style.opacity = px > 4 ? String(Math.min(1, px / PULL_TRIGGER)) : '0';
    ind.classList.toggle('ready', px >= PULL_TRIGGER);
  };
  document.addEventListener('touchstart', (e) => {
    y0 = null;
    if (busyNow || e.touches.length !== 1 || window.scrollY > 0 || !enabled() || modalOpen()) return;
    if (innerScrolled(e.target)) return;
    if (e.target.closest?.('input, textarea, select, .pin-pad')) return;
    y0 = e.touches[0].clientY;
    x0 = e.touches[0].clientX;
    d = 0;
  }, { passive: true });
  document.addEventListener('touchmove', (e) => {
    if (y0 === null) return;
    const dy = e.touches[0].clientY - y0;
    const dx = Math.abs(e.touches[0].clientX - x0);
    if (dy <= 0 || window.scrollY > 0 || (d === 0 && dx > dy)) { if (d === 0) y0 = null; else { d = 0; show(0, true); } return; }
    e.preventDefault(); // our pull, not the page bounce or Chrome's reload
    d = pullDistance(dy);
    show(d, false);
  }, { passive: false });
  const end = async () => {
    if (y0 === null) return;
    y0 = null;
    if (d < PULL_TRIGGER) { show(0, true); d = 0; return; }
    busyNow = true;
    tick();
    show(PULL_TRIGGER, true);
    ind.classList.add('spin');
    const t0 = Date.now();
    try { await onRefresh(); } catch { /* the screen shows its own error */ }
    await new Promise((r) => setTimeout(r, Math.max(0, 450 - (Date.now() - t0))));
    ind.classList.remove('spin');
    show(0, true);
    d = 0;
    busyNow = false;
  };
  document.addEventListener('touchend', end);
  document.addEventListener('touchcancel', end);
}

// iOS home-screen apps have no swipe back: drag from the left edge to go
// back a screen. `view()` is the element that follows the finger.
export function edgeSwipeBack({ enabled, view, onBack }) {
  let x0 = null;
  let y0 = 0;
  let dx = 0;
  let el = null;
  document.addEventListener('touchstart', (e) => {
    x0 = null;
    if (e.touches.length !== 1 || e.touches[0].clientX > 22 || !enabled() || modalOpen()) return;
    x0 = e.touches[0].clientX;
    y0 = e.touches[0].clientY;
    dx = 0;
    el = view();
  }, { passive: true });
  document.addEventListener('touchmove', (e) => {
    if (x0 === null || !el) return;
    const mx = e.touches[0].clientX - x0;
    const my = Math.abs(e.touches[0].clientY - y0);
    if (dx === 0 && my > Math.abs(mx)) { x0 = null; return; }
    if (mx <= 0) return;
    e.preventDefault();
    dx = mx;
    el.style.transition = 'none';
    el.style.transform = `translateX(${dx}px)`;
    el.style.opacity = String(1 - Math.min(0.5, dx / 800));
  }, { passive: false });
  const end = () => {
    if (x0 === null || !el) return;
    x0 = null;
    const go = dx > Math.min(110, window.innerWidth * 0.3);
    el.style.transition = 'transform .25s var(--ease), opacity .25s';
    el.style.transform = go ? `translateX(${window.innerWidth}px)` : '';
    el.style.opacity = go ? '0' : '';
    el = null;
    if (go) { tick(); setTimeout(onBack, 160); } // the next screen replaces this one
  };
  document.addEventListener('touchend', end);
  document.addEventListener('touchcancel', end);
}

export const standalone = () => matchMedia('(display-mode: standalone)').matches || navigator.standalone === true;

// Tab bar icons (24×24, stroke), filled in red when the tab is current.
const SVG = (d) => `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${d}</svg>`;
export const ICONS = {
  people: SVG('<circle cx="9" cy="8" r="3.5"/><path d="M2.5 20c.6-3.6 3.2-5.5 6.5-5.5s5.9 1.9 6.5 5.5"/><path d="M16 4.8a3.3 3.3 0 0 1 0 6.4M18.5 14.8c1.7.8 2.7 2.5 3 5.2"/>'),
  add: SVG('<circle cx="12" cy="12" r="9.5"/><path d="M12 7.5v9M7.5 12h9"/>'),
  account: SVG('<circle cx="12" cy="8.5" r="4"/><path d="M4 21c.8-4.3 4-6.5 8-6.5s7.2 2.2 8 6.5"/>'),
  back: SVG('<path d="M15 5l-7 7 7 7"/>'),
};
