// Bible verses (S15): the whole World English Bible is pickable, with the
// curated "Suggested" set (data/verses/index.json) first. The text comes
// from the site's /bible/ files (built from the same pack the PC uses; one
// book loaded at a time); the server stores the partner's pick as a
// reference only.

import INDEX from '../../../data/verses/index.json' with { type: 'json' };
import { h } from './ui.js';

// USFM code -> name (same 66 books as the bible_books table).
export const BOOKS = {
  GEN: 'Genesis', EXO: 'Exodus', LEV: 'Leviticus', NUM: 'Numbers', DEU: 'Deuteronomy', JOS: 'Joshua',
  JDG: 'Judges', RUT: 'Ruth', '1SA': '1 Samuel', '2SA': '2 Samuel', '1KI': '1 Kings', '2KI': '2 Kings',
  '1CH': '1 Chronicles', '2CH': '2 Chronicles', EZR: 'Ezra', NEH: 'Nehemiah', EST: 'Esther', JOB: 'Job',
  PSA: 'Psalms', PRO: 'Proverbs', ECC: 'Ecclesiastes', SNG: 'Song of Solomon', ISA: 'Isaiah',
  JER: 'Jeremiah', LAM: 'Lamentations', EZK: 'Ezekiel', DAN: 'Daniel', HOS: 'Hosea', JOL: 'Joel',
  AMO: 'Amos', OBA: 'Obadiah', JON: 'Jonah', MIC: 'Micah', NAM: 'Nahum', HAB: 'Habakkuk',
  ZEP: 'Zephaniah', HAG: 'Haggai', ZEC: 'Zechariah', MAL: 'Malachi', MAT: 'Matthew', MRK: 'Mark',
  LUK: 'Luke', JHN: 'John', ACT: 'Acts', ROM: 'Romans', '1CO': '1 Corinthians', '2CO': '2 Corinthians',
  GAL: 'Galatians', EPH: 'Ephesians', PHP: 'Philippians', COL: 'Colossians', '1TH': '1 Thessalonians',
  '2TH': '2 Thessalonians', '1TI': '1 Timothy', '2TI': '2 Timothy', TIT: 'Titus', PHM: 'Philemon',
  HEB: 'Hebrews', JAS: 'James', '1PE': '1 Peter', '2PE': '2 Peter', '1JN': '1 John', '2JN': '2 John',
  '3JN': '3 John', JUD: 'Jude', REV: 'Revelation',
};

/** Longest verse text the block card takes (the PC's limit too). */
export const VERSE_MAX = 240;

export const VERSES = INDEX.verses.map(([book, chapter, verse_start, verse_end, topics]) => ({
  book, chapter, verse_start, verse_end, topics,
}));

export const TOPICS = [...new Set(VERSES.flatMap((v) => v.topics))].sort();

export function formatRef(v) {
  const name = BOOKS[v.book] ?? v.book;
  return `${name} ${v.chapter}:${v.verse_start}${v.verse_end ? `–${v.verse_end}` : ''}`;
}

export const refKey = (v) => `${v.book} ${v.chapter}:${v.verse_start}-${v.verse_end ?? ''}`;

// Search the Suggested set by reference or topic ("psalm", "1 cor", "temptation").
export function searchVerses(q, list = VERSES) {
  const s = String(q ?? '').trim().toLowerCase().replace(/\s+/g, ' ');
  if (!s) return list;
  return list.filter((v) => {
    const ref = formatRef(v).toLowerCase();
    return ref.includes(s) || ref.replace(/s /, ' ').includes(s) || v.topics.some((t) => t.includes(s));
  });
}

const norm = (s) => s.toLowerCase().replace(/[\s.]+/g, '');

