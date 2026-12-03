//! Quotes for the block card and the "I'm struggling" screen (S15).
//!
//! Two pools:
//! - **built-in**: the embedded quote pack (`data/quotes.txt`), plus the
//!   curated "Suggested" verses while verses are on;
//! - **personal**: partner quotes and verse picks (synced, cached in the
//!   config) and the user's own quotes and verses.
//!
//! When a parent/partner has picked anything, half of all cards show one of
//! their picks (owner rule). The rest are the user's own picks (half of
//! them, when there are any) and the built-in pack. The last [`RECENT`] picks are not repeated while there is
//! anything else to show. Verse text comes from the WEB pack, read only
//! when a verse is picked.

use crate::bible::{self, Bible};
use crate::config::{Content, QUOTE_MAX_CHARS, VERSE_MAX_CHARS, VerseRef};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

/// Don't repeat any of the last this many quotes.
pub const RECENT: usize = 8;

/// A built-in quote (`author` empty = one of our own lines).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Builtin {
    pub text: &'static str,
    pub author: &'static str,
}

/// The embedded pack, parsed once.
pub fn builtin() -> &'static [Builtin] {
    static P: std::sync::OnceLock<Vec<Builtin>> = std::sync::OnceLock::new();
    P.get_or_init(|| parse_pack(include_str!("../data/quotes.txt")))
}

/// A built-in quote's stable key: FNV-1a 32 of its text (UTF-8), 8
/// lowercase hex. The website computes the same (`quotes.json`), and the
/// server stores hidden keys only.
pub fn key(text: &str) -> String {
    let mut h: u32 = 0x811c_9dc5;
    for b in text.as_bytes() {
        h ^= *b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{h:08x}")
}

fn parse_pack(s: &'static str) -> Vec<Builtin> {
    s.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let (text, author) = l.split_once('|')?;
            Some(Builtin {
                text: text.trim(),
                author: author.trim(),
            })
        })
        .filter(|q| !q.text.is_empty() && q.text.chars().count() <= QUOTE_MAX_CHARS)
        .collect()
}

/// A quote ready to show: `"text"` and, when there is one, `— attribution`
/// (an author, a verse reference, or "1 Corinthians 10:13 — Mum").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardQuote {
    pub text: String,
    pub attribution: String,
    /// From a partner (or the user's own list), not the built-in pack.
    pub personal: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Pick {
    Builtin(usize),
    Suggested(usize),
    OwnQuote(usize),
    OwnVerse(usize),
    PartnerQuote(usize),
    PartnerVerse(usize),
}

fn attribution(author: &str, by: Option<&str>) -> String {
    match (author.trim(), by.map(str::trim).filter(|b| !b.is_empty())) {
        ("", None) => String::new(),
        ("", Some(b)) => b.to_string(),
        (a, Some(b)) if !a.eq_ignore_ascii_case(b) => format!("{a} \u{2014} {b}"),
        (a, _) => a.to_string(),
    }
}

fn verse_quote(bible: &Bible, v: &VerseRef, personal: bool) -> Option<CardQuote> {
    let text = bible.text(&v.book, v.chapter, v.start, v.end)?;
    if text.chars().count() > VERSE_MAX_CHARS {
        return None;
    }
    let r = bible::reference(&v.book, v.chapter, v.start, v.end);
    Some(CardQuote {
        text,
        attribution: attribution(&r, v.by.as_deref()),
        personal,
    })
}

/// Picks quotes; remembers the last few so they aren't repeated. The Bible
/// pack is opened the first time a verse is needed and kept (its header
/// only, ~30 KB in memory).
#[derive(Debug, Default)]
pub struct Picker {
    recent: VecDeque<Pick>,
    bible: Option<Option<Bible>>,
}

