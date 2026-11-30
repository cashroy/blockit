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
use blockit_core::config::Config;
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
                    .clone()
                    .filter(|_| config.reporting.include_domains)
                    .filter(|d| {
                        d.len() <= 253
                            && d.bytes().all(|b| {
                                b.is_ascii_lowercase() || b.is_ascii_digit() || b"-.".contains(&b)
                            })
                    }),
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
                .filter(|s| {
                    !s.is_empty()
                        && s.len() <= 32
                        && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
                })
                .take(8)
                .collect();
            row(
                "settings_changed",
                (!words.is_empty()).then(|| words.join(",")).as_deref(),
            )
        }
        Record::PasswordChanged { .. } => row("password_changed", None),
        Record::PasswordReset { .. } => row("password_reset", None),
        Record::RemoteOff { .. } => row("remote_off", None),
        Record::AgentExit { .. }
        | Record::UnblockRequest { .. }
        | Record::FalseBlockReport { .. }
        | Record::PasswordSet { .. }
        | Record::UnlockFailed { .. }
        | Record::UninstallApproved { .. }
        | Record::RemoteCommand { .. } => return None,
    })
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
        Action::Pause { .. }
        | Action::Resume
        | Action::ApproveUnblock { .. }
        | Action::DenyUnblock { .. } => vec![],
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
        assert_eq!(
            to_event(&block(5, Some("https://x.org/a?q")), &c, d)
                .unwrap()
                .domain,
            None
        );
        c.reporting.send_block_counts = false;
        assert!(to_event(&block(5, None), &c, d).is_none());
    }

    #[test]
    fn service_lifecycle_details() {
        let c = Config::default();
        let d = Uuid::nil();
        let stop = |r: Option<&str>| Record::ServiceStop {
            at_ms: 1,
            reason: r.map(str::to_string),
        };
        assert_eq!(
            to_event(&stop(Some("shutdown")), &c, d)
                .unwrap()
                .detail
                .as_deref(),
            Some("shutdown")
        );
        assert_eq!(
            to_event(&stop(None), &c, d).unwrap().detail.as_deref(),
            Some("stop")
        );
        assert!(to_event(&stop(Some("uninstall")), &c, d).is_none());
        assert_eq!(
            to_event(&Record::Suspend { at_ms: 1 }, &c, d)
                .unwrap()
                .detail
                .as_deref(),
            Some("sleep")
        );
        let gap = Record::ServiceGap {
            at_ms: 1,
            session: 1,
            from_ms: 0,
            to_ms: 1,
        };
        assert_eq!(to_event(&gap, &c, d).unwrap().kind, "tamper");
        let s = Record::SettingsChanged {
            at_ms: 1,
            sections: vec!["protection".into(), "Bad Name".into()],
        };
        assert_eq!(
            to_event(&s, &c, d).unwrap().detail.as_deref(),
            Some("protection")
        );
        assert!(to_event(&Record::UnlockFailed { at_ms: 1, fails: 2 }, &c, d).is_none());
    }

    #[test]
    fn reads_new_records_across_rotation() {
        let dir = std::env::temp_dir().join(format!("blockit-cloud-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("events.jsonl");
        let line = |r: &Record| serde_json::to_string(r).unwrap() + "\n";
        std::fs::write(
            log.with_extension("1.jsonl"),
            line(&Record::Resumed { at_ms: 10 }) + &line(&Record::Resumed { at_ms: 20 }),
        )
        .unwrap();
        std::fs::write(
            &log,
            line(&Record::Resumed { at_ms: 30 })
                + "garbage\n"
                + &line(&Record::ServiceStop {
                    at_ms: 40,
                    reason: None,
                }),
        )
        .unwrap();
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
    fn commands_change_config() {
        let mut c = Config::default();
        assert_eq!(
            apply_to_config(
                &Action::AddAllow {
                    app: Some("blender.exe".into()),
                    domain: None
                },
                &mut c
            ),
            vec!["allowlist"]
        );
        assert_eq!(c.allowlist.apps, vec!["blender.exe"]);
        let t = blockit_core::config::UninstallToken {
            hash: "$argon2id$x".into(),
            expires_at_ms: 9,
        };
        apply_to_config(&Action::ResetPassword(t.clone()), &mut c);
        assert_eq!(c.security.password_hash.as_deref(), Some("$argon2id$x"));
        apply_to_config(&Action::UninstallToken(t.clone()), &mut c);
        assert_eq!(c.remote.uninstall_token, Some(t));
    }
}
