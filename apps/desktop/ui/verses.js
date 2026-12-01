// block it. app: the Bible verse picker (S15). A clean list in our theme:
// a search field, "Suggested" topics and the books as pill buttons, results
// as rows (reference, the verse, a pill Add / Added), and the picked verses
// as their own list with Remove. No dropdowns, no free text: only
// references from the World English Bible pack next to the app.
"use strict";

const VERSE_MAX = 240; // longest verse text the block card takes

const bible = {
  books: null,     // [{ code, name, verses: [n per chapter] }]
  suggested: null, // [{ book, chapter, start, end, topics, reference, text }]
  chapters: new Map(),
  async load() {
    const t = window.__TAURI__;
    if (!t) throw new Error("Open this in the block it. app.");
    if (!this.books) this.books = await t.core.invoke("bible_books");
    if (!this.suggested) this.suggested = await t.core.invoke("suggested_verses");
  },
  async chapter(book, ch) {
    const k = `${book} ${ch}`;
    if (!this.chapters.has(k)) {
      this.chapters.set(k, await window.__TAURI__.core.invoke("bible_chapter", { book, chapter: ch }));
      if (this.chapters.size > 40) this.chapters.delete(this.chapters.keys().next().value);
    }
    return this.chapters.get(k);
  },
  name(code) { return (this.books || []).find((b) => b.code === code)?.name || code; },
};

const verseKey = (v) => `${v.book} ${v.chapter}:${v.start}${v.end ? "-" + v.end : ""}`;
const verseRef = (v) => `${bible.name(v.book)} ${v.chapter}:${v.start}${v.end ? "–" + v.end : ""}`;

/** "1 cor 10:13", "Psalm 46", "jn 3:16-17" -> { book, chapter?, start?, end? } or null. */
function parseReference(q, books) {
  const m = /^\s*([1-3]?\s*[a-z][a-z .]*?)\.?\s*(\d+)?(?:\s*[:.]\s*(\d+)(?:\s*[-–]\s*(\d+))?)?\s*$/i.exec(q || "");
  if (!m) return null;
  const want = m[1].toLowerCase().replace(/[\s.]+/g, "");
  if (want.length < 2) return null;
  const norm = (s) => s.toLowerCase().replace(/[\s.]+/g, "");
  const book = books.find((b) => norm(b.code) === want)
    || books.find((b) => norm(b.name) === want)
    || books.find((b) => norm(b.name).startsWith(want))
    || (want === "songofsongs" ? books.find((b) => b.code === "SNG") : null);
  if (!book) return null;
  const n = (x) => (x ? Number(x) : null);
  return { book: book.code, chapter: n(m[2]), start: n(m[3]), end: n(m[4]) };
}

/**
 * The picker. opts: { picked(): [refs], add(ref), remove(ref) }.
 * Returns an element; it loads the pack itself.
 */