impl Picker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Use this pack instead of looking for it (tests).
    pub fn with_bible(bible: Option<Bible>) -> Self {
        Self {
            recent: VecDeque::new(),
            bible: Some(bible),
        }
    }

    fn bible(&mut self) -> Option<&Bible> {
        self.bible.get_or_insert_with(Bible::open_default).as_ref()
    }

    /// Drop the opened pack (verses switched off).
    pub fn release(&mut self) {
        if matches!(self.bible, Some(Some(_))) {
            self.bible = None;
        }
    }

    /// The next quote. `rand` is any random number (one per call).
    pub fn pick(&mut self, c: &Content, rand: u64) -> Option<CardQuote> {
        // Owner rule: half of all cards show a parent/partner pick whenever
        // there is one. The other half is the user's own picks (half of
        // that, when they have any) and the built-in pack.
        let mut partner: Vec<Pick> = (0..c.partner_quotes.len()).map(Pick::PartnerQuote).collect();
        let mut own: Vec<Pick> = (0..c.own_quotes.len()).map(Pick::OwnQuote).collect();
        // S15b: the person may turn the pack off or hide some of it.
        let mut general: Vec<Pick> = if c.pack_off {
            Vec::new()
        } else {
            builtin()
                .iter()
                .enumerate()
                .filter(|(_, b)| c.pack_hidden.is_empty() || !c.pack_hidden.contains(&key(b.text)))
                .map(|(i, _)| Pick::Builtin(i))
                .collect()
        };
        if c.verses {
            partner.extend((0..c.partner_verses.len()).map(Pick::PartnerVerse));
            own.extend((0..c.own_verses.len()).map(Pick::OwnVerse));
            general.extend((0..bible::suggested().len()).map(Pick::Suggested));
        } else {
            self.release();
        }
        let mut r = Rng(rand | 1);
        let partner_turn = !partner.is_empty() && r.next() & 1 == 1;
        let own_turn = !own.is_empty() && r.next() & 1 == 1;
        let first = match (partner_turn, own_turn) {
            (true, _) => [&partner, &own, &general],
            (false, true) => [&own, &general, &partner],
            (false, false) => [&general, &own, &partner],
        };
        for pool in first {
            let fresh: Vec<Pick> = pool
                .iter()
                .copied()
                .filter(|p| !self.recent.contains(p))
                .collect();
            let from = if fresh.is_empty() { pool.clone() } else { fresh };
            // A few tries: a verse may be missing from the pack.
            for _ in 0..6 {
                if from.is_empty() {
                    break;
                }
                let p = from[(r.next() % from.len() as u64) as usize];
                if let Some(q) = self.render(c, p) {
                    self.recent.push_back(p);
                    while self.recent.len() > RECENT {
                        self.recent.pop_front();
                    }
                    return Some(q);
                }
            }
        }
        None
    }

    fn render(&mut self, c: &Content, p: Pick) -> Option<CardQuote> {
        let quote = |q: &crate::config::Quote| {
            (!q.text.trim().is_empty() && q.text.chars().count() <= QUOTE_MAX_CHARS).then(|| {
                CardQuote {
                    text: q.text.trim().to_string(),
                    attribution: attribution(&q.author, q.by.as_deref()),
                    personal: true,
                }
            })
        };
        match p {
            Pick::Builtin(i) => builtin().get(i).map(|b| CardQuote {
                text: b.text.to_string(),
                attribution: b.author.to_string(),
                personal: false,
            }),
            Pick::PartnerQuote(i) => quote(c.partner_quotes.get(i)?),
            Pick::OwnQuote(i) => quote(c.own_quotes.get(i)?),
            Pick::Suggested(i) => {
                let s = bible::suggested().get(i)?;
                let v = VerseRef {
                    book: s.book.clone(),
                    chapter: s.chapter,
                    start: s.start,
                    end: s.end,
                    by: None,
                };
                verse_quote(self.bible()?, &v, false)
            }
            Pick::PartnerVerse(i) => {
                let v = c.partner_verses.get(i)?.clone();
                verse_quote(self.bible()?, &v, true)
            }
            Pick::OwnVerse(i) => {
                let v = c.own_verses.get(i)?.clone();
                verse_quote(self.bible()?, &v, true)
            }
        }
    }
}

/// xorshift64*: plenty for picking quotes.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

