//! Bible verses for the app's picker (S15): the books, one chapter at a
//! time, and the curated "Suggested" set with its text. Read from the WEB
//! pack next to the app; nothing is loaded until the picker asks.

use blockit_core::bible::{self, Bible};
use blockit_core::config::VERSE_MAX_CHARS;
use serde::Serialize;
use std::sync::OnceLock;

fn pack() -> Result<&'static Bible, String> {
    static B: OnceLock<Option<Bible>> = OnceLock::new();
    B.get_or_init(Bible::open_default)
        .as_ref()
        .ok_or_else(|| "The Bible text isn't installed with this copy of block it.".to_string())
}

#[derive(Serialize)]
pub struct Book {
    code: String,
    name: String,
    /// Verses per chapter.
    verses: Vec<u16>,
}

#[tauri::command]
pub fn bible_books() -> Result<Vec<Book>, String> {
    Ok(pack()?
        .books
        .iter()
        .map(|b| Book {
            code: b.code.clone(),
            name: b.name.clone(),
            verses: b.chapters.iter().map(|c| c.2).collect(),
        })
        .collect())
}

#[tauri::command(async)]
pub fn bible_chapter(book: String, chapter: u16) -> Result<Vec<String>, String> {
    pack()?
        .chapter(&book, chapter)
        .ok_or_else(|| "That chapter isn't in the Bible text.".to_string())
}

#[derive(Serialize, Clone)]
pub struct SuggestedVerse {
    book: String,
    chapter: u16,
    start: u16,
    end: Option<u16>,
    topics: Vec<String>,
    reference: String,
    text: String,
}

/// The curated set with its text (read once, ~320 verses).
#[tauri::command(async)]
pub fn suggested_verses() -> Result<Vec<SuggestedVerse>, String> {
    static S: OnceLock<Vec<SuggestedVerse>> = OnceLock::new();
    if let Some(s) = S.get() {
        return Ok(s.clone());
    }
    let b = pack()?;
    let list: Vec<SuggestedVerse> = bible::suggested()
        .iter()
        .filter_map(|v| {
            let text = b.text(&v.book, v.chapter, v.start, v.end)?;
            (text.chars().count() <= VERSE_MAX_CHARS).then(|| SuggestedVerse {
                book: v.book.clone(),
                chapter: v.chapter,
                start: v.start,
                end: v.end,
                topics: v.topics.clone(),
                reference: bible::reference(&v.book, v.chapter, v.start, v.end),
                text,
            })
        })
        .collect();
    Ok(S.get_or_init(|| list).clone())
}

/// The text of one reference (own picks in the list), or `None`.
#[tauri::command(async)]
pub fn verse_text(book: String, chapter: u16, start: u16, end: Option<u16>) -> Result<Option<String>, String> {
    Ok(pack()?.text(&book, chapter, start, end))
}

/// S15b: a built-in quote with its key, for the pack list.
#[derive(Serialize, Clone)]
pub struct PackQuote {
    key: String,
    text: &'static str,
    author: &'static str,
}

/// The built-in quote pack (embedded; ~240 lines).
#[tauri::command]
pub fn quote_pack() -> Vec<PackQuote> {
    blockit_core::quotes::builtin()
        .iter()
        .map(|b| PackQuote {
            key: blockit_core::quotes::key(b.text),
            text: b.text,
            author: b.author,
        })
        .collect()
}