/** "1 cor 10:13", "Psalm 46", "jn 3:16-17" -> { book, chapter, verse_start, verse_end } or null. */
export function parseReference(q) {
  const m = /^\s*([1-3]?\s*[a-z][a-z .]*?)\.?\s*(\d+)?(?:\s*[:.]\s*(\d+)(?:\s*[-–]\s*(\d+))?)?\s*$/i.exec(q ?? '');
  if (!m) return null;
  const want = norm(m[1]);
  if (want.length < 2) return null;
  const books = Object.entries(BOOKS);
  const hit = books.find(([c]) => norm(c) === want)
    || books.find(([, n]) => norm(n) === want)
    || books.find(([, n]) => norm(n).startsWith(want))
    || (want === 'songofsongs' ? ['SNG'] : null);
  if (!hit) return null;
  const n = (x) => (x ? Number(x) : null);
  return { book: hit[0], chapter: n(m[2]), verse_start: n(m[3]), verse_end: n(m[4]) };
}

// ------------------------------------------------------------ text loading

const cache = { index: null, suggested: null, books: new Map() };

async function getJson(url) {
  const r = await fetch(url);
  if (!r.ok) throw new Error('Couldn\'t load the Bible text. Check your connection.');
  return r.json();
}

/** { t, max, books: [[code, name, [verses per chapter]]] } */
export async function bibleIndex() {
  cache.index ??= await getJson('/bible/index.json');
  return cache.index;
}

/** One book's chapters: [[verse text, ...], ...]. */
export async function bibleBook(code) {
  if (!cache.books.has(code)) {
    cache.books.set(code, await getJson(`/bible/${encodeURIComponent(code)}.json`));
    if (cache.books.size > 6) cache.books.delete(cache.books.keys().next().value);
  }
  return cache.books.get(code);
}

/** The Suggested set with text: [{ book, chapter, verse_start, verse_end, topics, text }]. */
export async function suggested() {
  cache.suggested ??= (await getJson('/bible/suggested.json'))
    .map(([book, chapter, verse_start, verse_end, topics, text]) => ({ book, chapter, verse_start, verse_end, topics, text }));
  return cache.suggested;
}

export async function textOf(v) {
  const ch = (await bibleBook(v.book))[v.chapter - 1];
  if (!ch) return null;
  const parts = ch.slice(v.verse_start - 1, v.verse_end ?? v.verse_start);
  return parts.length && parts.every(Boolean) ? parts.join(' ') : null;
}

// -------------------------------------------------------------- the picker

/**
 * The list-based picker (no dropdowns): search, Suggested topics and the
 * books as pill buttons, rows with a pill Add / Added button, and the picked
 * verses as their own list with Remove.
 * opts: { picked: [{ id, book, chapter, verse_start, verse_end }], add(v), remove(pick) }
 */