/// A random seed from the clock (not for secrets).
pub fn seed() -> u64 {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    n ^ (std::process::id() as u64).rotate_left(32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Quote;
    use std::path::Path;

    fn dev_bible() -> Option<Bible> {
        Bible::open(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bible/web.pack")).ok()
    }

    #[test]
    fn pack_is_big_short_and_small() {
        let b = builtin();
        assert!(b.len() >= 200, "{}", b.len());
        assert!(b.iter().all(|q| q.text.chars().count() <= QUOTE_MAX_CHARS));
        assert!(include_str!("../data/quotes.txt").len() < 100 * 1024);
        let mut texts: Vec<&str> = b.iter().map(|q| q.text).collect();
        texts.sort_unstable();
        let n = texts.len();
        texts.dedup();
        assert_eq!(texts.len(), n, "duplicate quotes");
    }

    #[test]
    fn pack_keys_are_stable_and_unique() {
        assert_eq!(key(""), "811c9dc5");
        assert_eq!(key("a"), "e40c292c");
        assert_eq!(key("Hold on."), key("Hold on."));
        let mut keys: Vec<String> = builtin().iter().map(|b| key(b.text)).collect();
        keys.sort_unstable();
        let n = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), n, "two pack quotes share a key");
    }

    #[test]
    fn pack_off_or_hidden_quotes_are_never_shown() {
        let mut p = Picker::with_bible(None);
        let hidden: Vec<String> = builtin().iter().skip(1).map(|b| key(b.text)).collect();
        let c = Content {
            pack_hidden: hidden,
            ..Content::default()
        };
        for i in 0..50 {
            let q = p.pick(&c, i * 7919).unwrap();
            assert_eq!(q.text, builtin()[0].text);
        }
        let off = Content {
            pack_off: true,
            ..Content::default()
        };
        assert_eq!(p.pick(&off, 3), None, "nothing to show");
        let mine = Content {
            pack_off: true,
            own_quotes: vec![Quote {
                text: "Mine.".into(),
                author: String::new(),
                by: None,
            }],
            ..Content::default()
        };
        for i in 0..20 {
            assert_eq!(p.pick(&mine, i).unwrap().text, "Mine.");
        }
    }

    #[test]
    fn built_in_only_without_personal_quotes_and_no_repeats() {
        let mut p = Picker::with_bible(None);
        let c = Content::default();
        let mut last: Vec<String> = Vec::new();
        for i in 0..50u64 {
            let q = p.pick(&c, i * 7919 + 1).unwrap();
            assert!(!q.personal);
            assert!(!last.iter().rev().take(RECENT).any(|t| *t == q.text), "repeat");
            last.push(q.text);
        }
    }

    #[test]
    fn about_half_personal_when_partners_wrote_some() {
        let mut p = Picker::with_bible(None);
        let c = Content {
            partner_quotes: (0..20)
                .map(|i| Quote {
                    text: format!("Keep going {i}"),
                    author: "Mum".into(),
                    by: Some("Mum".into()),
                })
                .collect(),
            ..Content::default()
        };
        let n = 2000u64;
        let personal = (0..n)
            .filter(|i| p.pick(&c, i.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1).unwrap().personal)
            .count() as f64;
        assert!((personal / n as f64 - 0.5).abs() < 0.06, "{personal}");
        let q = p.pick(&c, 3).unwrap();
        if q.personal {
            assert_eq!(q.attribution, "Mum");
        }
    }

    #[test]
    fn partner_keeps_half_even_with_many_own_quotes() {
        let mut p = Picker::with_bible(None);
        let q = |t: String, by: Option<&str>| Quote { text: t, author: String::new(), by: by.map(Into::into) };
        let c = Content {
            partner_quotes: vec![q("From Dad".into(), Some("Dad"))],
            own_quotes: (0..50).map(|i| q(format!("Mine {i}"), None)).collect(),
            ..Content::default()
        };
        let n = 2000u64;
        let (mut partner, mut own) = (0.0, 0.0);
        for i in 0..n {
            let x = p.pick(&c, i.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1).unwrap();
            if x.text == "From Dad" {
                partner += 1.0;
            } else if x.text.starts_with("Mine") {
                own += 1.0;
            }
        }
        assert!((partner / n as f64 - 0.5).abs() < 0.06, "partner {partner}");
        assert!((own / n as f64 - 0.25).abs() < 0.06, "own {own}");
    }

    #[test]
    fn single_personal_quote_still_shows() {
        let mut p = Picker::with_bible(None);
        let c = Content {
            own_quotes: vec![Quote {
                text: "Only one".into(),
                author: String::new(),
                by: None,
            }],
            ..Content::default()
        };
        let shown = (1..200u64).filter(|i| p.pick(&c, i * 31).unwrap().text == "Only one").count();
        assert!(shown > 20);
    }

    #[test]
    fn verses_need_the_switch_and_carry_the_partner_name() {
        let Some(bible) = dev_bible() else {
            return;
        };
        let mut p = Picker::with_bible(Some(bible));
        let mut c = Content {
            partner_verses: vec![VerseRef {
                book: "1CO".into(),
                chapter: 10,
                start: 13,
                end: None,
                by: Some("Mum".into()),
            }],
            ..Content::default()
        };
        // Off: never a verse.
        for i in 1..100u64 {
            assert!(!p.pick(&c, i * 17).unwrap().attribution.contains("Corinthians"));
        }
        c.verses = true;
        let mut p = Picker::with_bible(dev_bible());
        let found = (1..200u64)
            .filter_map(|i| p.pick(&c, i * 17))
            .find(|q| q.personal)
            .unwrap();
        assert!(found.text.starts_with("No temptation"));
        assert_eq!(found.attribution, "1 Corinthians 10:13 \u{2014} Mum");
    }

    #[test]
    fn attribution_forms() {
        assert_eq!(attribution("", None), "");
        assert_eq!(attribution("Seneca", None), "Seneca");
        assert_eq!(attribution("Mum", Some("Mum")), "Mum");
        assert_eq!(attribution("", Some("Sam")), "Sam");
        assert_eq!(attribution("Seneca", Some("Sam")), "Seneca \u{2014} Sam");
    }
}
