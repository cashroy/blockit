// S15b: the built-in quote pack (crates/blockit-core/data/quotes.txt, the
// same lines the PC embeds). A person (or their parent/partner) can turn it
// off or hide single quotes; the server stores only the hidden keys.

/** FNV-1a 32 of the text's UTF-8 bytes, 8 lowercase hex (= blockit-core::quotes::key). */
export function packKey(text) {
  let h = 0x811c9dc5;
  for (const b of new TextEncoder().encode(text)) {
    h ^= b;
    h = Math.imul(h, 0x01000193) >>> 0;
  }
  return h.toString(16).padStart(8, '0');
}

/** `text|author` lines, like the PC's parser (empty author = our own line, ≤ 200 chars). */
export function parsePack(src) {
  return src.split(/\r?\n/)
    .filter((l) => l.trim() && !l.startsWith('#'))
    .map((l) => {
      const i = l.indexOf('|');
      return i < 0 ? null : { text: l.slice(0, i).trim(), author: l.slice(i + 1).trim() };
    })
    .filter((q) => q && q.text && [...q.text].length <= 200);
}

let cached = null;
/** [{ key, text, author }] from the site's /pack/quotes.json (kept offline by the worker). */
export async function loadPack() {
  if (!cached) {
    const r = await fetch('/pack/quotes.json');
    if (!r.ok) throw new Error(`Couldn't load the built-in quotes (${r.status}).`);
    cached = (await r.json()).map(([key, text, author]) => ({ key, text, author }));
  }
  return cached;
}

/** Search the pack by words of the quote or its author. */
export function searchPack(list, q) {
  const s = String(q ?? '').trim().toLowerCase();
  return s ? list.filter((x) => x.text.toLowerCase().includes(s) || x.author.toLowerCase().includes(s)) : list;
}
