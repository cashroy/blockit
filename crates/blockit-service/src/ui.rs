//! What the service does with requests from the settings app (S9),
//! OS-independent so it can be unit-tested. The pipe plumbing is in
//! `win::run`.
//!
//! Rules:
//! - Before a password exists (a fresh install: first-run setup, S15) the
//!   app may read and change settings and turn online features on;
//!   `SetupPassword` (only while none is set) ends that. An unreadable
//!   stored config never counts as a fresh install.
//! - Stats, "I'm struggling", quotes and the Bible-verse switch work while
//!   locked (S15: the owner wanted verses outside the password).
//! - Config, pause and password changes need an **unlocked** connection.
//!   A connection relocks after [`UI_IDLE_LOCK_SECS`] without a request,
//!   on `Lock`, and when it closes.
//! - Wrong passwords are throttled for every connection together
//!   ([`Lockout`]); each miss is logged (a tamper/accountability signal).
//! - `SetConfig` can't touch `security` (the hash) or `remote` (pairing):
//!   the service keeps its own copies.
//! - `ApproveUninstall` (S11) needs the password typed again, or a
//!   partner's one-time token (also while locked); both count towards the
//!   same throttle. The token is used up on success.
//! - `SetDevMode` (S16d) needs an unlocked connection **and** the password
//!   typed again; `SetConfig` can't change `dev`. `GetDev` / `ClearDev`
//!   and the Storage page (sizes, deletes, the dev frame list) need an
//!   unlocked connection.
//! - Nothing here logs a password, and the hash never leaves the service.

use crate::state::{Lockout, Record};
use blockit_core::config::{Config, Strictness};
use blockit_core::crypto::{self, CryptoError};
use blockit_core::ipc::{
    MAX_PAUSE_MINUTES, ServiceToUi, Status, UI_IDLE_LOCK_SECS, UiErrorCode, UiToService,
    UninstallProof, UpdateAsk,
};
use std::time::{Duration, Instant};

/// One settings-app connection.
#[derive(Debug, Clone)]
pub struct UiConn {
    pub unlocked: bool,
    pub last_request: Instant,
}

impl UiConn {
    pub fn new(now: Instant) -> Self {
        Self {
            unlocked: false,
            last_request: now,
        }
    }
}

/// The service state a UI request can read or change.
#[derive(Debug)]
pub struct UiState<'a> {
    pub config: &'a Config,
    pub lockout: &'a mut Lockout,
    pub paused_until_ms: Option<i64>,
    pub agents_connected: u32,
    /// The stored config couldn't be read: never treat this as a fresh
    /// install (that would let anyone set a new password).
    pub config_unreadable: bool,
    /// Strictness in force now (schedules applied).
    pub effective_strictness: Strictness,
    pub now: Instant,
    pub now_ms: i64,
    /// S16d: a fresh random id, used if "Help improve" is turned on now.
    pub fresh_id: uuid::Uuid,
    /// "Ask to update": the open question or its answer (memory only).
    pub update_ask: &'a mut Option<UpdateAsk>,
}

/// What the caller must do after a request.
#[derive(Debug, Default)]
pub struct Outcome {
    pub reply: Option<ServiceToUi>,
    /// Save this config (sealed) and push it to agents; if saving fails,
    /// answer [`UiErrorCode::Internal`] instead of `reply`.
    pub new_config: Option<Box<Config>>,
    /// `Some(Some(t))` = paused until `t`; `Some(None)` = resumed.
    pub pause: Option<Option<i64>>,
    /// Write an uninstall approval ticket ([`crate::gate`]) valid until
    /// this time; if writing fails, answer `Internal` instead of `reply`.
    pub uninstall: Option<crate::gate::Ticket>,
    pub records: Vec<Record>,
    /// S13: the checks passed; the online request goes to the cloud thread
    /// (network, outside the state lock), which writes the reply.
    pub remote: Option<Box<UiToService>>,
    /// S15: answered by the service from its own state (stats, the quote
    /// picker): `GetStats`, `Struggling`, `NextQuote`.
    pub local: Option<Box<UiToService>>,
}

fn err(code: UiErrorCode, message: impl Into<String>) -> Outcome {
    Outcome {
        reply: Some(ServiceToUi::Error {
            code,
            message: message.into(),
        }),
        ..Outcome::default()
    }
}

fn reply(r: ServiceToUi) -> Outcome {
    Outcome {
        reply: Some(r),
        ..Outcome::default()
    }
}

pub fn status(conn: &UiConn, st: &UiState<'_>) -> Status {
    let paused = st.paused_until_ms.filter(|t| *t > st.now_ms);
    Status {
        protecting: st.agents_connected > 0 && paused.is_none(),
        paused_until_ms: paused,
        effective_strictness: st.effective_strictness,
        password_set: st.config.security.password_hash.is_some() || st.config_unreadable,
        unlocked: conn.unlocked,
        paired: st.config.remote.enabled && !st.config.remote.partners.is_empty(),
        agents_connected: st.agents_connected,
        pause_phone_only: st.config.protection.phone_pause_only,
        permissions: None,
        update_ask: st.update_ask.clone(),
    }
}

/// The same update can be asked for again after this long.
const ASK_AGAIN_MS: i64 = 10 * 60_000;

