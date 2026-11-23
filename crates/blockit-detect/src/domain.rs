//! URL parsing and the adult-domain blocklist.

use std::collections::HashSet;

/// Parsed adult-domain list (`lists/domains.txt` format).
#[derive(Debug, Clone, Default)]
pub struct DomainList {
    domains: HashSet<String>,
    tlds: HashSet<String>,
}

impl DomainList {
    /// The list shipped inside the binary.
    pub fn builtin() -> Self {
        Self::parse(include_str!("../lists/domains.txt"))
    }

    /// Parse a list. Bad lines are skipped (an update with one typo must not
    /// switch the whole list off).
    pub fn parse(text: &str) -> Self {
        let mut list = DomainList::default();
        for line in text.lines() {
            let line = line.trim().trim_end_matches('.').to_ascii_lowercase();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(tld) = line.strip_prefix('.') {
                if is_label(tld) {
                    list.tlds.insert(tld.to_string());
                }
            } else if line.split('.').count() >= 2 && line.split('.').all(is_label) {
                list.domains.insert(line);
            }
        }
        list
    }

    pub fn len(&self) -> usize {
        self.domains.len() + self.tlds.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// True if `host` or any parent domain is listed, or its TLD is.
    pub fn is_blocked(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        if let Some((_, tld)) = host.rsplit_once('.')
            && self.tlds.contains(tld)
        {
            return true;
        }
        let mut rest = host.as_str();
        loop {
            if self.domains.contains(rest) {
                return true;
            }
            match rest.split_once('.') {
                Some((_, parent)) if parent.contains('.') => rest = parent,
                _ => return false,
            }
        }
    }
}

fn is_label(s: &str) -> bool {
    !s.is_empty() && s.len() <= 63 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A browser address-bar value, split up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrl {
    /// Lower-case host without port or trailing dot.
    pub host: String,
    /// Path + query + fragment, percent-decoded, `+` as space. Scored as text
    /// (search queries, `/r/nsfw`, `/tags/...`).
    pub rest: String,
}

/// Parse what a browser address bar shows. Chromium hides the scheme
/// (`example.com/page`), so it's optional. Returns `None` for text that isn't
/// a web address (what the user is typing, `about:`, `chrome://` pages).
pub fn parse_url(input: &str) -> Option<ParsedUrl> {
    let s = input.trim();
    if s.is_empty() || s.contains(char::is_whitespace) {
        return None;
    }
    let s = match s.split_once("://") {
        Some((scheme, rest)) => {
            let scheme = scheme.to_ascii_lowercase();
            if scheme != "http" && scheme != "https" {
                return None;
            }
            rest
        }
        None => s,
    };
    let end = s.find(['/', '?', '#']).unwrap_or(s.len());
    let (authority, rest) = s.split_at(end);
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if authority.starts_with('[') {
        return None; // IPv6 literal: no domain to check
    } else {
        authority.split(':').next().unwrap_or("")
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if !host.contains('.') || !host.split('.').all(is_label) {
        return None;
    }
    Some(ParsedUrl {
        host,
        rest: percent_decode(rest),
    })
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                let hex = std::str::from_utf8(&b[i + 1..i + 3]).ok();
                match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(v) => {
                        out.push(v);
                        i += 3;
                        continue;
                    }
                    None => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_list_parses() {
        let l = DomainList::builtin();
        assert!(l.len() > 80);
    }

    #[test]
    fn blocks_domains_subdomains_and_tlds() {
        let l = DomainList::builtin();
        assert!(l.is_blocked("pornhub.com"));
        assert!(l.is_blocked("www.PornHub.com."));
        assert!(l.is_blocked("de.xhamster.com"));
        assert!(l.is_blocked("anything.xxx"));
        assert!(l.is_blocked("rule34.paheal.net"));
        assert!(!l.is_blocked("paheal.net"));
        assert!(!l.is_blocked("notpornhub.com"));
        assert!(!l.is_blocked("pornhub.com.evil.net"));
        assert!(!l.is_blocked("google.com"));
        assert!(!l.is_blocked("com"));
    }

    #[test]
    fn parse_skips_bad_lines() {
        let l = DomainList::parse("good.com\nbad domain.com\n.\nx\n.ok\n# c");
        assert!(l.is_blocked("good.com"));
        assert!(l.is_blocked("a.ok"));
        assert_eq!(l.len(), 2);
    }

    #[test]
    fn parses_address_bar_values() {
        let u = parse_url("https://user@WWW.Example.com:8080/a%20b?q=hot+stuff#x").unwrap();
        assert_eq!(u.host, "www.example.com");
        assert_eq!(u.rest, "/a b?q=hot stuff#x");
        let u = parse_url("example.com/page").unwrap();
        assert_eq!(u.host, "example.com");
        assert_eq!(parse_url("example.com").unwrap().rest, "");
        assert_eq!(parse_url("what i am typing"), None);
        assert_eq!(parse_url("chrome://settings"), None);
        assert_eq!(parse_url("about:blank"), None);
        assert_eq!(parse_url("localhost:3000"), None);
        assert_eq!(parse_url("http://[::1]/"), None);
        assert_eq!(
            parse_url("a.com/%zz%4"),
            Some(ParsedUrl {
                host: "a.com".into(),
                rest: "/%zz%4".into()
            })
        );
    }
}