export function versePicker(opts) {
  const root = h('div', { class: 'vpick' }, h('p', { class: 'muted' }, 'Loading the verses…'));
  const search = h('input', { type: 'search', placeholder: 'Psalm 46, 1 Corinthians 10:13, or a topic', autocomplete: 'off', 'aria-label': 'Search verses' });
  const tabs = h('div', { class: 'pills', role: 'tablist' });
  const sub = h('div', { class: 'pills sub' });
  const list = h('div', { class: 'vlist' });
  const mine = h('div', { class: 'vlist mine' });
  let tab = 'suggested';
  let topic = null;
  let book = null;
  let chapter = null;
  let index;
  let sugg;

  const isPicked = (v) => opts.picked.some((p) => refKey(p) === refKey(v));
  const pill = (label, on, click) => h('button', { type: 'button', class: 'pill', 'aria-pressed': String(!!on), onclick: click }, label);

  function row(v, text, pick) {
    const long = text && [...text].length > VERSE_MAX;
    let btn;
    if (pick) {
      btn = h('button', { class: 'btn small', type: 'button', onclick: (e) => opts.remove(pick, e.currentTarget) }, 'Remove');
    } else if (long) {
      btn = h('span', { class: 'tag' }, 'Too long for the card');
    } else if (isPicked(v)) {
      btn = h('span', { class: 'btn small ink', 'aria-disabled': 'true' }, 'Added');
    } else {
      btn = h('button', { class: 'btn small', type: 'button', onclick: (e) => opts.add({ book: v.book, chapter: v.chapter, verse_start: v.verse_start, verse_end: v.verse_end ?? null }, e.currentTarget) }, 'Add');
    }
    return h('div', { class: `vrow${long ? ' long' : ''}` },
      h('div', { class: 'vtext' }, h('strong', {}, formatRef(v)), h('p', {}, text ?? '')), btn);
  }
  const show = (rows) => list.replaceChildren(...(rows.length ? rows : [h('p', { class: 'muted' }, 'Nothing found.')]));
  const chapterRows = (code, n, verses) => verses.map((t, i) => (t ? row({ book: code, chapter: n, verse_start: i + 1, verse_end: null }, t) : null)).filter(Boolean);

  async function paintList() {
    const q = search.value.trim();
    if (q) {
      const ref = parseReference(q);
      if (ref?.chapter) {
        const chs = await bibleBook(ref.book);
        const ch = chs[ref.chapter - 1];
        if (!ch) return show([]);
        if (ref.verse_start) {
          const end = ref.verse_end > ref.verse_start ? Math.min(ref.verse_end, ref.verse_start + 5) : null;
          const v = { book: ref.book, chapter: ref.chapter, verse_start: ref.verse_start, verse_end: end };
          const t = await textOf(v);
          return show(t ? [row(v, t)] : []);
        }
        return show(chapterRows(ref.book, ref.chapter, ch));
      }
      const s = q.toLowerCase();
      return show(sugg.filter((v) => formatRef(v).toLowerCase().includes(s) || v.topics.some((t) => t.includes(s)) || v.text.toLowerCase().includes(s))
        .map((v) => row(v, v.text)));
    }
    if (tab === 'suggested') return show((topic ? sugg.filter((v) => v.topics.includes(topic)) : sugg).map((v) => row(v, v.text)));
    if (!book) return show([h('p', { class: 'muted' }, 'Pick a book.')]);
    if (!chapter) return show([h('p', { class: 'muted' }, 'Pick a chapter.')]);
    return show(chapterRows(book, chapter, (await bibleBook(book))[chapter - 1] ?? []));
  }

  function paintPills() {
    tabs.replaceChildren(
      pill('Suggested', tab === 'suggested', () => { tab = 'suggested'; search.value = ''; paint(); }),
      pill('Browse the Bible', tab === 'browse', () => { tab = 'browse'; search.value = ''; paint(); }));
    if (search.value.trim()) return sub.replaceChildren();
    if (tab === 'suggested') {
      sub.replaceChildren(pill('All', !topic, () => { topic = null; paint(); }),
        ...TOPICS.map((t) => pill(t[0].toUpperCase() + t.slice(1), topic === t, () => { topic = t; paint(); })));
    } else if (!book) {
      sub.replaceChildren(...index.books.map(([code, name]) => pill(name, false, () => { book = code; chapter = null; paint(); })));
    } else {
      const b = index.books.find(([c]) => c === book);
      sub.replaceChildren(pill('← Books', false, () => { book = null; chapter = null; paint(); }),
        h('strong', { class: 'pill-label' }, b[1]),
        ...b[2].map((_, i) => pill(String(i + 1), chapter === i + 1, () => { chapter = i + 1; paint(); })));
    }
  }

  async function paintMine() {
    if (!opts.picked.length) return mine.replaceChildren(h('p', { class: 'muted' }, 'No verses picked yet.'));
    const rows = await Promise.all(opts.picked.map(async (p) => row(p, await textOf(p).catch(() => null), p)));
    mine.replaceChildren(...rows);
  }

  async function paint() {
    paintPills();
    try {
      await paintList();
    } catch (e) {
      list.replaceChildren(h('p', { class: 'note alert' }, String(e.message ?? e)));
    }
  }

  let timer;
  search.addEventListener('input', () => { clearTimeout(timer); timer = setTimeout(paint, 180); });
  Promise.all([bibleIndex(), suggested()]).then(([i, s]) => {
    index = i;
    sugg = s;
    root.replaceChildren(h('p', { class: 'label' }, 'Picked'), mine, h('p', { class: 'label' }, 'Add verses'), search, tabs, sub, list);
    paintMine();
    paint();
  }).catch((e) => root.replaceChildren(h('p', { class: 'note alert' }, String(e.message ?? e))));
  return root;
}
