// The World English Bible pack (S15): data/bible/web.pack.
//
//   node tools/bible-pack.mjs <engwebp_vpl.txt>   build the pack from eBible.org's
//                                                 verse-per-line file (engwebp_vpl.zip)
//   node tools/bible-pack.mjs --check             check data/verses/index.json against it
//
// The WEB is public domain ("World English Bible" is a trademark of eBible.org:
// the text is used unchanged, so it keeps the name).
//
// Format (read by blockit-core `bible.rs` and apps/partner-web/build.mjs):
//   "BLKWEB1\n" | u32 LE header length | header JSON | chunks
//   header = {"t":"WEB","books":[[code, name, [[offset, length, verses], ...per chapter]], ...]}
//   offset is from the first byte after the header. A chunk is one chapter,
//   raw DEFLATE of its verses joined by "\n" (verse n = line n-1; a verse the
//   WEB leaves out is an empty line). So the PC reads and inflates only the
//   chapter it needs.

import { readFileSync, writeFileSync } from 'node:fs';
import { deflateRawSync, inflateRawSync } from 'node:zlib';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
export const PACK_PATH = join(ROOT, 'data', 'bible', 'web.pack');
const MAGIC = Buffer.from('BLKWEB1\n');
/** Longest verse text the block card takes (quotes: 200). */
export const VERSE_MAX = 240;

// USFM code + name, in order (same 66 books as the bible_books table).
export const BOOKS = [
  ['GEN', 'Genesis'], ['EXO', 'Exodus'], ['LEV', 'Leviticus'], ['NUM', 'Numbers'], ['DEU', 'Deuteronomy'],
  ['JOS', 'Joshua'], ['JDG', 'Judges'], ['RUT', 'Ruth'], ['1SA', '1 Samuel'], ['2SA', '2 Samuel'],
  ['1KI', '1 Kings'], ['2KI', '2 Kings'], ['1CH', '1 Chronicles'], ['2CH', '2 Chronicles'], ['EZR', 'Ezra'],
  ['NEH', 'Nehemiah'], ['EST', 'Esther'], ['JOB', 'Job'], ['PSA', 'Psalms'], ['PRO', 'Proverbs'],
  ['ECC', 'Ecclesiastes'], ['SNG', 'Song of Solomon'], ['ISA', 'Isaiah'], ['JER', 'Jeremiah'],
  ['LAM', 'Lamentations'], ['EZK', 'Ezekiel'], ['DAN', 'Daniel'], ['HOS', 'Hosea'], ['JOL', 'Joel'],
  ['AMO', 'Amos'], ['OBA', 'Obadiah'], ['JON', 'Jonah'], ['MIC', 'Micah'], ['NAM', 'Nahum'],
  ['HAB', 'Habakkuk'], ['ZEP', 'Zephaniah'], ['HAG', 'Haggai'], ['ZEC', 'Zechariah'], ['MAL', 'Malachi'],
  ['MAT', 'Matthew'], ['MRK', 'Mark'], ['LUK', 'Luke'], ['JHN', 'John'], ['ACT', 'Acts'], ['ROM', 'Romans'],
  ['1CO', '1 Corinthians'], ['2CO', '2 Corinthians'], ['GAL', 'Galatians'], ['EPH', 'Ephesians'],
  ['PHP', 'Philippians'], ['COL', 'Colossians'], ['1TH', '1 Thessalonians'], ['2TH', '2 Thessalonians'],
  ['1TI', '1 Timothy'], ['2TI', '2 Timothy'], ['TIT', 'Titus'], ['PHM', 'Philemon'], ['HEB', 'Hebrews'],
  ['JAS', 'James'], ['1PE', '1 Peter'], ['2PE', '2 Peter'], ['1JN', '1 John'], ['2JN', '2 John'],
  ['3JN', '3 John'], ['JUD', 'Jude'], ['REV', 'Revelation'],
];

/** Parse a pack: { books: [{ code, name, chapters: [[off, len, verses]] }], chapter(code, n) -> [verse text] }. */
export function readPack(buf = readFileSync(PACK_PATH)) {
  if (!buf.subarray(0, 8).equals(MAGIC)) throw new Error('not a block it. Bible pack');
  const hlen = buf.readUInt32LE(8);
  const header = JSON.parse(buf.subarray(12, 12 + hlen).toString('utf8'));
  const base = 12 + hlen;
  const books = header.books.map(([code, name, chapters]) => ({ code, name, chapters }));
  const byCode = new Map(books.map((b) => [b.code, b]));
  return {
    translation: header.t,
    books,
    chapter(code, n) {
      const b = byCode.get(code);
      const c = b?.chapters[n - 1];
      if (!c) return null;
      const [off, len] = c;
      return inflateRawSync(buf.subarray(base + off, base + off + len)).toString('utf8').split('\n');
    },
  };
}