/// "Ask to update" (works while locked: it only asks). The partners' phones
/// get a push; nothing changes here until one of them signs an approval.
fn request_update(version: String, conn: &UiConn, st: &mut UiState<'_>) -> Outcome {
    if !blockit_cloud::update::is_newer(&version, blockit_core::VERSION) || version.len() > 32 {
        return err(UiErrorCode::InvalidConfig, "That isn't a newer version.");
    }
    if !st.config.remote.enabled || st.config.remote.partners.is_empty() {
        return err(
            UiErrorCode::Offline,
            "Nobody is paired with this device, so there's nobody to ask.",
        );
    }
    let version = version.trim_start_matches('v').to_string();
    let waiting = st.update_ask.as_ref().is_some_and(|a| {
        a.version == version
            && (st.now_ms - a.asked_ms < ASK_AGAIN_MS
                || a.approved_until_ms.is_some_and(|t| t > st.now_ms))
    });
    let mut records = Vec::new();
    if !waiting {
        *st.update_ask = Some(UpdateAsk {
            version: version.clone(),
            asked_ms: st.now_ms,
            approved_until_ms: None,
        });
        records.push(Record::UpdateRequested {
            at_ms: st.now_ms,
            version,
        });
    }
    Outcome {
        reply: Some(ServiceToUi::Status(status(conn, st))),
        records,
        ..Outcome::default()
    }
}

/// A partner allowed the update to `version`: the ticket the installer needs
/// (updates only) and what the app shows. `None`: this device has it already.
pub fn approved_update(version: &str, now_ms: i64) -> Option<(crate::gate::Ticket, UpdateAsk)> {
    if !blockit_cloud::update::is_newer(version, blockit_core::VERSION) {
        return None;
    }
    let t = crate::gate::Ticket::update_only(now_ms);
    let ask = UpdateAsk {
        version: version.to_string(),
        asked_ms: now_ms,
        approved_until_ms: Some(t.until_ms),
    };
    Some((t, ask))
}

/// Names of the top-level sections that differ (for the event log).
pub fn changed_sections(a: &Config, b: &Config) -> Vec<String> {
    let mut v = Vec::new();
    let mut check = |name: &str, same: bool| {
        if !same {
            v.push(name.to_string());
        }
    };
    check("mode", a.mode == b.mode);
    check("strictness", a.strictness == b.strictness);
    check("schedules", a.schedules == b.schedules);
    check("allowlist", a.allowlist == b.allowlist);
    check("performance", a.performance == b.performance);
    check("protection", a.protection == b.protection);
    check("reporting", a.reporting == b.reporting);
    check("quotes", a.content.own_quotes == b.content.own_quotes);
    check("verses", a.content.own_verses == b.content.own_verses && a.content.verses == b.content.verses);
    check("struggling", a.content.struggling_notice == b.content.struggling_notice);
    check("dev", a.dev == b.dev);
    check("improve", a.improve.share == b.improve.share);
    check("wrong", a.wrong == b.wrong);
    v.dedup();
    v
}

fn wait_text(d: Duration) -> String {
    let s = d.as_secs().max(1);
    if s < 90 {
        format!("Too many wrong passwords. Try again in {s} seconds.")
    } else {
        format!(
            "Too many wrong passwords. Try again in {} minutes.",
            s.div_ceil(60)
        )
    }
}

/// Check `password` against the stored hash, with throttling.
#[allow(clippy::result_large_err)] // an Outcome is the reply; built once per request
fn check_password(st: &mut UiState<'_>, password: &str) -> Result<(), Outcome> {
    if let Err(wait) = st.lockout.check(st.now) {
        return Err(err(UiErrorCode::RateLimited, wait_text(wait)));
    }
    let Some(hash) = st.config.security.password_hash.as_deref() else {
        return Err(err(UiErrorCode::Locked, "No password is set up yet."));
    };
    match crypto::verify_password(password, hash) {
        Ok(true) => {
            st.lockout.succeeded();
            Ok(())
        }
        Ok(false) => {
            st.lockout.failed(st.now);
            let mut o = match st.lockout.check(st.now) {
                Err(wait) => err(UiErrorCode::RateLimited, wait_text(wait)),
                Ok(()) => err(UiErrorCode::WrongPassword, "That password isn't right."),
            };
            o.records.push(Record::UnlockFailed {
                at_ms: st.now_ms,
                fails: st.lockout.fails,
            });
            Err(o)
        }
        Err(_) => Err(err(
            UiErrorCode::Internal,
            "The stored password is damaged.",
        )),
    }
}

#[allow(clippy::result_large_err)]
fn hash(password: &str) -> Result<String, Outcome> {
    crypto::hash_password(password).map_err(|e| match e {
        CryptoError::PasswordTooShort => err(
            UiErrorCode::WeakPassword,
            format!("Use at least {} characters.", crypto::MIN_PASSWORD_LEN),
        ),
        _ => err(UiErrorCode::Internal, "Couldn't secure the password."),
    })
}

