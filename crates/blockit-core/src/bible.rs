//! The World English Bible pack (S15, public domain): `bible-web.pack`
//! next to the executables (dev builds: `data/bible/web.pack`), made by
//! `tools/bible-pack.mjs`.
//!
//! Only the header (book/chapter offsets, ~21 KB) is read on open; a verse
//! is read by seeking to its chapter's chunk and inflating just that chunk
//! (raw DEFLATE, a few KB). Nothing is opened until verses are turned on and
//! a card or the support screen needs one.
//!
//! Format: `"BLKWEB1\n"` | u32 LE header length | header JSON | chunks.
//! Header: `{"t":"WEB","books":[[code, name, [[offset, length, verses], ...]], ...]}`.

use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"BLKWEB1\n";
/// File name next to the executables.
pub const PACK_FILE: &str = "bible-web.pack";
/// Largest chapter chunk we accept (the biggest is a few KB).
const MAX_CHUNK: u32 = 256 * 1024;

/// USFM code, name, chapters: the 66 books (same as the server's
/// `bible_books`).
pub const BOOKS: [(&str, &str, u16); 66] = [
    ("GEN", "Genesis", 50), ("EXO", "Exodus", 40), ("LEV", "Leviticus", 27),
    ("NUM", "Numbers", 36), ("DEU", "Deuteronomy", 34), ("JOS", "Joshua", 24),
    ("JDG", "Judges", 21), ("RUT", "Ruth", 4), ("1SA", "1 Samuel", 31),
    ("2SA", "2 Samuel", 24), ("1KI", "1 Kings", 22), ("2KI", "2 Kings", 25),
    ("1CH", "1 Chronicles", 29), ("2CH", "2 Chronicles", 36), ("EZR", "Ezra", 10),
    ("NEH", "Nehemiah", 13), ("EST", "Esther", 10), ("JOB", "Job", 42),
    ("PSA", "Psalms", 150), ("PRO", "Proverbs", 31), ("ECC", "Ecclesiastes", 12),
    ("SNG", "Song of Solomon", 8), ("ISA", "Isaiah", 66), ("JER", "Jeremiah", 52),
    ("LAM", "Lamentations", 5), ("EZK", "Ezekiel", 48), ("DAN", "Daniel", 12),
    ("HOS", "Hosea", 14), ("JOL", "Joel", 3), ("AMO", "Amos", 9),
    ("OBA", "Obadiah", 1), ("JON", "Jonah", 4), ("MIC", "Micah", 7),
    ("NAM", "Nahum", 3), ("HAB", "Habakkuk", 3), ("ZEP", "Zephaniah", 3),
    ("HAG", "Haggai", 2), ("ZEC", "Zechariah", 14), ("MAL", "Malachi", 4),
    ("MAT", "Matthew", 28), ("MRK", "Mark", 16), ("LUK", "Luke", 24),
    ("JHN", "John", 21), ("ACT", "Acts", 28), ("ROM", "Romans", 16),
    ("1CO", "1 Corinthians", 16), ("2CO", "2 Corinthians", 13), ("GAL", "Galatians", 6),
    ("EPH", "Ephesians", 6), ("PHP", "Philippians", 4), ("COL", "Colossians", 4),
    ("1TH", "1 Thessalonians", 5), ("2TH", "2 Thessalonians", 3), ("1TI", "1 Timothy", 6),
    ("2TI", "2 Timothy", 4), ("TIT", "Titus", 3), ("PHM", "Philemon", 1),
    ("HEB", "Hebrews", 13), ("JAS", "James", 5), ("1PE", "1 Peter", 5),
    ("2PE", "2 Peter", 3), ("1JN", "1 John", 5), ("2JN", "2 John", 1),
    ("3JN", "3 John", 1), ("JUD", "Jude", 1), ("REV", "Revelation", 22),
];

/// Number of chapters in a book (`None` = not a book code).
pub fn chapters(code: &str) -> Option<u16> {
    BOOKS.iter().find(|b| b.0 == code).map(|b| b.2)
}