/** Verse text for a reference (a range joined with spaces), or null. */
export function verseText(pack, book, chapter, start, end) {
  const ch = pack.chapter(book, chapter);
  if (!ch) return null;
  const parts = [];
  for (let v = start; v <= (end ?? start); v++) {
    const t = ch[v - 1];
    if (!t) return null;
    parts.push(t);
  }
  return parts.join(' ');
}

function build(vplPath) {
  const lines = readFileSync(vplPath, 'utf8').split(/\r?\n/).filter(Boolean);
  // eBible's codes differ from USFM for some books (SOL, EZE, JOE, NAH, MAR,
  // JOH, PHI, JAM, 1JO...): map by order of first appearance.
  const order = [];
  const text = new Map(); // srcCode -> Map(chapter -> Map(verse -> text))
  for (const line of lines) {
    const m = /^(\S+) (\d+):(\d+) ?(.*)$/.exec(line);
    if (!m) throw new Error(`bad line: ${line.slice(0, 40)}`);
    const [, code, ch, v, t] = m;
    if (!text.has(code)) { order.push(code); text.set(code, new Map()); }
    const chs = text.get(code);
    if (!chs.has(+ch)) chs.set(+ch, new Map());
    chs.get(+ch).set(+v, t.trim().replace(/\s+/g, ' '));
  }
  if (order.length !== 66) throw new Error(`expected 66 books, got ${order.length}`);
  const chunks = [];
  let off = 0;
  const books = order.map((src, i) => {
    const [code, name] = BOOKS[i];
    const chs = text.get(src);
    const n = Math.max(...chs.keys());
    const chapters = [];
    for (let c = 1; c <= n; c++) {
      const vs = chs.get(c) ?? new Map();
      const last = vs.size ? Math.max(...vs.keys()) : 0;
      const arr = [];
      for (let v = 1; v <= last; v++) arr.push(vs.get(v) ?? '');
      const z = deflateRawSync(Buffer.from(arr.join('\n'), 'utf8'), { level: 9 });
      chapters.push([off, z.length, last]);
      chunks.push(z);
      off += z.length;
    }
    return [code, name, chapters];
  });
  const header = Buffer.from(JSON.stringify({ t: 'WEB', books }), 'utf8');
  const len = Buffer.alloc(4);
  len.writeUInt32LE(header.length);
  const out = Buffer.concat([MAGIC, len, header, ...chunks]);
  writeFileSync(PACK_PATH, out);
  console.log(`wrote ${PACK_PATH}: ${(out.length / 1024).toFixed(0)} KB, header ${(header.length / 1024).toFixed(1)} KB, ${chunks.length} chapters`);
}

/** Every Suggested entry must be in the pack; report the long ones. */
export function check() {
  const pack = readPack();
  const index = JSON.parse(readFileSync(join(ROOT, 'data', 'verses', 'index.json'), 'utf8'));
  const seen = new Set();
  let bad = 0;
  let long = 0;
  for (const [book, ch, start, end, topics] of index.verses) {
    const key = `${book} ${ch}:${start}-${end ?? ''}`;
    if (seen.has(key)) { console.log(`duplicate ${key}`); bad++; }
    seen.add(key);
    const t = verseText(pack, book, ch, start, end);
    if (!t) { console.log(`missing ${key}`); bad++; continue; }
    if (end != null && (end <= start || end > start + 5)) { console.log(`bad range ${key}`); bad++; }
    if (!topics?.length) { console.log(`no topic ${key}`); bad++; }
    if (t.length > VERSE_MAX) { console.log(`too long for the card (${t.length}) ${key}`); long++; }
  }
  console.log(`${index.verses.length} suggested verses, ${bad} problems, ${long} too long`);
  return bad === 0 && long === 0;
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  const arg = process.argv[2];
  if (arg === '--check') process.exit(check() ? 0 : 1);
  else if (arg) build(arg);
  else console.log('usage: node tools/bible-pack.mjs <engwebp_vpl.txt> | --check');
}
