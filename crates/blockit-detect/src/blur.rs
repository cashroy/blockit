//! Word blur (S16b): when text has only a few explicit words, cover just
//! those words with small boxes instead of blocking the whole window.
//!
//! - [`BlurList`] says which on-screen words get a box (`lists/blur.txt`,
//!   clearly explicit words only, normalised like the term list).
//! - [`decide`] says what a piece of text gets: nothing, word boxes, or the
//!   full block. Text the term scorer would block still gets word boxes
//!   instead when it has at most [`FEW_WORDS`] matches and every one of them
//!   is a blurred word (so the boxes hide everything that counted). Heavier
//!   text is blocked as before.
//!
//! Word *positions* come from the OS layer (OCR word boxes for apps, UI
//! Automation text ranges for browsers); this module only matches words.

use crate::normalize::{Token, tokenize};
use crate::text::{ListError, TermList, TextVerdict};
use blockit_core::config::Strictness;
use std::collections::HashSet;

/// Most matches a short text may have and still get word boxes instead of
/// a block.
pub const FEW_WORDS: u32 = 3;
/// Longer text may have one blurrable match per this many words (S16b: a
/// chat *about* these words, e.g. a conversation in the Claude app, was
/// blocked whole: ~400 words on screen with 4–5 mentions). Explicit pages are
/// far denser, and their other explicit words aren't blurrable, so they
/// still block.
pub const WORDS_PER_MATCH: usize = 40;

/// How many matches count as "a few" for a text of `tokens` words.
pub fn few(tokens: usize) -> u32 {
    FEW_WORDS.max((tokens / WORDS_PER_MATCH) as u32)
}

/// The words that get a blur box.
#[derive(Debug, Clone, Default)]
pub struct BlurList {
    words: HashSet<String>,
    substrings: Vec<String>,
}

impl BlurList {
    /// The list shipped inside the binary.
    pub fn builtin() -> Self {
        Self::parse(include_str!("../lists/blur.txt")).expect("built-in blur list is valid")
    }

    pub fn parse(text: &str) -> Result<Self, ListError> {
        let mut list = BlurList::default();
        for (i, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let bad = |msg: &str| ListError::Bad {
                line: i + 1,
                msg: msg.to_string(),
            };
            let mut parts: Vec<&str> = line.split_whitespace().collect();
            let substring = parts.last() == Some(&"*");
            if substring {
                parts.pop();
            }
            let tokens = tokenize(&parts.join(" "));
            let [t] = tokens.as_slice() else {
                return Err(bad("one word per line"));
            };
            if substring {
                if t.text.chars().count() < 4 {
                    return Err(bad("substring words need 4+ letters"));
                }
                list.substrings.push(t.text.clone());
            }
            if !list.words.insert(t.text.clone()) {
                return Err(bad("duplicate word"));
            }
        }
        Ok(list)
    }

    pub fn len(&self) -> usize {
        self.words.len()
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    fn token(&self, t: &Token) -> bool {
        let forms = [Some(&t.text), t.squeezed.as_ref()];
        forms.iter().flatten().any(|f| {
            self.words.contains(f.as_str())
                || self
                    .substrings
                    .iter()
                    .any(|s| f.len() > s.len() && f.contains(s.as_str()))
        })
    }

    /// Does this one on-screen word (as displayed, e.g. an OCR word or a
    /// whitespace-separated piece of page text) need a box?
    pub fn is_blurred(&self, raw: &str) -> bool {
        tokenize(raw).iter().any(|t| self.token(t))
    }

    /// How many words of `text` need a box.
    pub fn count(&self, text: &str) -> u32 {
        text.split_whitespace()
            .filter(|w| self.is_blurred(w))
            .count() as u32
    }

    /// The distinct words of `text` that need a box, as written (trimmed of
    /// surrounding punctuation), at most `max`. The browser side searches the
    /// page for these exact strings.
    pub fn words_in(&self, text: &str, max: usize) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for w in text.split_whitespace() {
            let w = w.trim_matches(|c: char| !c.is_alphanumeric());
            if w.is_empty() || !self.is_blurred(w) {
                continue;
            }
            if out.iter().any(|o| o.eq_ignore_ascii_case(w)) {
                continue;
            }
            out.push(w.to_string());
            if out.len() >= max {
                break;
            }
        }
        out
    }
}

/// What a piece of screen text gets.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TextDecision {
    Clean,
    /// Cover the blurred words only.
    Blur,
    /// Block the window (as before S16b).
    Block(TextVerdict),
}