pub fn book_name(code: &str) -> Option<&'static str> {
    BOOKS.iter().find(|b| b.0 == code).map(|b| b.1)
}

/// "1 Corinthians 10:13", "Psalms 46:1–3" (a range with an en dash).
pub fn reference(code: &str, chapter: u16, start: u16, end: Option<u16>) -> String {
    let name = book_name(code).unwrap_or(code);
    match end {
        Some(e) => format!("{name} {chapter}:{start}\u{2013}{e}"),
        None => format!("{name} {chapter}:{start}"),
    }
}

/// One entry of the curated "Suggested" set (`data/verses/index.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Suggested {
    pub book: String,
    pub chapter: u16,
    pub start: u16,
    pub end: Option<u16>,
    pub topics: Vec<String>,
}

/// The curated set, embedded (references + topics only, ~20 KB).
pub fn suggested() -> &'static [Suggested] {
    static S: std::sync::OnceLock<Vec<Suggested>> = std::sync::OnceLock::new();
    S.get_or_init(|| {
        /// `[book, chapter, start, end, topics]`.
        type Entry = (String, u16, u16, Option<u16>, Vec<String>);
        #[derive(Deserialize)]
        struct Index {
            verses: Vec<Entry>,
        }
        let idx: Index = serde_json::from_str(include_str!("../../../data/verses/index.json"))
            .unwrap_or(Index { verses: Vec::new() });
        idx.verses
            .into_iter()
            .map(|(book, chapter, start, end, topics)| Suggested {
                book,
                chapter,
                start,
                end,
                topics,
            })
            .collect()
    })
}

/// Where the pack is: next to this executable, else (dev) the repo copy.
pub fn default_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let next = exe.with_file_name(PACK_FILE);
    if next.is_file() {
        return Some(next);
    }
    // macOS app bundle (S24): `Contents/MacOS/blockit` → `Contents/Resources`.
    if cfg!(target_os = "macos")
        && let Some(res) = exe
            .parent()
            .and_then(Path::parent)
            .map(|c| c.join("Resources").join(PACK_FILE))
        && res.is_file()
    {
        return Some(res);
    }
    let dev = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bible/web.pack");
    dev.is_file().then_some(dev)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BookIndex {
    pub code: String,
    pub name: String,
    /// Per chapter: (offset, length, number of verses).
    pub chapters: Vec<(u32, u32, u16)>,
}

/// `[code, name, [[offset, length, verses], ...]]`.
type HeaderBook = (String, String, Vec<(u32, u32, u16)>);

#[derive(Deserialize)]
struct Header {
    t: String,
    books: Vec<HeaderBook>,
}

/// An opened pack: the header in memory, chapters read on demand.
#[derive(Debug)]
pub struct Bible {
    path: PathBuf,
    base: u64,
    pub translation: String,
    pub books: Vec<BookIndex>,
}

#[derive(Debug, thiserror::Error)]
pub enum BibleError {
    #[error("Bible pack: {0}")]
    Io(#[from] std::io::Error),
    #[error("Bible pack is damaged: {0}")]
    Bad(String),
}

impl Bible {
    pub fn open(path: &Path) -> Result<Self, BibleError> {
        let mut f = File::open(path)?;
        let mut head = [0u8; 12];
        f.read_exact(&mut head)?;
        if &head[..8] != MAGIC {
            return Err(BibleError::Bad("not a Bible pack".into()));
        }
        let hlen = u32::from_le_bytes([head[8], head[9], head[10], head[11]]);
        if hlen > 1024 * 1024 {
            return Err(BibleError::Bad("header too big".into()));
        }
        let mut json = vec![0u8; hlen as usize];
        f.read_exact(&mut json)?;
        let h: Header = serde_json::from_slice(&json).map_err(|e| BibleError::Bad(e.to_string()))?;
        Ok(Self {
            path: path.to_path_buf(),
            base: 12 + hlen as u64,
            translation: h.t,
            books: h
                .books
                .into_iter()
                .map(|(code, name, chapters)| BookIndex {
                    code,
                    name,
                    chapters,
                })
                .collect(),
        })
    }

