// block it. content script: reads the text in view (it goes to the
// extension's own service worker, never anywhere else), covers single words
// with a box (word blur, as the PC's S16b boxes), lays the block card over
// the page, and says when the screen changed so the worker can take a look.
(() => {
  if (window.__blockit) return;
  window.__blockit = true;

  const MAX_CHARS = 20000;
  const TEXT_DEBOUNCE_MS = 700;
  const SCROLL_SETTLE_MS = 300;
  const VIDEO_TICK_MS = 2000;
  const SKIP = new Set(['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE', 'TEXTAREA', 'INPUT', 'SELECT', 'OPTION', 'SVG', 'CODE']);
  const BOX = 'data-blockit-box';

  let covered = null;
  let words = [];
  let textTimer = null;
  let rescanTimer = null;
  let lastText = '';

  const send = (m) => chrome.runtime.sendMessage(m).catch(() => null);
  const visible = () => document.visibilityState === 'visible';

  // ------------------------------------------------------------- text read

  function inView(el, vh, vw, rects) {
    let r = rects.get(el);
    if (r === undefined) {
      const b = el.getBoundingClientRect();
      r = b.width > 0 && b.height > 0 && b.bottom > 0 && b.top < vh && b.right > 0 && b.left < vw;
      rects.set(el, r);
    }
    return r;
  }

  /** Text nodes on screen, in page order. */
  function viewNodes() {
    const out = [];
    if (!document.body) return out;
    const vh = innerHeight;
    const vw = innerWidth;
    const rects = new Map();
    const w = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT, {
      acceptNode(n) {
        const p = n.parentElement;
        if (!p || SKIP.has(p.tagName) || !n.nodeValue.trim()) return NodeFilter.FILTER_REJECT;
        return inView(p, vh, vw, rects) ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_REJECT;
      },
    });
    for (let n = w.nextNode(); n && out.length < 5000; n = w.nextNode()) out.push(n);
    return out;
  }

  async function readText() {
    textTimer = null;
    if (covered || !visible()) return;
    const nodes = viewNodes();
    let text = '';
    for (const n of nodes) {
      text += n.nodeValue + ' ';
      if (text.length > MAX_CHARS) break;
    }
    text = text.replace(/\s+/g, ' ').trim();
    if (text === lastText) return;
    lastText = text;
    const r = await send({ t: 'text', text: (document.title + ' ' + text).slice(0, MAX_CHARS) });
    if (!r) return;
    if (r.decision === 'blur') {
      words = r.words;
      boxWords(nodes);
    } else {
      words = [];
    }
    clearTimeout(rescanTimer);
    if (r.rescan) rescanTimer = setTimeout(() => queueText(), r.rescan);
  }

  function queueText(wait = TEXT_DEBOUNCE_MS) {
    if (!textTimer) textTimer = setTimeout(readText, wait);
  }

  // ------------------------------------------------------------- word boxes

  function escapeRe(s) {
    return s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  }

  /** Wrap each flagged word (whole word, any case) in an ink box. */
  function boxWords(nodes) {
    if (!words.length) return;
    const re = new RegExp('(^|[^\\p{L}\\p{N}])(' + words.map(escapeRe).join('|') + ')(?=$|[^\\p{L}\\p{N}])', 'giu');
    for (const n of nodes) {
      if (!n.isConnected || n.parentElement?.hasAttribute(BOX) || !re.test(n.nodeValue)) continue;
      re.lastIndex = 0;
      const frag = document.createDocumentFragment();
      const s = n.nodeValue;
      let at = 0;
      for (const m of s.matchAll(re)) {
        const start = m.index + m[1].length;
        frag.append(s.slice(at, start));
        const box = document.createElement('span');
        box.setAttribute(BOX, '');
        box.textContent = m[2];
        box.style.cssText =
          'background:#0b0b0b!important;color:transparent!important;border-radius:6px!important;' +
          'text-shadow:none!important;user-select:none!important;-webkit-text-fill-color:transparent!important;';
        frag.append(box);
        at = start + m[2].length;
      }
      frag.append(s.slice(at));
      n.replaceWith(frag);
    }
  }

  // ------------------------------------------------------------------ card

  function cover(q) {
    if (covered?.isConnected) return;
    const f = document.createElement('iframe');
    f.src = chrome.runtime.getURL('card.html') + '?' + q;
    f.setAttribute('allow', '');
    f.style.cssText =
      'position:fixed!important;inset:0!important;width:100vw!important;height:100vh!important;' +
      'border:0!important;margin:0!important;padding:0!important;z-index:2147483647!important;' +
      'background:#fff!important;display:block!important;visibility:visible!important;opacity:1!important;';
    covered = f;
    (document.body ?? document.documentElement).append(f);
    document.documentElement.style.setProperty('overflow', 'hidden', 'important');
    for (const m of document.querySelectorAll('video, audio')) m.pause();
  }

  function uncover() {
    const f = covered;
    covered = null;
    f?.remove();
    document.documentElement.style.removeProperty('overflow');
    lastText = '';
  }

  // The page must not take the card down (or hide it) while it is up.
  new MutationObserver((list) => {
    if (covered && !covered.isConnected) {
      const q = covered.src.split('?')[1];
      covered = null;
      cover(q);
    }
    if (covered) {
      for (const m of document.querySelectorAll('video, audio')) if (!m.paused) m.pause();
      return;
    }
    // New pictures or video on the page: let the worker look again.
    for (const r of list) {
      for (const n of r.addedNodes) {
        if (n.nodeType === 1 && (n.matches?.('img,video,canvas,picture') || n.querySelector?.('img,video,canvas,picture'))) {
          changed();
          break;
        }
      }
    }
    queueText();
  }).observe(document.documentElement, { childList: true, subtree: true, characterData: true });

  chrome.runtime.onMessage.addListener((m) => {
    if (m?.t === 'cover') cover(m.q);
    else if (m?.t === 'uncover') uncover();
    // A partner's timed pass ran out: look again.
    else if (m?.t === 'recheck') {
      queueText(0);
      changed(true);
    }
  });

  // --------------------------------------------------------------- changes

  let changeTimer = null;
  function changed(full = false) {
    if (covered || !visible()) return;
    clearTimeout(changeTimer);
    changeTimer = setTimeout(() => send({ t: 'changed', full }), SCROLL_SETTLE_MS);
  }

  addEventListener('scroll', () => {
    changed();
    queueText(SCROLL_SETTLE_MS + 200);
  }, { passive: true, capture: true });
  addEventListener('resize', () => changed(true), { passive: true });
  // Pictures that finish loading (load does not bubble: capture it).
  document.addEventListener('load', (e) => {
    if (e.target?.tagName === 'IMG') changed();
  }, true);
  document.addEventListener('visibilitychange', () => {
    if (visible()) {
      queueText(100);
      changed(true);
    }
  });

  // A playing video changes all the time: look every 2 s while one plays.
  let videoTimer = null;
  function videoTick() {
    const playing = [...document.querySelectorAll('video')].some((v) => !v.paused && !v.ended && v.readyState > 2);
    if (playing && !covered) {
      changed();
      videoTimer = setTimeout(videoTick, VIDEO_TICK_MS);
    } else {
      videoTimer = null;
    }
  }
  document.addEventListener('play', () => {
    if (!videoTimer) videoTimer = setTimeout(videoTick, VIDEO_TICK_MS);
  }, true);

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', () => queueText(50));
  else queueText(50);
  addEventListener('load', () => queueText(300));
})();
