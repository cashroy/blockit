//! Context checks: stages A–C of the detection cascade (process + title,
//! browser URL, UI Automation text). Pure: the agent feeds it
//! [`ForegroundInfo`] and text; hysteresis and the overlay come in S3.

use crate::blur::{BlurList, TextDecision, decide};
use crate::domain::{DomainList, parse_url};
use crate::text::{TermList, TextVerdict};
use blockit_core::config::{Allowlist, Strictness};
use blockit_core::event::{Category, Source};
use blockit_core::platform::ForegroundInfo;

/// One positive signal from a context stage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    pub category: Category,
    pub source: Source,
    /// Text score, or `f32::INFINITY` for a blocklisted domain.
    pub score: f32,
}

/// What the page/app text of a window gets (stage C, S16b).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TextCheck {
    Clean,
    /// A few blurrable words: cover just those words.
    Blur,
    /// Block the window.
    Block(Hit),
}

impl TextCheck {
    pub fn hit(self) -> Option<Hit> {
        match self {
            TextCheck::Block(h) => Some(h),
            _ => None,
        }
    }
}

/// Settings that decide what counts (from the effective config).
#[derive(Debug, Clone, Copy)]
pub struct Policy<'a> {
    pub strictness: Strictness,
    pub allowlist: &'a Allowlist,
}

/// Executables we read the address bar of (Windows `.exe` names, then the
/// macOS executable names).
pub const BROWSERS: &[&str] = &[
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "brave.exe",
    "opera.exe",
    "opera_gx.exe",
    "vivaldi.exe",
    "chromium.exe",
    "librewolf.exe",
    "waterfox.exe",
    "floorp.exe",
    "zen.exe",
    "arc.exe",
    "thorium.exe",
    "yandex.exe",
    // macOS: the executable's file name inside the .app bundle.
    "Google Chrome",
    "Safari",
    "firefox",
    "Microsoft Edge",
    "Brave Browser",
    "Arc",
    "Opera",
    "Vivaldi",
    "Chromium",
    "LibreWolf",
    "Zen",
    "Orion",
];

pub fn is_browser(exe: &str) -> bool {
    BROWSERS.iter().any(|b| b.eq_ignore_ascii_case(exe))
}

/// Text scorer + domain list. Build once, share for the agent's lifetime.
#[derive(Debug, Clone)]
pub struct ContextChecker {
    pub terms: TermList,
    pub domains: DomainList,
    pub blur: BlurList,
}

impl Default for ContextChecker {
    fn default() -> Self {
        Self::builtin()
    }
}

impl ContextChecker {
    pub fn builtin() -> Self {
        Self {
            terms: TermList::builtin(),
            domains: DomainList::builtin(),
            blur: BlurList::builtin(),
        }
    }

    fn text_hit(&self, text: &str, s: Strictness, source: Source) -> Option<Hit> {
        match self.terms.score(text).verdict(s) {
            TextVerdict::Clean => None,
            TextVerdict::Explicit(score) => Some(Hit {
                category: Category::ExplicitText,
                source,
                score,
            }),
            TextVerdict::Suggestive(score) => Some(Hit {
                category: Category::Suggestive,
                source,
                score,
            }),
        }
    }

    /// Stage B: address-bar URL. Blocklisted domains block at every
    /// strictness and can't be allowlisted. Otherwise the host words and
    /// path/query (search terms) are scored, unless the domain is allowlisted.
    pub fn check_url(&self, url: &str, p: Policy<'_>) -> Option<Hit> {
        let u = parse_url(url)?;
        if self.domains.is_blocked(&u.host) {
            return Some(Hit {
                category: Category::AdultDomain,
                source: Source::BrowserUrl,
                score: f32::INFINITY,
            });
        }
        if p.allowlist.allows_domain(&u.host) {
            return None;
        }
        let text = format!("{} {}", u.host, u.rest);
        self.text_hit(&text, p.strictness, Source::BrowserUrl)
            .map(|h| Hit {
                category: if self.terms.score(&u.host).verdict(p.strictness) != TextVerdict::Clean {
                    Category::AdultDomain
                } else {
                    h.category
                },
                ..h
            })
    }

    /// True when text/pixel checks must be skipped for this window: the app
    /// or the page's domain is allowlisted.
    pub fn allowlisted(&self, fg: &ForegroundInfo, p: Policy<'_>) -> bool {
        p.allowlist.allows_app(&fg.exe)
            || fg.url.as_deref().and_then(parse_url).is_some_and(|u| {
                !self.domains.is_blocked(&u.host) && p.allowlist.allows_domain(&u.host)
            })
    }

