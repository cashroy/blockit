//! Supabase sync (S13), the OS-independent half: the sealed credentials
//! file, which local records become partner-visible events, and what a
//! remote command does to the config. The thread that talks to Supabase is
//! `win::cloud`.
//!
//! Privacy: only [`blockit_cloud::report::EventRow`] leaves the device
//! (kind, short detail word, category, exe name, optional domain, count,
//! time). Blocks are sent only while `reporting.send_block_counts` is on,
//! domains only with `reporting.include_domains`.

use crate::state::Record;
use blockit_cloud::command::Action;
use blockit_cloud::report::{EventRow, app_name, rfc3339};
use blockit_core::config::{AUTHOR_MAX_CHARS, Config, QUOTE_MAX_CHARS, Quote, VerseRef};
use blockit_core::platform::SecretStore;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const CREDS_FILE: &str = "cloud.dat";
const CREDS_MAGIC: &[u8; 8] = b"BLOCKITC";

/// What the device needs to be itself online. Sealed with the service
/// account's DPAPI key (SYSTEM only), like `config.dat`.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Creds {
    pub user_id: Option<Uuid>,
    pub refresh_token: String,
    pub device_id: Option<Uuid>,
    /// Ed25519 seed, base64 (the device key; public half on the server).
    pub key_seed: String,
    /// Records up to this time (Unix ms) were uploaded.
    pub event_cursor_ms: i64,
    /// The refresh token was refused: the device must register again.
    pub lost: bool,
    /// S15: the verse switch and mode last told to the server.
    pub verses_synced: Option<bool>,
    pub mode_synced: Option<String>,
}

impl std::fmt::Debug for Creds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Creds")
            .field("user_id", &self.user_id)
            .field("device_id", &self.device_id)
            .field("event_cursor_ms", &self.event_cursor_ms)
            .field("lost", &self.lost)
            .finish_non_exhaustive()
    }
}

pub fn creds_path(data: &Path) -> PathBuf {
    data.join(CREDS_FILE)
}

pub fn load_creds<S: SecretStore>(data: &Path, store: &S) -> Option<Creds> {
    let bytes = std::fs::read(creds_path(data)).ok()?;
    let sealed = bytes.strip_prefix(CREDS_MAGIC)?;
    let plain = zeroize::Zeroizing::new(store.unseal(sealed).ok()?);
    serde_json::from_slice(&plain).ok()
}

pub fn save_creds<S: SecretStore>(data: &Path, store: &S, c: &Creds) -> std::io::Result<()> {
    let json = zeroize::Zeroizing::new(serde_json::to_vec(c).map_err(std::io::Error::other)?);
    let sealed = store
        .seal(&json)
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    let mut bytes = CREDS_MAGIC.to_vec();
    bytes.extend_from_slice(&sealed);
    crate::state::write_atomic(&creds_path(data), &bytes)
}

/// A bare host the server accepts (lowercase `[a-z0-9.-]`, at most 253
/// bytes), or nothing.
pub fn clean_domain(d: &str) -> Option<String> {
    let ok = !d.is_empty()
        && d.len() <= 253
        && d.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-.".contains(&b));
    ok.then(|| d.to_string())
}

/// S25: the site sent with an unblock request. The parent needs it to
/// decide, so Parent mode always sends it; otherwise only with
/// `reporting.include_domains`, like block events.
pub fn request_domain(config: &Config, domain: Option<&str>) -> Option<String> {
    let wanted = config.mode == blockit_core::config::Mode::Parent || config.reporting.include_domains;
    domain.filter(|_| wanted).and_then(clean_domain)
}

