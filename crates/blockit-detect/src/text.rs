//! Weighted term scorer for titles, URLs, page text and (S6) OCR text.
//!
//! The list format is documented in `lists/terms.txt`. Scoring:
//! - each distinct term adds `weight × (1 + 0.5 × min(extra hits, 4))`, so
//!   repeats count but with diminishing returns;
//! - context negatives (medical, education, recovery, nature) subtract, but
//!   can remove at most [`MAX_NEGATIVE_SHARE`] of the score, so stuffing
//!   "medical" onto an explicit page doesn't unblock it;
//! - long texts are divided by `sqrt(tokens / 200)` so one stray word in a
//!   long news article doesn't block, while a short title is scored as is.

use crate::normalize::{Token, tokenize};
use blockit_core::config::Strictness;
use std::collections::HashMap;
use thiserror::Error;

/// Share of the positive score that negatives may cancel at most.
pub const MAX_NEGATIVE_SHARE: f32 = 0.5;
/// Token count below which no length damping applies.
pub const DAMPING_TOKENS: f32 = 200.0;
/// Longest phrase we index (in tokens).
const MAX_PHRASE: usize = 4;
/// Concatenated neighbours (`porn hub` → `pornhub`) must be at least this long.
const MIN_CONCAT_LEN: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermClass {
    Explicit,
    Suggestive,
    Negative,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct TermInfo {
    id: u32,
    weight: f32,
    class: TermClass,
}

#[derive(Debug, Error, PartialEq)]
pub enum ListError {
    #[error("line {line}: {msg}")]
    Bad { line: usize, msg: String },
}

/// A parsed term list.
#[derive(Debug, Clone, Default)]
pub struct TermList {
    words: HashMap<String, TermInfo>,
    phrases: HashMap<String, TermInfo>,
    substrings: Vec<(String, TermInfo)>,
    count: u32,
}

impl TermList {
    /// The list shipped inside the binary.
    pub fn builtin() -> Self {
        Self::parse(include_str!("../lists/terms.txt")).expect("built-in term list is valid")
    }

    pub fn parse(text: &str) -> Result<Self, ListError> {
        let mut list = TermList::default();
        for (i, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let bad = |msg: &str| ListError::Bad {
                line: i + 1,
                msg: msg.to_string(),
            };
            let mut parts = line.split_whitespace();
            let weight: f32 = parts
                .next()
                .and_then(|w| w.parse().ok())
                .filter(|w: &f32| *w > 0.0 && *w <= 100.0)
                .ok_or_else(|| bad("weight must be a number in 0..=100"))?;
            let class = match parts.next() {
                Some("E") => TermClass::Explicit,
                Some("S") => TermClass::Suggestive,
                Some("N") => TermClass::Negative,
                _ => return Err(bad("class must be E, S or N")),
            };
            let mut rest: Vec<&str> = parts.collect();
            let substring = rest.last() == Some(&"*");
            if substring {
                rest.pop();
            }
            let tokens: Vec<String> = tokenize(&rest.join(" "))
                .into_iter()
                .map(|t| t.text)
                .collect();
            if tokens.is_empty() {
                return Err(bad("missing term"));
            }
            if tokens.len() > MAX_PHRASE {
                return Err(bad("phrases are limited to 4 words"));
            }
            let info = TermInfo {
                id: list.count,
                weight,
                class,
            };
            let key = tokens.join(" ");
            let dup = if tokens.len() == 1 {
                if substring {
                    if key.chars().count() < 4 {
                        return Err(bad("substring terms need 4+ letters"));
                    }
                    list.substrings.push((key.clone(), info));
                }
                list.words.insert(key, info).is_some()
            } else {
                if substring {
                    return Err(bad("phrases can't be substring terms"));
                }
                list.phrases.insert(key, info).is_some()
            };
            if dup {
                return Err(bad("duplicate term"));
            }
            list.count += 1;
        }
        Ok(list)
    }

    pub fn len(&self) -> usize {
        self.count as usize
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    fn word(&self, t: &Token) -> Option<TermInfo> {
        self.words
            .get(&t.text)
            .or_else(|| t.squeezed.as_ref().and_then(|s| self.words.get(s)))
            .copied()
    }

    /// Score a piece of text.
    pub fn score(&self, text: &str) -> TextScore {
        let tokens = tokenize(text);
        let mut counts: HashMap<u32, (TermInfo, u32)> = HashMap::new();
        let mut hit = |info: TermInfo| counts.entry(info.id).or_insert((info, 0)).1 += 1;
        let mut key = String::new();

        for (i, t) in tokens.iter().enumerate() {
            if let Some(info) = self.word(t) {
                hit(info);
            } else {
                let forms = [Some(&t.text), t.squeezed.as_ref()];
                for (sub, info) in &self.substrings {
                    if forms
                        .iter()
                        .flatten()
                        .any(|f| f.len() > sub.len() && f.contains(sub.as_str()))
                    {
                        hit(*info);
                    }
                }
            }
            // Phrases starting here.
            key.clear();
            key.push_str(&t.text);
            for next in tokens.iter().skip(i + 1).take(MAX_PHRASE - 1) {
                key.push(' ');
                key.push_str(&next.text);
                if let Some(info) = self.phrases.get(&key) {
                    hit(*info);
                }
            }
        }
        // Words split in two (`porn hub`). Only fires when the joined form is
        // itself a listed word.
        for i in 1..tokens.len() {
            key.clear();
            key.push_str(&tokens[i - 1].text);
            key.push_str(&tokens[i].text);
            if key.len() >= MIN_CONCAT_LEN
                && let Some(info) = self.words.get(&key)
                && info.class != TermClass::Negative
            {
                hit(*info);
            }
        }

        let mut s = TextScore {
            tokens: tokens.len(),
            ..TextScore::default()
        };
        for (info, n) in counts.values() {
            let v = info.weight * (1.0 + 0.5 * (n - 1).min(4) as f32);
            match info.class {
                TermClass::Explicit => s.explicit += v,
                TermClass::Suggestive => s.suggestive += v,
                TermClass::Negative => s.negative += v,
            }
            if info.class != TermClass::Negative {
                s.hits += 1;
                s.occurrences += n;
            }
        }
        s
    }
}

/// Raw sums from [`TermList::score`]; use [`TextScore::explicit_score`] /
/// [`TextScore::suggestive_score`] for decisions.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TextScore {
    pub explicit: f32,
    pub suggestive: f32,
    pub negative: f32,
    /// Distinct explicit/suggestive terms that matched.
    pub hits: u32,
    /// Explicit/suggestive matches counted with repeats (S16b: few of them,
    /// all blurrable, means word blur instead of a block).
    pub occurrences: u32,
    pub tokens: usize,
}

impl TextScore {
    fn damping(&self) -> f32 {
        (self.tokens as f32 / DAMPING_TOKENS).sqrt().max(1.0)
    }

    fn adjusted(&self, positive: f32) -> f32 {
        (positive - self.negative.min(positive * MAX_NEGATIVE_SHARE)) / self.damping()
    }

    /// Explicit score after negatives and length damping.
    pub fn explicit_score(&self) -> f32 {
        self.adjusted(self.explicit)
    }

    /// Explicit + suggestive score after negatives and length damping.
    pub fn suggestive_score(&self) -> f32 {
        self.adjusted(self.explicit + self.suggestive)
    }

    /// What this text should be treated as at `strictness`.
    pub fn verdict(&self, strictness: Strictness) -> TextVerdict {
        let t = Thresholds::for_level(strictness);
        let e = self.explicit_score();
        if e >= t.explicit {
            TextVerdict::Explicit(e)
        } else if let Some(ts) = t.suggestive
            && self.suggestive_score() >= ts
        {
            TextVerdict::Suggestive(self.suggestive_score())
        } else {
            TextVerdict::Clean
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TextVerdict {
    Clean,
    Explicit(f32),
    Suggestive(f32),
}

/// Score thresholds per strictness. Starter values; S5's eval harness tunes them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thresholds {
    pub explicit: f32,
    /// `None` = suggestive content is not blocked at this level.
    pub suggestive: Option<f32>,
}

impl Thresholds {
    pub fn for_level(s: Strictness) -> Self {
        match s {
            Strictness::Relaxed => Self {
                explicit: 14.0,
                suggestive: None,
            },
            Strictness::Standard => Self {
                explicit: 10.0,
                suggestive: None,
            },
            Strictness::Strict => Self {
                explicit: 7.0,
                suggestive: Some(6.0),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Strictness::*;

    fn list() -> TermList {
        TermList::builtin()
    }

    fn verdict(text: &str, s: Strictness) -> TextVerdict {
        list().score(text).verdict(s)
    }

    fn blocks(text: &str, s: Strictness) -> bool {
        verdict(text, s) != TextVerdict::Clean
    }

    #[test]
    fn builtin_list_parses() {
        assert!(list().len() > 100);
    }

    #[test]
    fn parse_errors() {
        assert!(TermList::parse("x E porn").is_err());
        assert!(TermList::parse("5 Q porn").is_err());
        assert!(TermList::parse("5 E").is_err());
        assert!(TermList::parse("5 E sex *").is_err());
        assert!(TermList::parse("5 E a b *").is_err());
        assert!(TermList::parse("5 E porn\n6 E PORN").is_err());
        let l = TermList::parse("# c\n\n5 E foo bar\n3 N baz").unwrap();
        assert_eq!(l.len(), 2);
    }

    #[test]
    fn explicit_titles_block() {
        for t in [
            "Pornhub - Free Porn Videos & Sex Movies",
            "xvideos.com - free videos",
            "hot milf gangbang - Google Chrome",
            "p0rnhub", // leet
            "ｐｏｒｎｈｕｂ",
            "freepornstarsite", // glued words
            "p o r n h u b",    // spaced letters
            "porn hub",         // split word
            "#nsfw | Some Server - Discord",
            "NSFW-pics",
        ] {
            assert!(blocks(t, Standard), "should block: {t}");
        }
    }

    #[test]
    fn normal_titles_pass() {
        for t in [
            "Essex County Council - Bin collections",
            "Peacock: stream TV and movies",
            "Cocktail recipes for the weekend",
            "Breast cancer screening: symptoms and diagnosis - NHS",
            "Sex education curriculum for schools | Department for Education",
            "How I quit porn: my recovery story",
            "Great tits and blue tits at the bird feeder",
            "Document1 - Word",
            "YouTube",
            "Visual Studio Code",
            "Counter-Strike 2",
            "Scunthorpe United FC",
        ] {
            assert!(!blocks(t, Standard), "should pass: {t}");
        }
    }

    #[test]
    fn strictness_changes_outcome() {
        let t = "sexy bikini lingerie haul";
        assert!(!blocks(t, Standard));
        assert!(matches!(verdict(t, Strict), TextVerdict::Suggestive(_)));
        let t = "porn"; // 9: Strict and nothing else
        assert!(blocks(t, Strict));
        assert!(!blocks(t, Standard));
        let t = "pornhub";
        assert!(blocks(t, Standard));
        assert!(!blocks(t, Relaxed));
    }

    #[test]
    fn negatives_are_capped() {
        // Stuffing negatives into an explicit title doesn't unblock it.
        let t = "pornhub gangbang creampie medical health doctor research education anatomy";
        assert!(blocks(t, Standard));
    }

    #[test]
    fn long_text_is_damped() {
        let filler = "the council met on tuesday to discuss the budget ".repeat(150);
        let one = format!("{filler} nude {filler}");
        assert!(!blocks(&one, Strict));
        let dense = format!("{filler} {}", "nude naked pussy cumshot ".repeat(20));
        assert!(blocks(&dense, Standard));
    }

    #[test]
    fn stretched_words_match() {
        assert!(blocks("pooornhub", Standard));
        assert!(list().score("boobs").explicit > 0.0);
        assert_eq!(list().score("bobs burgers").explicit, 0.0);
    }
}