    /// Stages A + B: everything known from the window itself. Cheap; run on
    /// every focus/title/URL change.
    pub fn check_foreground(&self, fg: &ForegroundInfo, p: Policy<'_>) -> Option<Hit> {
        // A blocklisted domain blocks even in an allowlisted app.
        if let Some(url) = &fg.url
            && let Some(hit) = self.check_url(url, p)
            && (hit.category == Category::AdultDomain || !self.allowlisted(fg, p))
        {
            return Some(hit);
        }
        if self.allowlisted(fg, p) {
            return None;
        }
        let stem = fg.exe.rsplit_once('.').map_or(fg.exe.as_str(), |(s, _)| s);
        if let Some(hit) = self.text_hit(stem, p.strictness, Source::Process) {
            return Some(hit);
        }
        self.text_hit(&fg.title, p.strictness, Source::WindowTitle)
    }

    /// Stage C: visible text of the window (UI Automation). Run after
    /// [`check_foreground`](Self::check_foreground) came back clean.
    /// A few blurrable words give [`TextCheck::Blur`] instead of a block
    /// (see [`crate::blur::decide`]).
    pub fn check_text(&self, fg: &ForegroundInfo, text: &str, p: Policy<'_>) -> TextCheck {
        if self.allowlisted(fg, p) {
            return TextCheck::Clean;
        }
        match decide(&self.terms, &self.blur, text, p.strictness) {
            TextDecision::Clean => TextCheck::Clean,
            TextDecision::Blur => TextCheck::Blur,
            TextDecision::Block(_) => self
                .text_hit(text, p.strictness, Source::UiaText)
                .map_or(TextCheck::Clean, TextCheck::Block),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fg(exe: &str, title: &str, url: Option<&str>) -> ForegroundInfo {
        ForegroundInfo {
            exe: exe.into(),
            title: title.into(),
            url: url.map(Into::into),
            ..ForegroundInfo::default()
        }
    }

    fn policy(a: &Allowlist) -> Policy<'_> {
        Policy {
            strictness: Strictness::Standard,
            allowlist: a,
        }
    }

    #[test]
    fn blocklisted_domain_beats_every_allowlist() {
        let c = ContextChecker::builtin();
        let a = Allowlist {
            apps: vec!["chrome.exe".into()],
            domains: vec!["pornhub.com".into()],
        };
        let p = Policy {
            strictness: Strictness::Relaxed,
            allowlist: &a,
        };
        let hit = c
            .check_foreground(&fg("chrome.exe", "Home", Some("www.pornhub.com/view")), p)
            .unwrap();
        assert_eq!(hit.category, Category::AdultDomain);
        assert_eq!(hit.source, Source::BrowserUrl);
    }

    #[test]
    fn search_queries_and_host_words_count() {
        let c = ContextChecker::builtin();
        let a = Allowlist::default();
        let h = c
            .check_url(
                "https://www.google.com/search?q=free+porn+videos",
                policy(&a),
            )
            .unwrap();
        assert_eq!(h.category, Category::ExplicitText);
        let h = c
            .check_url("https://best-freepornstar-site.net/", policy(&a))
            .unwrap();
        assert_eq!(h.category, Category::AdultDomain);
        assert!(
            c.check_url("https://www.reddit.com/r/nsfw/", policy(&a))
                .is_some()
        );
        assert!(
            c.check_url("https://www.google.com/search?q=essex+weather", policy(&a))
                .is_none()
        );
    }

    #[test]
    fn allowlisted_domain_skips_text_checks() {
        let c = ContextChecker::builtin();
        let a = Allowlist {
            apps: vec![],
            domains: vec!["nhs.uk".into()],
        };
        let w = fg(
            "chrome.exe",
            "penis vagina anatomy",
            Some("www.nhs.uk/conditions/x"),
        );
        assert!(c.allowlisted(&w, policy(&a)));
        assert!(c.check_text(&w, "nude naked pussy cumshot", policy(&a)) == TextCheck::Clean);
    }

    #[test]
    fn allowlisted_app_skips_title() {
        let c = ContextChecker::builtin();
        let a = Allowlist {
            apps: vec!["blender.exe".into()],
            domains: vec![],
        };
        assert!(
            c.check_foreground(
                &fg("Blender.exe", "nude figure study gangbang", None),
                policy(&a)
            )
            .is_none()
        );
        assert!(
            c.check_foreground(&fg("vlc.exe", "gangbang.mp4 - VLC", None), policy(&a))
                .is_some()
        );
    }

    #[test]
    fn title_and_process_stages() {
        let c = ContextChecker::builtin();
        let a = Allowlist::default();
        let h = c
            .check_foreground(
                &fg("PornPlayer.exe", "Player", None),
                Policy {
                    strictness: Strictness::Strict,
                    allowlist: &a,
                },
            )
            .unwrap();
        assert_eq!(h.source, Source::Process);
        let h = c
            .check_foreground(&fg("Telegram.exe", "xvideos clip", None), policy(&a))
            .unwrap();
        assert_eq!(h.source, Source::WindowTitle);
        assert!(
            c.check_foreground(
                &fg("chrome.exe", "Inbox - Gmail", Some("mail.google.com/mail")),
                policy(&a)
            )
            .is_none()
        );
    }

    #[test]
    fn browsers() {
        assert!(is_browser("Chrome.exe"));
        assert!(is_browser("msedge.exe"));
        assert!(!is_browser("explorer.exe"));
    }
}