/// The partner-visible event for a local record, if any.
pub fn to_event(r: &Record, config: &Config, device: Uuid) -> Option<EventRow> {
    let row = |kind: &'static str, detail: Option<&str>| EventRow {
        device_id: device,
        kind,
        detail: detail.map(str::to_string),
        category: None,
        app_name: None,
        domain: None,
        count: 1,
        occurred_at: rfc3339(r.at_ms()),
    };
    Some(match r {
        Record::Block { event, .. } => {
            if !config.reporting.send_block_counts {
                return None;
            }
            EventRow {
                category: Some(event.category),
                app_name: app_name(&event.app),
                domain: event
                    .domain
                    .as_deref()
                    .filter(|_| config.reporting.include_domains)
                    .and_then(clean_domain),
                ..row("block", None)
            }
        }
        Record::ServiceStart { clean, .. } => row(
            "service_start",
            Some(match clean {
                Some(false) => "unclean",
                _ => "clean",
            }),
        ),
        Record::ServiceStop { reason, .. } => {
            let d = match reason.as_deref() {
                Some("shutdown") => "shutdown",
                Some("uninstall") | Some("update") => return None, // uninstall_started says it
                _ => "stop",
            };
            row("service_stop", Some(d))
        }
        Record::Suspend { .. } => row("service_stop", Some("sleep")),
        Record::Wake { .. } => row("service_start", Some("wake")),
        Record::ServiceGap { .. } => row("tamper", Some("service_gap")),
        Record::UninstallStarted { upgrade, .. } => {
            if *upgrade {
                return None;
            }
            row("uninstall_started", None)
        }
        Record::UninstallRefused { .. } => row("uninstall_refused", None),
        Record::Paused { .. } => row("paused", None),
        Record::Resumed { .. } => row("resumed", None),
        Record::ProtectionRestored { part, .. } => {
            let d = match part.as_str() {
                "hosts" | "browser_policies" | "dns" => part.as_str(),
                _ => "other",
            };
            row("protection_off", Some(d))
        }
        Record::SettingsChanged { sections, .. } => {
            let words: Vec<&str> = sections
                .iter()
                .map(String::as_str)
                .filter(|s| !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
                .take(8)
                .collect();
            row("settings_changed", (!words.is_empty()).then(|| words.join(",")).as_deref())
        }
        Record::PasswordChanged { .. } => row("password_changed", None),
        Record::PasswordReset { .. } => row("password_reset", None),
        Record::RemoteOff { .. } => row("remote_off", None),
        Record::UpdateRequested { version, .. } => row("update_requested", Some(version.as_str())),
        // Only when the owner lets partners know (count and time only).
        Record::Struggling { .. } => {
            if !config.content.struggling_notice {
                return None;
            }
            row("struggling", None)
        }
        // S17c: "This is wrong" used (app name only). `ask`: the partner
        // was asked too (that request pushes; this one only counts).
        Record::FalseBlockReport { app, ask, nth, .. } => EventRow {
            app_name: app_name(app),
            count: (*nth).clamp(1, 100),
            ..row("marked_wrong", Some(if *ask { "ask" } else { "tell" }))
        },
        Record::AgentExit { .. }
        | Record::UnblockRequest { .. }
        | Record::PasswordSet { .. }
        | Record::UnlockFailed { .. }
        | Record::UninstallApproved { .. }
        | Record::RemoteCommand { .. } => return None,
    })
}

/// A partner quote row (`quotes`), as the device reads it.
#[derive(Debug, Clone, Deserialize)]
pub struct QuoteRow {
    pub partner_id: Uuid,
    pub text: String,
    pub author: String,
}

/// A partner verse pick (`verse_picks`): a reference only.
#[derive(Debug, Clone, Deserialize)]
pub struct VerseRow {
    pub partner_id: Uuid,
    pub book: String,
    pub chapter: u16,
    pub verse_start: u16,
    pub verse_end: Option<u16>,
}

/// S15b: the person's built-in pack choice (`people` row).
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct PackRow {
    #[serde(default)]
    pub pack_off: bool,
    #[serde(default)]
    pub pack_hidden: Vec<String>,
}

impl PackRow {
    /// Sorted, de-duplicated and checked; `None` when the server's list
    /// isn't valid (then the local choice stays).
    pub fn clean(&self) -> Option<(bool, Vec<String>)> {
        let mut h = self.pack_hidden.clone();
        h.sort_unstable();
        h.dedup();
        blockit_core::config::valid_pack_hidden(&h).then_some((self.pack_off, h))
    }
}

/// Partner content for the config cache: each item names its partner (by
/// the name in the partner list). Items too long for the card, unknown
/// books and rows from someone no longer paired are dropped.
pub fn content_from_rows(
    quotes: &[QuoteRow],
    verses: &[VerseRow],
    partners: &[blockit_core::config::Partner],
) -> (Vec<Quote>, Vec<VerseRef>) {
    let name = |id: Uuid| {
        partners
            .iter()
            .find(|p| p.user_id == id)
            .map(|p| p.display_name.clone())
    };
    let q = quotes
        .iter()
        .filter_map(|r| {
            let by = name(r.partner_id)?;
            let text = r.text.trim();
            (!text.is_empty() && text.chars().count() <= QUOTE_MAX_CHARS).then(|| Quote {
                text: text.to_string(),
                author: r.author.trim().chars().take(AUTHOR_MAX_CHARS).collect(),
                by: Some(by),
            })
        })
        .take(1000)
        .collect();
    let v = verses
        .iter()
        .filter_map(|r| {
            let v = VerseRef {
                book: r.book.clone(),
                chapter: r.chapter,
                start: r.verse_start,
                end: r.verse_end,
                by: Some(name(r.partner_id)?),
            };
            v.valid().then_some(v)
        })
        .take(1000)
        .collect();
    (q, v)
}