    /// Open the pack at [`default_path`].
    pub fn open_default() -> Option<Self> {
        Self::open(&default_path()?).ok()
    }

    /// Every verse of a chapter (verse n = index n-1; a verse the WEB
    /// leaves out is empty).
    pub fn chapter(&self, code: &str, chapter: u16) -> Option<Vec<String>> {
        let b = self.books.iter().find(|b| b.code == code)?;
        let &(off, len, _) = b.chapters.get(usize::from(chapter).checked_sub(1)?)?;
        if len > MAX_CHUNK {
            return None;
        }
        let mut f = File::open(&self.path).ok()?;
        f.seek(SeekFrom::Start(self.base + off as u64)).ok()?;
        let mut z = vec![0u8; len as usize];
        f.read_exact(&mut z).ok()?;
        let raw = miniz_oxide::inflate::decompress_to_vec_with_limit(&z, 4 * 1024 * 1024).ok()?;
        let text = String::from_utf8(raw).ok()?;
        Some(text.split('\n').map(str::to_string).collect())
    }

    /// The text of a verse or range (verses joined with a space).
    pub fn text(&self, code: &str, chapter: u16, start: u16, end: Option<u16>) -> Option<String> {
        let ch = self.chapter(code, chapter)?;
        let mut parts = Vec::new();
        for v in start..=end.unwrap_or(start) {
            let t = ch.get(usize::from(v).checked_sub(1)?)?;
            if t.is_empty() {
                return None;
            }
            parts.push(t.as_str());
        }
        Some(parts.join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev_pack() -> Bible {
        Bible::open(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bible/web.pack"))
            .expect("data/bible/web.pack (node tools/bible-pack.mjs)")
    }

    #[test]
    fn reads_verses_and_ranges() {
        let b = dev_pack();
        assert_eq!(b.translation, "WEB");
        assert_eq!(b.books.len(), 66);
        let t = b.text("1CO", 10, 13, None).unwrap();
        assert!(t.starts_with("No temptation has taken you"));
        let r = b.text("PRO", 3, 5, Some(6)).unwrap();
        assert!(r.starts_with("Trust in the LORD") && r.contains("In all your ways"));
        assert_eq!(b.text("GEN", 51, 1, None), None);
        assert_eq!(b.text("GEN", 1, 999, None), None);
        assert_eq!(b.text("XXX", 1, 1, None), None);
    }

    #[test]
    fn books_match_the_server_table() {
        let b = dev_pack();
        for (i, (code, name, chapters)) in BOOKS.iter().enumerate() {
            assert_eq!(b.books[i].code, *code);
            assert_eq!(b.books[i].name, *name);
            assert_eq!(b.books[i].chapters.len(), usize::from(*chapters), "{code}");
        }
    }

    #[test]
    fn every_suggested_verse_is_in_the_pack_and_fits() {
        let b = dev_pack();
        let s = suggested();
        assert!(s.len() >= 300, "{}", s.len());
        for v in s {
            let t = b
                .text(&v.book, v.chapter, v.start, v.end)
                .unwrap_or_else(|| panic!("{} {}:{}", v.book, v.chapter, v.start));
            assert!(
                t.chars().count() <= crate::config::VERSE_MAX_CHARS,
                "{} {}:{}",
                v.book,
                v.chapter,
                v.start
            );
        }
    }

    #[test]
    fn reference_text() {
        assert_eq!(reference("1CO", 10, 13, None), "1 Corinthians 10:13");
        assert_eq!(reference("PSA", 46, 1, Some(3)), "Psalms 46:1\u{2013}3");
        assert_eq!(chapters("PSA"), Some(150));
        assert_eq!(chapters("ABC"), None);
    }
}