fn approve_uninstall(proof: UninstallProof, password_set: bool, st: &mut UiState<'_>) -> Outcome {
    let mut out = Outcome::default();
    let via = match proof {
        // Nothing to protect yet: the MSI lets it go anyway.
        _ if !password_set => "no_password",
        UninstallProof::Password { password } => match check_password(st, &password) {
            Ok(()) => "password",
            Err(o) => return o,
        },
        UninstallProof::Token { token } => {
            if let Err(wait) = st.lockout.check(st.now) {
                return err(UiErrorCode::RateLimited, wait_text(wait));
            }
            let good = st.config.remote.uninstall_token.as_ref().is_some_and(|t| {
                t.expires_at_ms > st.now_ms
                    && crypto::verify_password(token.trim(), &t.hash).unwrap_or(false)
            });
            if !good {
                st.lockout.failed(st.now);
                let mut o = match st.lockout.check(st.now) {
                    Err(wait) => err(UiErrorCode::RateLimited, wait_text(wait)),
                    Ok(()) => err(
                        UiErrorCode::BadToken,
                        "That token isn't right, or it was used or has expired.",
                    ),
                };
                o.records.push(Record::UnlockFailed {
                    at_ms: st.now_ms,
                    fails: st.lockout.fails,
                });
                return o;
            }
            st.lockout.succeeded();
            // One use only.
            let mut c = st.config.clone();
            c.remote.uninstall_token = None;
            out.new_config = Some(Box::new(c));
            "token"
        }
    };
    let ticket = crate::gate::Ticket::new(st.now_ms, via);
    out.reply = Some(ServiceToUi::UninstallApproved {
        until_ms: ticket.until_ms,
    });
    out.records.push(Record::UninstallApproved {
        at_ms: st.now_ms,
        via: via.into(),
        until_ms: ticket.until_ms,
    });
    out.uninstall = Some(ticket);
    out
}