/// The weekly partner summary (S15): the 7 local days before `today`.
/// Counts only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WeeklySummary {
    pub p_week_end: String,
    pub p_blocks: u32,
    pub p_sites: u32,
    pub p_images: u32,
    pub p_text: u32,
    pub p_pauses: u32,
    pub p_struggling: u32,
    pub p_streak_days: u32,
    pub p_best_days: u32,
    /// S17c: "This is wrong" uses this week.
    pub p_wrong: u32,
}

/// Is a summary due, and what does it say? `None` = not yet. The first one
/// goes out a week after counting started, then every 7 days.
pub fn weekly_summary(s: &blockit_core::stats::Streaks, today: i32) -> Option<(i32, WeeklySummary)> {
    let last = s.summary_day.or(s.start_day)?;
    if today - last < 7 {
        return None;
    }
    let end = today - 1;
    let w = s.sum(end, 7);
    Some((
        end,
        WeeklySummary {
            p_week_end: civil_from_days(end),
            p_blocks: w.blocks,
            p_sites: w.sites,
            p_images: w.images,
            p_text: w.text,
            p_pauses: w.pauses,
            p_struggling: w.struggling,
            p_streak_days: s.current_days(today),
            p_best_days: s.best(today),
            p_wrong: w.wrong,
        },
    ))
}

/// `YYYY-MM-DD` for a day number (inverse of `days_from_civil`).
pub fn civil_from_days(z: i32) -> String {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{:02}-{:02}", if m <= 2 { y + 1 } else { y }, m, d)
}

/// Records newer than `after_ms` from the event log and its rotated copy,
/// oldest first.
pub fn records_after(log: &Path, after_ms: i64) -> Vec<Record> {
    let mut out = Vec::new();
    for p in [log.with_extension("1.jsonl"), log.to_path_buf()] {
        let Ok(text) = std::fs::read_to_string(&p) else {
            continue;
        };
        out.extend(
            text.lines()
                .filter_map(|l| serde_json::from_str::<Record>(l).ok())
                .filter(|r| r.at_ms() > after_ms),
        );
    }
    out.sort_by_key(Record::at_ms);
    out
}

/// Was the last record before this start a clean stop?
pub fn last_stop_was_clean(log: &Path) -> Option<bool> {
    let last = std::fs::read_to_string(log)
        .ok()?
        .lines()
        .rev()
        .find_map(|l| serde_json::from_str::<Record>(l).ok())?;
    Some(matches!(last, Record::ServiceStop { .. }))
}

