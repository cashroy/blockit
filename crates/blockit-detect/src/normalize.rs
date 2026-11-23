//! Text normalisation for the text scorer.
//!
//! Turns any text (window title, URL, page text, OCR) into a stream of
//! lower-case tokens with the usual evasion tricks undone:
//!
//! - look-alike letters: full-width (`ｐｏｒｎ`), maths bold/italic (`𝐩𝐨𝐫𝐧`),
//!   circled (`ⓟ`), Cyrillic/Greek homoglyphs (`рorn`), accents (`pórn`);
//! - invisible characters (zero-width space, soft hyphen) are dropped;
//! - leetspeak inside words: `p0rn`, `s3x`, `$ex`, `pr0n`;
//! - separators inside words: `p.o.r.n`, `p-o-r-n`, `p o r n`;
//! - stretched letters: `pooorn` (see [`Token::squeezed`]).
//!
//! Term lists go through the same function, so list entries and screen text
//! always meet in the same canonical form.

/// One normalised token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub text: String,
    /// Set when the token had a letter repeated 3+ times (`pooorn`): the token
    /// with every repeated run collapsed to one letter (`porn`). Only such
    /// tokens are squeezed, so ordinary double letters (`boobs`, `ass`) never
    /// collide with other words.
    pub squeezed: Option<String>,
}

/// Normalise and tokenise `input`.
pub fn tokenize(input: &str) -> Vec<Token> {
    let mut words: Vec<String> = Vec::new();
    let mut chunk: Vec<char> = Vec::new();
    for c in input.chars().chain(std::iter::once(' ')) {
        if is_invisible(c) {
            continue;
        }
        if c.is_whitespace() {
            if !chunk.is_empty() {
                split_chunk(&chunk, &mut words);
                chunk.clear();
            }
            continue;
        }
        fold_char(c, &mut chunk);
    }
    join_letter_runs(words)
        .into_iter()
        .map(make_token)
        .collect()
}

fn make_token(text: String) -> Token {
    let mut run = 1;
    let mut stretched = false;
    let mut prev = None;
    for c in text.chars() {
        if Some(c) == prev {
            run += 1;
            if run >= 3 {
                stretched = true;
            }
        } else {
            run = 1;
        }
        prev = Some(c);
    }
    if stretched && text.chars().all(|c| c == 'x') {
        return Token {
            text: "xxx".into(),
            squeezed: None,
        };
    }
    let squeezed = stretched.then(|| {
        let mut s = String::with_capacity(text.len());
        let mut last = None;
        for c in text.chars() {
            if Some(c) != last {
                s.push(c);
            }
            last = Some(c);
        }
        s
    });
    Token { text, squeezed }
}

/// Zero-width and formatting characters used to split words invisibly.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}' | '\u{200B}'..='\u{200F}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}' | '\u{034F}'
    )
}

fn fold_char(c: char, out: &mut Vec<char>) {
    let c = confusable(c);
    for l in c.to_lowercase() {
        out.push(deaccent(l));
    }
}

/// Map look-alike characters to ASCII.
fn confusable(c: char) -> char {
    let cp = c as u32;
    match cp {
        // Full-width ASCII.
        0xFF01..=0xFF5E => char::from_u32(cp - 0xFEE0).unwrap_or(c),
        // Mathematical alphanumeric letters: 52-letter blocks (A-Z, a-z).
        0x1D400..=0x1D6A3 => {
            let off = ((cp - 0x1D400) % 52) as u8;
            if off < 26 {
                (b'a' + off) as char
            } else {
                (b'a' + off - 26) as char
            }
        }
        // Mathematical digits.
        0x1D7CE..=0x1D7FF => (b'0' + ((cp - 0x1D7CE) % 10) as u8) as char,
        // Circled letters.
        0x24B6..=0x24CF => (b'a' + (cp - 0x24B6) as u8) as char,
        0x24D0..=0x24E9 => (b'a' + (cp - 0x24D0) as u8) as char,
        _ => match c {
            // Cyrillic homoglyphs.
            'а' | 'А' => 'a',
            'В' | 'в' => 'b',
            'е' | 'Е' | 'ё' | 'Ё' => 'e',
            'К' | 'к' => 'k',
            'М' | 'м' => 'm',
            'Н' | 'н' => 'h',
            'о' | 'О' => 'o',
            'р' | 'Р' => 'p',
            'с' | 'С' => 'c',
            'Т' | 'т' => 't',
            'у' | 'У' => 'y',
            'х' | 'Х' => 'x',
            'і' | 'І' => 'i',
            'ј' | 'Ј' => 'j',
            'ѕ' | 'Ѕ' => 's',
            // Greek homoglyphs.
            'α' | 'Α' => 'a',
            'Β' | 'β' => 'b',
            'ε' | 'Ε' => 'e',
            'Η' => 'h',
            'ι' | 'Ι' => 'i',
            'Κ' | 'κ' => 'k',
            'Μ' => 'm',
            'ν' | 'Ν' => 'n',
            'ο' | 'Ο' | 'σ' => 'o',
            'ρ' | 'Ρ' => 'p',
            'τ' | 'Τ' => 't',
            'υ' | 'Υ' => 'y',
            'χ' | 'Χ' => 'x',
            'Ζ' => 'z',
            _ => c,
        },
    }
}