function versePicker(opts) {
  const root = h("div", { class: "vpick" });
  const search = h("input", { type: "text", placeholder: "Search, like Psalm 46 or 1 Corinthians 10:13, or a topic", spellcheck: "false", "aria-label": "Search verses" });
  const tabs = h("div", { class: "pills", role: "tablist" });
  const sub = h("div", { class: "pills sub" });
  const list = h("div", { class: "vlist", "aria-live": "polite" });
  const mine = h("div", { class: "vlist mine" });
  let tab = "suggested";
  let topic = null;
  let book = null;
  let chapter = null;

  const isPicked = (v) => opts.picked().some((p) => verseKey(p) === verseKey(v));

  function row(v, text, { removable } = {}) {
    const long = text && [...text].length > VERSE_MAX;
    const picked = isPicked(v);
    let btn;
    if (removable) {
      btn = h("button", { class: "btn small ghost", type: "button", onclick: () => { opts.remove(v); paint(); } }, "Remove");
    } else if (long) {
      btn = h("span", { class: "tag" }, "Too long for the card");
    } else {
      btn = h("button", {
        class: "btn small " + (picked ? "ink" : "ghost"), type: "button", "aria-pressed": String(picked),
        onclick: () => { if (isPicked(v)) opts.remove(v); else opts.add({ book: v.book, chapter: v.chapter, start: v.start, end: v.end || null }); paint(); },
      }, picked ? "Added" : "Add");
    }
    return h("div", { class: "vrow" + (long ? " long" : "") },
      h("div", { class: "vtext" }, h("strong", {}, verseRef(v)), h("p", {}, text || "")),
      btn);
  }

  function pill(label, on, click) {
    return h("button", { type: "button", class: "pill", "aria-pressed": String(!!on), onclick: click }, label);
  }

  async function showRows(rows) {
    list.replaceChildren(...(rows.length ? rows : [h("p", { class: "empty" }, "Nothing found.")]));
  }

  async function paintList() {
    const q = search.value.trim();
    if (q) {
      const ref = parseReference(q, bible.books);
      if (ref && ref.chapter) {
        const b = bible.books.find((x) => x.code === ref.book);
        if (ref.chapter < 1 || ref.chapter > b.verses.length) return showRows([]);
        const ch = await bible.chapter(ref.book, ref.chapter);
        if (ref.start) {
          const end = ref.end && ref.end > ref.start ? Math.min(ref.end, ref.start + 5) : null;
          const parts = ch.slice(ref.start - 1, (end || ref.start));
          if (!parts.length || parts.some((t) => !t)) return showRows([]);
          const v = { book: ref.book, chapter: ref.chapter, start: ref.start, end };
          return showRows([row(v, parts.join(" "))]);
        }
        return showRows(ch.map((t, i) => (t ? row({ book: ref.book, chapter: ref.chapter, start: i + 1, end: null }, t) : null)).filter(Boolean));
      }
      const s = q.toLowerCase();
      const hits = bible.suggested.filter((v) => v.reference.toLowerCase().includes(s) || v.topics.some((t) => t.includes(s)) || v.text.toLowerCase().includes(s));
      return showRows(hits.map((v) => row(v, v.text)));
    }
    if (tab === "suggested") {
      const vs = topic ? bible.suggested.filter((v) => v.topics.includes(topic)) : bible.suggested;
      return showRows(vs.map((v) => row(v, v.text)));
    }
    if (!book) return showRows([h("p", { class: "empty" }, "Pick a book.")]);
    if (!chapter) return showRows([h("p", { class: "empty" }, "Pick a chapter.")]);
    const ch = await bible.chapter(book, chapter);
    return showRows(ch.map((t, i) => (t ? row({ book, chapter, start: i + 1, end: null }, t) : null)).filter(Boolean));
  }

  function paintPills() {
    tabs.replaceChildren(
      pill("Suggested", tab === "suggested", () => { tab = "suggested"; search.value = ""; paint(); }),
      pill("Browse the Bible", tab === "browse", () => { tab = "browse"; search.value = ""; paint(); }));
    if (search.value.trim()) return sub.replaceChildren();
    if (tab === "suggested") {
      const topics = [...new Set(bible.suggested.flatMap((v) => v.topics))].sort();
      sub.replaceChildren(pill("All", !topic, () => { topic = null; paint(); }),
        ...topics.map((t) => pill(t[0].toUpperCase() + t.slice(1), topic === t, () => { topic = t; paint(); })));
    } else if (!book) {
      sub.replaceChildren(...bible.books.map((b) => pill(b.name, false, () => { book = b.code; chapter = null; paint(); })));
    } else {
      const b = bible.books.find((x) => x.code === book);
      sub.replaceChildren(
        pill("← Books", false, () => { book = null; chapter = null; paint(); }),
        h("strong", { class: "pill-label" }, b.name),
        ...b.verses.map((_, i) => pill(String(i + 1), chapter === i + 1, () => { chapter = i + 1; paint(); })));
    }
  }

  async function paintMine() {
    const p = opts.picked();
    if (!p.length) return mine.replaceChildren(h("p", { class: "empty" }, "No verses picked yet. Suggested ones show anyway while verses are on."));
    const rows = [];
    for (const v of p) {
      let t = "";
      try { t = await window.__TAURI__.core.invoke("verse_text", { book: v.book, chapter: v.chapter, start: v.start, end: v.end || null }) || ""; } catch { /* shown without text */ }
      rows.push(row(v, t, { removable: true }));
    }
    mine.replaceChildren(...rows);
  }

  let painting = 0;
  async function paint() {
    const n = ++painting;
    paintPills();
    await paintList();
    if (n === painting) await paintMine();
  }

  let timer = 0;
  search.addEventListener("input", () => { clearTimeout(timer); timer = setTimeout(paint, 180); });

  root.append(h("p", { class: "muted" }, "Loading the verses…"));
  bible.load().then(() => {
    root.replaceChildren(
      h("h4", {}, "Your verses"), mine,
      h("h4", {}, "Add verses"), search, tabs, sub, list);
    paint();
  }).catch((e) => root.replaceChildren(h("p", { class: "error" }, String(e.message || e))));
  return root;
}