/// Handle one request. `conn` is updated in place (unlock state).
pub fn handle(req: UiToService, conn: &mut UiConn, st: &mut UiState<'_>) -> Outcome {
    if conn.unlocked
        && st.now.duration_since(conn.last_request) > Duration::from_secs(UI_IDLE_LOCK_SECS)
    {
        conn.unlocked = false;
    }
    conn.last_request = st.now;
    let password_set = st.config.security.password_hash.is_some() || st.config_unreadable;
    match req {
        UiToService::Hello { .. } | UiToService::GetStatus => {
            reply(ServiceToUi::Status(status(conn, st)))
        }
        UiToService::Lock => {
            conn.unlocked = false;
            reply(ServiceToUi::Ok)
        }
        UiToService::SetupPassword { password } => {
            if password_set {
                return err(
                    UiErrorCode::PasswordAlreadySet,
                    "A password is already set.",
                );
            }
            let h = match hash(&password) {
                Ok(h) => h,
                Err(o) => return o,
            };
            let mut c = st.config.clone();
            c.security.password_hash = Some(h);
            conn.unlocked = true;
            Outcome {
                reply: Some(ServiceToUi::Unlocked),
                new_config: Some(Box::new(c)),
                records: vec![Record::PasswordSet { at_ms: st.now_ms }],
                ..Outcome::default()
            }
        }
        UiToService::Unlock { password } => match check_password(st, &password) {
            Ok(()) => {
                conn.unlocked = true;
                reply(ServiceToUi::Unlocked)
            }
            Err(o) => o,
        },
        UiToService::ChangePassword { old, new } => {
            if let Err(o) = check_password(st, &old) {
                return o;
            }
            let h = match hash(&new) {
                Ok(h) => h,
                Err(o) => return o,
            };
            let mut c = st.config.clone();
            c.security.password_hash = Some(h);
            conn.unlocked = true;
            Outcome {
                reply: Some(ServiceToUi::Ok),
                new_config: Some(Box::new(c)),
                records: vec![Record::PasswordChanged { at_ms: st.now_ms }],
                ..Outcome::default()
            }
        }
        UiToService::ApproveUninstall { proof } => approve_uninstall(proof, password_set, st),
        UiToService::RequestUpdate { version } => request_update(version, conn, st),
        UiToService::GetRemote => Outcome {
            remote: Some(Box::new(req)),
            ..Outcome::default()
        },
        UiToService::GetStats | UiToService::NextQuote => Outcome {
            local: Some(Box::new(req)),
            ..Outcome::default()
        },
        UiToService::Struggling { from_card } => Outcome {
            local: Some(Box::new(req)),
            records: vec![Record::Struggling {
                at_ms: st.now_ms,
                from_card,
            }],
            ..Outcome::default()
        },
        UiToService::GetContent => reply(ServiceToUi::Content(Box::new(st.config.content.clone()))),
        UiToService::SetVerses { on } => {
            if st.config_unreadable {
                return err(UiErrorCode::Internal, "The stored settings can't be read.");
            }
            if st.config.content.verses == on {
                return reply(ServiceToUi::Ok);
            }
            let mut c = st.config.clone();
            c.content.verses = on;
            Outcome {
                reply: Some(ServiceToUi::Ok),
                new_config: Some(Box::new(c)),
                records: vec![Record::SettingsChanged {
                    at_ms: st.now_ms,
                    sections: vec!["verses".into()],
                }],
                ..Outcome::default()
            }
        }
        UiToService::SetPack { off, hidden } => {
            if st.config_unreadable {
                return err(UiErrorCode::Internal, "The stored settings can't be read.");
            }
            let mut hidden = hidden;
            hidden.sort_unstable();
            hidden.dedup();
            if !blockit_core::config::valid_pack_hidden(&hidden) {
                return err(UiErrorCode::InvalidConfig, "That list of quotes isn't valid.");
            }
            if st.config.content.pack_off == off && st.config.content.pack_hidden == hidden {
                return reply(ServiceToUi::Ok);
            }
            let mut c = st.config.clone();
            c.content.pack_off = off;
            c.content.pack_hidden = hidden;
            c.content.pack_dirty = true;
            Outcome {
                reply: Some(ServiceToUi::Ok),
                new_config: Some(Box::new(c)),
                records: vec![Record::SettingsChanged {
                    at_ms: st.now_ms,
                    sections: vec!["quotes".into()],
                }],
                ..Outcome::default()
            }
        }
        // S15b: works locked (the cloud thread rate-limits it).
        UiToService::RefreshContent => Outcome {
            remote: Some(Box::new(req)),
            ..Outcome::default()
        },
        // Everything below needs an unlocked connection, or a fresh
        // install with no password yet (first-run setup).
        _ if password_set && !conn.unlocked => err(UiErrorCode::Locked, "Settings are locked."),
        UiToService::GetConfig => reply(ServiceToUi::Config(Box::new(st.config.without_secrets()))),
        UiToService::SetConfig(c) => {
            let mut c = *c;
            c.security = st.config.security.clone();
            c.remote = st.config.remote.clone();
            // S17c: "Tell me" or "Ask me" is the partner's choice.
            c.wrong.ask = st.config.wrong.ask;
            // Synced from partners, and the verse switch has its own request.
            c.content.partner_quotes = st.config.content.partner_quotes.clone();
            c.content.partner_verses = st.config.content.partner_verses.clone();
            c.content.verses = st.config.content.verses;
            // S15b: the pack choice has its own request too.
            c.content.pack_off = st.config.content.pack_off;
            c.content.pack_hidden = st.config.content.pack_hidden.clone();
            c.content.pack_dirty = st.config.content.pack_dirty;
            // S16d: dev mode has its own (password) request; the sharing id
            // is the service's: kept while on, new when turned on, dropped
            // when off.
            c.dev = st.config.dev;
            c.improve.install_id = match (c.improve.share, st.config.improve.install_id) {
                (false, _) => None,
                (true, Some(id)) if st.config.improve.share => Some(id),
                (true, _) => Some(st.fresh_id),
            };
            c.normalize();
            if let Err(e) = c.validate() {
                return err(UiErrorCode::InvalidConfig, e.to_string());
            }
            let sections = changed_sections(st.config, &c);
            if sections.is_empty() {
                return reply(ServiceToUi::Ok);
            }
            Outcome {
                reply: Some(ServiceToUi::Ok),
                new_config: Some(Box::new(c)),
                records: vec![Record::SettingsChanged {
                    at_ms: st.now_ms,
                    sections,
                }],
                ..Outcome::default()
            }
        }
        UiToService::Pause { .. } if st.config.protection.phone_pause_only => err(
            UiErrorCode::ManagedRemotely,
            "Pause is only on the parent's phone.",
        ),
        UiToService::Pause { minutes } => {
            if minutes == 0 || minutes > MAX_PAUSE_MINUTES {
                return err(
                    UiErrorCode::InvalidConfig,
                    format!("Pause for 1 to {MAX_PAUSE_MINUTES} minutes."),
                );
            }
            let until_ms = st.now_ms + minutes as i64 * 60_000;
            st.paused_until_ms = Some(until_ms);
            Outcome {
                reply: Some(ServiceToUi::Status(status(conn, st))),
                pause: Some(Some(until_ms)),
                records: vec![Record::Paused {
                    at_ms: st.now_ms,
                    until_ms,
                }],
                ..Outcome::default()
            }
        }
        UiToService::Resume => {
            st.paused_until_ms = None;
            Outcome {
                reply: Some(ServiceToUi::Status(status(conn, st))),
                pause: Some(None),
                records: vec![Record::Resumed { at_ms: st.now_ms }],
                ..Outcome::default()
            }
        }
        UiToService::SetDevMode { password, on } => {
            if !password_set {
                return err(UiErrorCode::Locked, "Set up a password first.");
            }
            if let Err(o) = check_password(st, &password) {
                return o;
            }
            if st.config_unreadable {
                return err(UiErrorCode::Internal, "The stored settings can't be read.");
            }
            if st.config.dev.enabled == on {
                return reply(ServiceToUi::Ok);
            }
            let mut c = st.config.clone();
            c.dev.enabled = on;
            Outcome {
                reply: Some(ServiceToUi::Ok),
                new_config: Some(Box::new(c)),
                records: vec![Record::SettingsChanged {
                    at_ms: st.now_ms,
                    sections: vec!["dev".into()],
                }],
                ..Outcome::default()
            }
        }
        // Counted / cleared by the service (files on disk).
        UiToService::GetDev
        | UiToService::ClearDev
        | UiToService::GetStorage
        | UiToService::ClearStore { .. }
        | UiToService::ListDevFrames { .. }
        | UiToService::DeleteDevFrame { .. } => Outcome {
            local: Some(Box::new(req)),
            ..Outcome::default()
        },
        UiToService::EnableRemote { .. }
        | UiToService::DisableRemote
        | UiToService::CreatePairingCode
        | UiToService::RemovePartner { .. } => Outcome {
            remote: Some(Box::new(req)),
            ..Outcome::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blockit_core::config::Strictness;

    struct World {
        config: Config,
        lockout: Lockout,
        paused: Option<i64>,
        unreadable: bool,
        now: Instant,
        ask: Option<UpdateAsk>,
    }

    impl World {
        fn new() -> Self {
            Self {
                config: Config::default(),
                lockout: Lockout::default(),
                paused: None,
                unreadable: false,
                now: Instant::now(),
                ask: None,
            }
        }

        /// Run a request and apply the outcome the way the service does.
        fn run(&mut self, conn: &mut UiConn, req: UiToService) -> Outcome {
            let mut st = UiState {
                config: &self.config,
                lockout: &mut self.lockout,
                paused_until_ms: self.paused,
                agents_connected: 1,
                config_unreadable: self.unreadable,
                effective_strictness: Strictness::Standard,
                now: self.now,
                now_ms: 1_000_000,
                fresh_id: uuid::Uuid::from_u128(0x1234),
                update_ask: &mut self.ask,
            };
            let o = handle(req, conn, &mut st);
            self.paused = st.paused_until_ms;
            if let Some(c) = &o.new_config {
                self.config = (**c).clone();
            }
            o
        }
    }

    #[test]
    fn ask_to_update_works_locked_and_only_asks() {
        let mut w = World::new();
        let mut c = UiConn::new(w.now);
        w.config.security.password_hash = Some("$argon2id$x".into());
        let ask = |v: &str| UiToService::RequestUpdate { version: v.into() };
        // Nobody to ask.
        assert_eq!(code(&w.run(&mut c, ask("99.0.0"))), Some(UiErrorCode::Offline));
        w.config.remote.enabled = true;
        w.config.remote.partners.push(blockit_core::config::Partner {
            user_id: uuid::Uuid::from_u128(9),
            display_name: "Sam".into(),
            role: blockit_core::config::PartnerRole::Accountability,
            paired_at_ms: 0,
        });
        // Not newer, or not a version.
        for bad in [blockit_core::VERSION, "0.0.1", "99", "99.0.0-x", ""] {
            assert_eq!(code(&w.run(&mut c, ask(bad))), Some(UiErrorCode::InvalidConfig));
        }
        let o = w.run(&mut c, ask("99.0.0"));
        assert!(matches!(&o.records[..], [Record::UpdateRequested { version, .. }] if version == "99.0.0"));
        assert!(o.uninstall.is_none() && o.new_config.is_none() && !c.unlocked);
        let Some(ServiceToUi::Status(s)) = o.reply else { panic!() };
        assert_eq!(s.update_ask.unwrap().approved_until_ms, None);
        // Asking again right away doesn't push again.
        assert!(w.run(&mut c, ask("99.0.0")).records.is_empty());
        assert_eq!(w.run(&mut c, ask("99.0.1")).records.len(), 1);
    }

    #[test]
    fn partner_approval_is_for_newer_updates_only() {
        assert!(approved_update(blockit_core::VERSION, 5).is_none());
        let (t, a) = approved_update("99.0.0", 5).unwrap();
        assert!(t.update_only);
        assert_eq!(a.approved_until_ms, Some(t.until_ms));
    }

    #[test]
    fn dev_mode_needs_the_password_again() {
        let mut w = World::new();
        let mut c = UiConn::new(w.now);
        let on = |p: &str| UiToService::SetDevMode {
            password: p.into(),
            on: true,
        };
        // No password yet: refused.
        assert_eq!(code(&w.run(&mut c, on("x"))), Some(UiErrorCode::Locked));
        w.run(
            &mut c,
            UiToService::SetupPassword {
                password: "hunter22".into(),
            },
        );
        assert!(c.unlocked);
        // Unlocked, but a wrong password still fails (and counts).
        assert_eq!(code(&w.run(&mut c, on("nope"))), Some(UiErrorCode::WrongPassword));
        assert!(!w.config.dev.enabled);
        let o = w.run(&mut c, on("hunter22"));
        assert!(matches!(o.reply, Some(ServiceToUi::Ok)));
        assert!(w.config.dev.enabled);
        assert!(matches!(&o.records[..], [Record::SettingsChanged { sections, .. }] if sections == &["dev"]));
        // SetConfig can't turn it off.
        let mut cfg = w.config.clone();
        cfg.dev.enabled = false;
        w.run(&mut c, UiToService::SetConfig(Box::new(cfg)));
        assert!(w.config.dev.enabled);
        // Locked: no dev requests at all.
        let mut other = UiConn::new(w.now);
        assert_eq!(code(&w.run(&mut other, on("hunter22"))), Some(UiErrorCode::Locked));
        assert_eq!(code(&w.run(&mut other, UiToService::GetDev)), Some(UiErrorCode::Locked));
        assert_eq!(code(&w.run(&mut other, UiToService::ClearDev)), Some(UiErrorCode::Locked));
        for r in [
            UiToService::GetStorage,
            UiToService::ListDevFrames { offset: 0 },
            UiToService::DeleteDevFrame { name: "x".into(), offset: 0 },
            UiToService::ClearStore { store: blockit_core::storage::StoreId::Stats },
        ] {
            assert_eq!(code(&w.run(&mut other, r.clone())), Some(UiErrorCode::Locked));
            assert!(w.run(&mut c, r).local.is_some());
        }
        assert!(w.run(&mut c, UiToService::GetDev).local.is_some());
        assert!(w.run(&mut c, UiToService::ClearDev).local.is_some());
    }

    #[test]
    fn improve_id_belongs_to_the_service() {
        let mut w = World::new();
        let mut c = UiConn::new(w.now);
        let mut cfg = w.config.clone();
        cfg.improve.share = true;
        cfg.improve.install_id = Some(uuid::Uuid::from_u128(99));
        let o = w.run(&mut c, UiToService::SetConfig(Box::new(cfg)));
        assert!(matches!(&o.records[..], [Record::SettingsChanged { sections, .. }] if sections == &["improve"]));
        assert_eq!(w.config.improve.install_id, Some(uuid::Uuid::from_u128(0x1234)));
        // Kept while on.
        let mut cfg = w.config.clone();
        cfg.improve.install_id = None;
        w.run(&mut c, UiToService::SetConfig(Box::new(cfg)));
        assert_eq!(w.config.improve.install_id, Some(uuid::Uuid::from_u128(0x1234)));
        // Dropped when off.
        let mut cfg = w.config.clone();
        cfg.improve.share = false;
        w.run(&mut c, UiToService::SetConfig(Box::new(cfg)));
        assert_eq!(w.config.improve.install_id, None);
    }

    fn code(o: &Outcome) -> Option<UiErrorCode> {
        match &o.reply {
            Some(ServiceToUi::Error { code, .. }) => Some(*code),
            _ => None,
        }
    }

    fn setup(w: &mut World) -> UiConn {
        let mut c = UiConn::new(w.now);
        let o = w.run(
            &mut c,
            UiToService::SetupPassword {
                password: "hunter22".into(),
            },
        );
        assert_eq!(o.reply, Some(ServiceToUi::Unlocked));
        c
    }

    #[test]
    fn parent_pause_only_from_the_phone() {
        let mut w = World::new();
        let mut c = setup(&mut w);
        let mut parent = Config::default_for(blockit_core::config::Mode::Parent);
        parent.security = w.config.security.clone();
        w.run(&mut c, UiToService::SetConfig(Box::new(parent)));
        assert!(w.config.protection.phone_pause_only);
        let o = w.run(&mut c, UiToService::Pause { minutes: 15 });
        assert_eq!(code(&o), Some(UiErrorCode::ManagedRemotely));
        assert_eq!(o.pause, None);
        match w.run(&mut c, UiToService::GetStatus).reply {
            Some(ServiceToUi::Status(s)) => assert!(s.pause_phone_only),
            r => panic!("{r:?}"),
        }
        // Turned off (by the parent, with the password): Pause works.
        let mut cfg = w.config.clone();
        cfg.protection.phone_pause_only = false;
        w.run(&mut c, UiToService::SetConfig(Box::new(cfg)));
        assert!(w.run(&mut c, UiToService::Pause { minutes: 15 }).pause.is_some());
    }

    #[test]
    fn first_run_then_setup_is_refused() {
        let mut w = World::new();
        let mut c = UiConn::new(w.now);
        // S15: a fresh install can be set up before the password.
        assert!(matches!(
            w.run(&mut c, UiToService::GetConfig).reply,
            Some(ServiceToUi::Config(_))
        ));
        let mut parent = Config::default_for(blockit_core::config::Mode::Parent);
        parent.security.password_hash = Some("$argon2id$sneaky".into());
        w.run(&mut c, UiToService::SetConfig(Box::new(parent)));
        assert_eq!(w.config.mode, blockit_core::config::Mode::Parent);
        assert_eq!(w.config.security.password_hash, None, "hash can't be set this way");
        let o = w.run(
            &mut c,
            UiToService::SetupPassword {
                password: "123".into(),
            },
        );
        assert_eq!(code(&o), Some(UiErrorCode::WeakPassword));
        let mut c = setup(&mut w);
        assert!(c.unlocked);
        assert!(w.config.security.password_hash.is_some());
        let mut other = UiConn::new(w.now);
        let o = w.run(
            &mut other,
            UiToService::SetupPassword {
                password: "attacker1".into(),
            },
        );
        assert_eq!(code(&o), Some(UiErrorCode::PasswordAlreadySet));
        // The unlocked connection reads a config without the hash.
        match w.run(&mut c, UiToService::GetConfig).reply {
            Some(ServiceToUi::Config(cfg)) => assert_eq!(cfg.security.password_hash, None),
            r => panic!("{r:?}"),
        }
    }

    #[test]
    fn locked_requests_s15() {
        let mut w = World::new();
        let mut c = setup(&mut w);
        let mut other = UiConn::new(w.now);
        // Verses: no password needed, logged as a settings change.
        let o = w.run(&mut other, UiToService::SetVerses { on: true });
        assert_eq!(o.reply, Some(ServiceToUi::Ok));
        assert!(w.config.content.verses);
        assert!(matches!(&o.records[0], Record::SettingsChanged { sections, .. } if sections == &["verses"]));
        // Struggling: recorded, answered by the service.
        let o = w.run(&mut other, UiToService::Struggling { from_card: true });
        assert!(o.local.is_some());
        assert!(matches!(o.records[0], Record::Struggling { from_card: true, .. }));
        assert!(w.run(&mut other, UiToService::GetStats).local.is_some());
        // The app can't drop synced partner quotes or flip verses via SetConfig.
        w.config.content.partner_quotes.push(blockit_core::config::Quote {
            text: "Hi".into(),
            author: "Mum".into(),
            by: Some("Mum".into()),
        });
        let mut cfg = w.config.without_secrets();
        cfg.content.partner_quotes.clear();
        cfg.content.verses = false;
        cfg.content.own_quotes.push(blockit_core::config::Quote {
            text: "Mine".into(),
            author: String::new(),
            by: None,
        });
        let o = w.run(&mut c, UiToService::SetConfig(Box::new(cfg)));
        assert!(matches!(&o.records[0], Record::SettingsChanged { sections, .. } if sections == &["quotes"]));
        assert_eq!(w.config.content.partner_quotes.len(), 1);
        assert!(w.config.content.verses);
        // Settings stay locked for the other connection.
        assert_eq!(code(&w.run(&mut other, UiToService::GetConfig)), Some(UiErrorCode::Locked));
    }

    #[test]
    fn pack_choice_and_refresh_work_locked_s15b() {
        let mut w = World::new();
        let mut c = setup(&mut w);
        let mut other = UiConn::new(w.now);
        let o = w.run(
            &mut other,
            UiToService::SetPack {
                off: false,
                hidden: vec!["0000000b".into(), "0000000a".into(), "0000000b".into()],
            },
        );
        assert_eq!(o.reply, Some(ServiceToUi::Ok));
        assert_eq!(w.config.content.pack_hidden, ["0000000a", "0000000b"]);
        assert!(w.config.content.pack_dirty);
        let o = w.run(
            &mut other,
            UiToService::SetPack {
                off: true,
                hidden: vec!["NOPE".into()],
            },
        );
        assert_eq!(code(&o), Some(UiErrorCode::InvalidConfig));
        assert!(w.run(&mut other, UiToService::RefreshContent).remote.is_some());
        // SetConfig can't change the pack choice.
        let mut cfg = w.config.without_secrets();
        cfg.content.pack_off = true;
        cfg.content.pack_hidden.clear();
        w.run(&mut c, UiToService::SetConfig(Box::new(cfg)));
        assert!(!w.config.content.pack_off);
        assert_eq!(w.config.content.pack_hidden.len(), 2);
    }

    #[test]
    fn unreadable_config_is_never_a_fresh_install() {
        let mut w = World::new();
        w.unreadable = true;
        let mut c = UiConn::new(w.now);
        let o = w.run(
            &mut c,
            UiToService::SetupPassword {
                password: "attacker1".into(),
            },
        );
        assert_eq!(code(&o), Some(UiErrorCode::PasswordAlreadySet));
        assert!(!c.unlocked);
    }

    #[test]
    fn unlock_wrong_password_lockout_and_idle_relock() {
        let mut w = World::new();
        setup(&mut w);
        let mut c = UiConn::new(w.now);
        assert_eq!(
            code(&w.run(&mut c, UiToService::GetConfig)),
            Some(UiErrorCode::Locked)
        );
        for i in 1..=4 {
            let o = w.run(
                &mut c,
                UiToService::Unlock {
                    password: "nope".into(),
                },
            );
            assert_eq!(code(&o), Some(UiErrorCode::WrongPassword));
            assert!(matches!(o.records[..], [Record::UnlockFailed { fails, .. }] if fails == i));
        }
        let o = w.run(
            &mut c,
            UiToService::Unlock {
                password: "nope".into(),
            },
        );
        assert_eq!(code(&o), Some(UiErrorCode::RateLimited));
        // Even the right password waits out the lockout.
        let o = w.run(
            &mut c,
            UiToService::Unlock {
                password: "hunter22".into(),
            },
        );
        assert_eq!(code(&o), Some(UiErrorCode::RateLimited));
        w.now += Duration::from_secs(31);
        let o = w.run(
            &mut c,
            UiToService::Unlock {
                password: "hunter22".into(),
            },
        );
        assert_eq!(o.reply, Some(ServiceToUi::Unlocked));
        assert_eq!(w.lockout.fails, 0);
        w.now += Duration::from_secs(UI_IDLE_LOCK_SECS + 1);
        assert_eq!(
            code(&w.run(&mut c, UiToService::GetConfig)),
            Some(UiErrorCode::Locked)
        );
    }

    #[test]
    fn set_config_keeps_secrets_and_pairing() {
        let mut w = World::new();
        let mut c = setup(&mut w);
        w.config.remote.last_command_seq = 42;
        let hash = w.config.security.password_hash.clone();
        let mut new = w.config.without_secrets();
        new.strictness = Strictness::Strict;
        new.remote.last_command_seq = 0;
        new.allowlist.apps = vec![" Blender.exe ".into()];
        let o = w.run(&mut c, UiToService::SetConfig(Box::new(new)));
        assert_eq!(o.reply, Some(ServiceToUi::Ok));
        assert!(
            matches!(&o.records[..], [Record::SettingsChanged { sections, .. }]
            if sections == &["strictness", "allowlist"])
        );
        assert_eq!(w.config.security.password_hash, hash);
        assert_eq!(w.config.remote.last_command_seq, 42);
        assert_eq!(w.config.allowlist.apps, vec!["blender.exe"]);
        // No change: nothing saved.
        let same = w.config.without_secrets();
        assert!(
            w.run(&mut c, UiToService::SetConfig(Box::new(same)))
                .new_config
                .is_none()
        );
        // Invalid: refused.
        let mut bad = w.config.without_secrets();
        bad.remote.heartbeat_secs = 1; // ignored (service keeps remote)...
        bad.schedules.push(blockit_core::config::Schedule {
            name: "x".into(),
            days: vec![],
            start: blockit_core::config::TimeOfDay::MIDNIGHT,
            end: blockit_core::config::TimeOfDay::MIDNIGHT,
            strictness: Strictness::Strict,
        });
        let o = w.run(&mut c, UiToService::SetConfig(Box::new(bad)));
        assert_eq!(code(&o), Some(UiErrorCode::InvalidConfig));
    }

    #[test]
    fn change_password_and_pause() {
        let mut w = World::new();
        let mut c = setup(&mut w);
        let o = w.run(
            &mut c,
            UiToService::ChangePassword {
                old: "wrong1".into(),
                new: "newpass1".into(),
            },
        );
        assert_eq!(code(&o), Some(UiErrorCode::WrongPassword));
        let o = w.run(
            &mut c,
            UiToService::ChangePassword {
                old: "hunter22".into(),
                new: "newpass1".into(),
            },
        );
        assert_eq!(o.reply, Some(ServiceToUi::Ok));
        let h = w.config.security.password_hash.clone().unwrap();
        assert_eq!(crypto::verify_password("newpass1", &h), Ok(true));

        let o = w.run(&mut c, UiToService::Pause { minutes: 61 });
        assert_eq!(code(&o), Some(UiErrorCode::InvalidConfig));
        let o = w.run(&mut c, UiToService::Pause { minutes: 15 });
        assert_eq!(o.pause, Some(Some(1_000_000 + 15 * 60_000)));
        match o.reply {
            Some(ServiceToUi::Status(s)) => {
                assert!(!s.protecting);
                assert_eq!(s.paused_until_ms, Some(1_000_000 + 15 * 60_000));
            }
            r => panic!("{r:?}"),
        }
        c.unlocked = false;
        assert_eq!(
            code(&w.run(&mut c, UiToService::Resume)),
            Some(UiErrorCode::Locked)
        );
        c.unlocked = true;
        let o = w.run(&mut c, UiToService::Resume);
        assert_eq!(o.pause, Some(None));
        assert_eq!(w.paused, None);
    }

    fn approve(w: &mut World, c: &mut UiConn, proof: UninstallProof) -> Outcome {
        w.run(c, UiToService::ApproveUninstall { proof })
    }

    #[test]
    fn uninstall_needs_the_password_again_or_a_token() {
        let mut w = World::new();
        let mut fresh = UiConn::new(w.now);
        // No password yet: approved (the MSI would allow it anyway).
        let o = approve(
            &mut w,
            &mut fresh,
            UninstallProof::Token { token: "x".into() },
        );
        assert!(matches!(
            o.reply,
            Some(ServiceToUi::UninstallApproved { .. })
        ));
        assert_eq!(o.uninstall.unwrap().via, "no_password");

        let mut c = setup(&mut w);
        // Unlocked isn't enough: the password must be right.
        let o = approve(
            &mut w,
            &mut c,
            UninstallProof::Password {
                password: "nope1234".into(),
            },
        );
        assert_eq!(code(&o), Some(UiErrorCode::WrongPassword));
        assert!(o.uninstall.is_none());
        let o = approve(
            &mut w,
            &mut c,
            UninstallProof::Password {
                password: "hunter22".into(),
            },
        );
        let t = o.uninstall.expect("ticket");
        assert_eq!(t.via, "password");
        assert_eq!(
            o.reply,
            Some(ServiceToUi::UninstallApproved {
                until_ms: t.until_ms
            })
        );
        assert!(matches!(&o.records[..], [Record::UninstallApproved { .. }]));

        // Token, from a locked connection.
        let mut locked = UiConn::new(w.now);
        let o = approve(
            &mut w,
            &mut locked,
            UninstallProof::Token {
                token: "PARTNER-TOKEN".into(),
            },
        );
        assert_eq!(code(&o), Some(UiErrorCode::BadToken));
        w.config.remote.uninstall_token = Some(blockit_core::config::UninstallToken {
            hash: crypto::hash_password("PARTNER-TOKEN").unwrap(),
            expires_at_ms: 2_000_000,
        });
        let o = approve(
            &mut w,
            &mut locked,
            UninstallProof::Token {
                token: " PARTNER-TOKEN ".into(),
            },
        );
        assert_eq!(o.uninstall.expect("ticket").via, "token");
        // Used up.
        assert_eq!(w.config.remote.uninstall_token, None);
        let o = approve(
            &mut w,
            &mut locked,
            UninstallProof::Token {
                token: "PARTNER-TOKEN".into(),
            },
        );
        assert_eq!(code(&o), Some(UiErrorCode::BadToken));
        // Expired tokens don't work.
        w.config.remote.uninstall_token = Some(blockit_core::config::UninstallToken {
            hash: crypto::hash_password("PARTNER-TOKEN").unwrap(),
            expires_at_ms: 999_999,
        });
        let o = approve(
            &mut w,
            &mut locked,
            UninstallProof::Token {
                token: "PARTNER-TOKEN".into(),
            },
        );
        assert_eq!(code(&o), Some(UiErrorCode::BadToken));
        assert!(!locked.unlocked);
    }
}