/// Decide between nothing, word boxes and the full block for `text`.
pub fn decide(terms: &TermList, blur: &BlurList, text: &str, s: Strictness) -> TextDecision {
    let score = terms.score(text);
    let blurred = blur.count(text);
    match score.verdict(s) {
        TextVerdict::Clean if blurred > 0 => TextDecision::Blur,
        TextVerdict::Clean => TextDecision::Clean,
        _ if blurred > 0
            && score.occurrences <= few(score.tokens)
            && blurred >= score.occurrences =>
        {
            TextDecision::Blur
        }
        v => TextDecision::Block(v),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Strictness::*;

    fn d(text: &str, s: Strictness) -> TextDecision {
        decide(&TermList::builtin(), &BlurList::builtin(), text, s)
    }

    #[test]
    fn builtin_parses_and_errors() {
        assert!(BlurList::builtin().len() > 40);
        assert!(BlurList::parse("porn\nPORN").is_err());
        assert!(BlurList::parse("two words").is_err());
        assert!(BlurList::parse("sex *").is_err());
    }

    #[test]
    fn matches_explicit_words_only() {
        let b = BlurList::builtin();
        for w in [
            "porn",
            "Porn,",
            "p0rn",
            "ｐｏｒｎ",
            "pornography",
            "Pornhub",
            "OnlyFans",
            "pooorn",
            "XXX",
            "blowjob",
            "masturbation",
            "pussy",
            "tits",
        ] {
            assert!(b.is_blurred(w), "should blur: {w}");
        }
        for w in [
            "sex",
            "nude",
            "naked",
            "penis",
            "vagina",
            "breast",
            "anal",
            "erotic",
            "escort",
            "Essex",
            "peacock",
            "Scunthorpe",
            "cockpit",
            "titmouse",
            "Dickens",
            "pronoun",
            "Matilda",
            "analysis",
        ] {
            assert!(!b.is_blurred(w), "should not blur: {w}");
        }
    }

    #[test]
    fn words_in_keeps_spelling_and_dedupes() {
        let b = BlurList::builtin();
        assert_eq!(
            b.words_in("Why porn hurts (porn) and PORN; also \"Pornhub\".", 8),
            ["porn", "Pornhub"]
        );
        assert_eq!(b.count("porn porn Porn hub"), 3);
    }

    #[test]
    fn few_blurrable_words_blur_instead_of_block() {
        // One explicit word in a short text used to block at Strict.
        assert_eq!(
            d("Study links porn use to sleep loss", Strict),
            TextDecision::Blur
        );
        // A strong word alone in a chat line used to block at Standard.
        assert_eq!(d("lol he said pornhub", Standard), TextDecision::Blur);
        // News article mentioning it once: clean before, blur now.
        let filler = "the council met on tuesday to discuss the budget ".repeat(60);
        assert_eq!(
            d(&format!("{filler} onlyfans {filler}"), Standard),
            TextDecision::Blur
        );
    }

    #[test]
    fn long_text_about_the_words_blurs() {
        // A long chat that mentions listed words now and then (~1 in 200).
        let filler = "we talked about the box and where it sits on the line ".repeat(16);
        let chat = (0..8)
            .map(|i| format!("{filler} the word pornhub came up again {i} "))
            .collect::<String>();
        // (The scorer alone would block it: 8 matches, more than 3.)
        let score = TermList::builtin().score(&chat);
        assert_ne!(score.verdict(Standard), TextVerdict::Clean);
        assert_eq!(score.occurrences, 8);
        assert_eq!(d(&chat, Standard), TextDecision::Blur);
        assert_eq!(few(100), FEW_WORDS);
        assert_eq!(few(3000), 75);
        // A chat screen (~400 words) that names a listed word 5 times.
        let screen = format!("{filler} pornhub porn {filler} pornhub {filler} porn pornhub");
        assert_eq!(d(&screen, Standard), TextDecision::Blur);
        // Dense explicit text of the same length still blocks.
        let dense = "pornhub porn xxx milf hentai ".repeat(400);
        assert!(matches!(d(&dense, Standard), TextDecision::Block(_)));
        // So does long text with explicit words that aren't blurrable.
        let story = format!("{filler} sexy lingerie porn {filler} nude sexy");
        assert!(matches!(d(&story, Strict), TextDecision::Block(_)));
    }

    #[test]
    fn heavy_text_still_blocks() {
        assert!(matches!(
            d("pornhub gangbang creampie cumshot milf porn", Standard),
            TextDecision::Block(_)
        ));
        // A blocking hit that isn't a blurred word can't be hidden by boxes.
        assert!(matches!(
            d("sexy lingerie porn", Strict),
            TextDecision::Block(_)
        ));
    }

    #[test]
    fn neutral_text_is_clean() {
        for t in [
            "Breast cancer screening: symptoms and diagnosis",
            "Sex education curriculum for schools",
            "And God said, Let there be light: and there was light.",
            "Nude figure drawing class at the museum",
        ] {
            assert_eq!(d(t, Standard), TextDecision::Clean, "{t}");
        }
    }
}