/// What a remote command changes in the config (pause/resume and the
/// unblock decisions don't touch it). Returns the config sections changed.
pub fn apply_to_config(a: &Action, c: &mut Config) -> Vec<&'static str> {
    match a {
        Action::SetStrictness(s) => {
            c.strictness = *s;
            vec!["strictness"]
        }
        Action::AddAllow { app, domain } => {
            c.allowlist.apps.extend(app.clone());
            c.allowlist.domains.extend(domain.clone());
            c.normalize();
            vec!["allowlist"]
        }
        Action::UninstallToken(t) => {
            c.remote.uninstall_token = Some(t.clone());
            vec![]
        }
        Action::ResetPassword(t) => {
            c.security.password_hash = Some(t.hash.clone());
            vec![]
        }
        Action::SetWrongPolicy(w) => {
            c.wrong = w.clamped();
            vec!["wrong"]
        }
        Action::SetAllowYoutube(on) => {
            c.protection.allow_youtube = *on;
            vec!["protection"]
        }
        Action::Pause { .. }
        | Action::Resume
        | Action::ApproveUnblock { .. }
        | Action::DenyUnblock { .. }
        | Action::ApproveUpdate { .. } => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blockit_core::event::{Action as Act, BlockEvent, Category, Source};

    fn block(at: i64, domain: Option<&str>) -> Record {
        Record::Block {
            session: 1,
            event: BlockEvent {
                at_ms: at,
                category: Category::AdultDomain,
                source: Source::BrowserUrl,
                action: Act::BlockCard,
                app: "chrome.exe".into(),
                domain: domain.map(str::to_string),
            },
        }
    }

    #[test]
    fn blocks_follow_reporting_settings() {
        let d = Uuid::nil();
        let mut c = Config::default();
        let e = to_event(&block(5, Some("example.org")), &c, d).unwrap();
        assert_eq!(e.kind, "block");
        assert_eq!(e.app_name.as_deref(), Some("chrome.exe"));
        assert_eq!(e.domain, None, "domains off by default");
        c.reporting.include_domains = true;
        let e = to_event(&block(5, Some("example.org")), &c, d).unwrap();
        assert_eq!(e.domain.as_deref(), Some("example.org"));
        assert_eq!(to_event(&block(5, Some("https://x.org/a?q")), &c, d).unwrap().domain, None);
        c.reporting.send_block_counts = false;
        assert!(to_event(&block(5, None), &c, d).is_none());
    }

    #[test]
    fn unblock_request_domain_s25() {
        let mut c = Config::default();
        assert_eq!(request_domain(&c, Some("tube.example")), None, "self mode, domains off");
        c.reporting.include_domains = true;
        assert_eq!(request_domain(&c, Some("tube.example")).as_deref(), Some("tube.example"));
        let mut p = Config::default_for(blockit_core::config::Mode::Parent);
        p.reporting.include_domains = false;
        assert_eq!(request_domain(&p, Some("tube.example")).as_deref(), Some("tube.example"));
        assert_eq!(request_domain(&p, Some("Tube.example/x")), None);
        assert_eq!(request_domain(&p, Some("")), None);
        assert_eq!(request_domain(&p, None), None);
    }

    #[test]
    fn service_lifecycle_details() {
        let c = Config::default();
        let d = Uuid::nil();
        let stop = |r: Option<&str>| Record::ServiceStop {
            at_ms: 1,
            reason: r.map(str::to_string),
        };
        assert_eq!(to_event(&stop(Some("shutdown")), &c, d).unwrap().detail.as_deref(), Some("shutdown"));
        assert_eq!(to_event(&stop(None), &c, d).unwrap().detail.as_deref(), Some("stop"));
        assert!(to_event(&stop(Some("uninstall")), &c, d).is_none());
        assert_eq!(to_event(&Record::Suspend { at_ms: 1 }, &c, d).unwrap().detail.as_deref(), Some("sleep"));
        let gap = Record::ServiceGap { at_ms: 1, session: 1, from_ms: 0, to_ms: 1 };
        assert_eq!(to_event(&gap, &c, d).unwrap().kind, "tamper");
        let s = Record::SettingsChanged { at_ms: 1, sections: vec!["protection".into(), "Bad Name".into()] };
        assert_eq!(to_event(&s, &c, d).unwrap().detail.as_deref(), Some("protection"));
        let e = to_event(&Record::UpdateRequested { at_ms: 1, version: "1.2.3".into() }, &c, d).unwrap();
        assert_eq!((e.kind, e.detail.as_deref()), ("update_requested", Some("1.2.3")));
        assert!(to_event(&Record::UnlockFailed { at_ms: 1, fails: 2 }, &c, d).is_none());
    }

    #[test]
    fn reads_new_records_across_rotation() {
        let dir = std::env::temp_dir().join(format!("blockit-cloud-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("events.jsonl");
        let line = |r: &Record| serde_json::to_string(r).unwrap() + "\n";
        std::fs::write(log.with_extension("1.jsonl"), line(&Record::Resumed { at_ms: 10 }) + &line(&Record::Resumed { at_ms: 20 })).unwrap();
        std::fs::write(&log, line(&Record::Resumed { at_ms: 30 }) + "garbage\n" + &line(&Record::ServiceStop { at_ms: 40, reason: None })).unwrap();
        let got: Vec<i64> = records_after(&log, 15).iter().map(Record::at_ms).collect();
        assert_eq!(got, vec![20, 30, 40]);
        assert_eq!(last_stop_was_clean(&log), Some(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn creds_round_trip_sealed() {
        let dir = std::env::temp_dir().join(format!("blockit-creds-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::state::tests::Fake;
        let c = Creds {
            user_id: Some(Uuid::from_u128(1)),
            refresh_token: "rt".into(),
            event_cursor_ms: 7,
            ..Creds::default()
        };
        save_creds(&dir, &store, &c).unwrap();
        assert_eq!(load_creds(&dir, &store), Some(c));
        assert!(!format!("{:?}", load_creds(&dir, &store)).contains("rt\""));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn struggling_follows_the_switch() {
        let mut c = Config::default();
        let r = Record::Struggling { at_ms: 1, from_card: true };
        assert_eq!(to_event(&r, &c, Uuid::nil()).unwrap().kind, "struggling");
        c.content.struggling_notice = false;
        assert!(to_event(&r, &c, Uuid::nil()).is_none());
    }

    #[test]
    fn pack_row_is_checked_s15b() {
        let r = PackRow {
            pack_off: true,
            pack_hidden: vec!["0000000b".into(), "0000000a".into(), "0000000b".into()],
        };
        assert_eq!(r.clean(), Some((true, vec!["0000000a".into(), "0000000b".into()])));
        let bad = PackRow {
            pack_off: false,
            pack_hidden: vec!["<script>".into()],
        };
        assert_eq!(bad.clean(), None);
        let row: PackRow = serde_json::from_str(r#"{"pack_off":false,"pack_hidden":[]}"#).unwrap();
        assert_eq!(row.clean(), Some((false, vec![])));
    }

    #[test]
    fn partner_content_is_checked_and_named() {
        use blockit_core::config::{Partner, PartnerRole};
        let mum = Uuid::from_u128(7);
        let partners = vec![Partner {
            user_id: mum,
            display_name: "Mum".into(),
            role: PartnerRole::Parent,
            paired_at_ms: 1,
        }];
        let q = |id, t: &str| QuoteRow { partner_id: id, text: t.into(), author: "Mum".into() };
        let quotes = vec![q(mum, " Keep going "), q(mum, &"x".repeat(201)), q(Uuid::nil(), "gone")];
        let v = |b: &str, c, s, e| VerseRow { partner_id: mum, book: b.into(), chapter: c, verse_start: s, verse_end: e };
        let verses = vec![v("1CO", 10, 13, None), v("XXX", 1, 1, None), v("PSA", 151, 1, None), v("PSA", 1, 1, Some(9))];
        let (qs, vs) = content_from_rows(&quotes, &verses, &partners);
        assert_eq!(qs.len(), 1);
        assert_eq!(qs[0].text, "Keep going");
        assert_eq!(qs[0].by.as_deref(), Some("Mum"));
        assert_eq!(vs.len(), 1);
        assert_eq!(vs[0].key(), "1CO 10:13");
    }

    #[test]
    fn weekly_summary_once_a_week() {
        use blockit_core::event::Category;
        use blockit_core::stats::{Streaks, Tally, days_from_civil};
        let d0 = days_from_civil(2026, 12, 1);
        let mut s = Streaks::default();
        s.begin(d0);
        assert!(weekly_summary(&s, d0 + 6).is_none());
        s.tally(Tally::Block(Category::ExplicitImage), d0 + 2);
        s.tally(Tally::Struggling, d0 + 3);
        let (end, w) = weekly_summary(&s, d0 + 7).unwrap();
        assert_eq!(end, d0 + 6);
        assert_eq!(w.p_week_end, "2026-12-07");
        assert_eq!((w.p_blocks, w.p_images, w.p_struggling, w.p_streak_days), (1, 1, 1, 7));
        s.summary_day = Some(end);
        assert!(weekly_summary(&s, d0 + 12).is_none());
        assert!(weekly_summary(&s, d0 + 13).is_some());
        assert_eq!(civil_from_days(0), "1970-01-01");
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), "2024-02-29");
    }

    #[test]
    fn commands_change_config() {
        let mut c = Config::default();
        assert_eq!(
            apply_to_config(&Action::AddAllow { app: Some("blender.exe".into()), domain: None }, &mut c),
            vec!["allowlist"]
        );
        assert_eq!(c.allowlist.apps, vec!["blender.exe"]);
        let t = blockit_core::config::UninstallToken { hash: "$argon2id$x".into(), expires_at_ms: 9 };
        assert_eq!(apply_to_config(&Action::SetAllowYoutube(true), &mut c), vec!["protection"]);
        assert!(c.protection.allow_youtube && c.protection.safe_search);
        apply_to_config(&Action::SetAllowYoutube(false), &mut c);
        assert!(!c.protection.allow_youtube);
        apply_to_config(&Action::ResetPassword(t.clone()), &mut c);
        assert_eq!(c.security.password_hash.as_deref(), Some("$argon2id$x"));
        apply_to_config(&Action::UninstallToken(t.clone()), &mut c);
        assert_eq!(c.remote.uninstall_token, Some(t));
    }
}