fn deaccent(c: char) -> char {
    match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
        'ç' | 'ć' | 'č' => 'c',
        'ď' => 'd',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => 'e',
        'ì' | 'í' | 'î' | 'ï' | 'ī' | 'į' | 'ı' => 'i',
        'ł' => 'l',
        'ñ' | 'ń' | 'ň' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' => 'o',
        'ŕ' | 'ř' => 'r',
        'ś' | 'š' | 'ş' => 's',
        'ť' | 'ţ' => 't',
        'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' => 'u',
        'ý' | 'ÿ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        _ => c,
    }
}

fn leet(c: char) -> Option<char> {
    Some(match c {
        '0' => 'o',
        '1' => 'i',
        '3' => 'e',
        '4' => 'a',
        '5' => 's',
        '7' => 't',
        _ => return None,
    })
}

/// Undo leetspeak in one whitespace-free chunk, then split it on
/// non-alphanumeric characters.
fn split_chunk(chunk: &[char], words: &mut Vec<String>) {
    let has_letter = chunk.iter().any(|c| c.is_alphabetic());
    let alpha = |i: usize| chunk.get(i).is_some_and(|c| c.is_alphabetic());
    let mut cur = String::new();
    for (i, &c) in chunk.iter().enumerate() {
        let prev = i.checked_sub(1).is_some_and(alpha);
        let next = alpha(i + 1);
        let mapped = if !has_letter {
            c
        } else if let Some(l) = leet(c).filter(|_| prev || next) {
            l
        } else {
            match c {
                '@' if next => 'a',
                '$' if next => 's',
                '!' if prev && next => 'i',
                _ => c,
            }
        };
        if mapped.is_alphanumeric() {
            cur.push(mapped);
        } else if !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
}

/// `p o r n` / `p.o.r.n` → `porn`: runs of 3+ single letters are joined.
fn join_letter_runs(words: Vec<String>) -> Vec<String> {
    let single = |w: &String| {
        let mut it = w.chars();
        matches!((it.next(), it.next()), (Some(c), None) if c.is_alphabetic())
    };
    let mut out = Vec::with_capacity(words.len());
    let mut run: Vec<String> = Vec::new();
    let flush = |run: &mut Vec<String>, out: &mut Vec<String>| {
        if run.len() >= 3 {
            out.push(run.concat());
            run.clear();
        } else {
            out.append(run);
        }
    };
    for w in words {
        if single(&w) {
            run.push(w);
        } else {
            flush(&mut run, &mut out);
            out.push(w);
        }
    }
    flush(&mut run, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &str) -> Vec<String> {
        tokenize(s).into_iter().map(|t| t.text).collect()
    }

    #[test]
    fn lowercases_and_splits() {
        assert_eq!(
            words("Hello, World! foo-bar"),
            ["hello", "world", "foo", "bar"]
        );
        assert_eq!(
            words("www.Example.com/path"),
            ["www", "example", "com", "path"]
        );
    }

    #[test]
    fn undoes_leet() {
        assert_eq!(words("p0rn s3x $ex pr0n"), ["porn", "sex", "sex", "pron"]);
        // Plain numbers and trailing punctuation are left alone.
        assert_eq!(words("2024 $5 wow!"), ["2024", "5", "wow"]);
    }

    #[test]
    fn joins_spaced_letters() {
        assert_eq!(words("p o r n here"), ["porn", "here"]);
        assert_eq!(words("p.o.r.n"), ["porn"]);
        assert_eq!(words("a b test"), ["a", "b", "test"]);
    }

    #[test]
    fn folds_lookalikes_and_invisibles() {
        assert_eq!(words("ｐｏｒｎ"), ["porn"]);
        assert_eq!(words("𝐩𝐨𝐫𝐧"), ["porn"]);
        assert_eq!(words("ⓟⓞⓡⓝ"), ["porn"]);
        assert_eq!(words("\u{0440}\u{043E}rn"), ["porn"]); // Cyrillic р + о
        assert_eq!(words("pórn"), ["porn"]);
        assert_eq!(words("p\u{200B}orn"), ["porn"]);
    }

    #[test]
    fn squeezes_only_stretched_words() {
        let t = tokenize("pooorn boobs");
        assert_eq!(t[0].squeezed.as_deref(), Some("porn"));
        assert_eq!(t[1].squeezed, None);
        assert_eq!(words("XXXXX"), ["xxx"]);
    }
}
