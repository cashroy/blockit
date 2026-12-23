//! Uninstall gate (S11), OS-independent so it can be unit-tested.
//!
//! The settings app asks the service to approve an uninstall (password
//! typed again, or a partner's one-time token). The service then writes an
//! **approval ticket**, `uninstall.ok` in the data folder, sealed with the
//! service account's DPAPI key (so an administrator can't forge one without
//! becoming SYSTEM), valid for [`UNINSTALL_APPROVAL_SECS`].
//!
//! The MSI's uninstall (and an update, which removes the old version) runs
//! `blockit-service.exe msi-gate` as SYSTEM, which checks the ticket with
//! [`decide`] before anything is stopped or removed. Without one the
//! uninstall is refused and logged. Before a password has ever been set
//! there is nothing to protect, so it's allowed.

use crate::state::Loaded;
use blockit_core::ipc::UNINSTALL_APPROVAL_SECS;
use blockit_core::platform::SecretStore;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const TICKET_FILE: &str = "uninstall.ok";
const TICKET_MAGIC: &[u8; 8] = b"BLOCKITU";

/// MSI custom action exit code: uninstall refused (no approval).
pub const EXIT_REFUSED: i32 = 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ticket {
    pub until_ms: i64,
    /// `password`, `token` or `partner` (for the event log).
    pub via: String,
    /// A partner allowed an update from their phone: no uninstall.
    #[serde(default)]
    pub update_only: bool,
}

impl Ticket {
    pub fn new(now_ms: i64, via: &str) -> Self {
        Self {
            until_ms: now_ms + UNINSTALL_APPROVAL_SECS as i64 * 1000,
            via: via.into(),
            update_only: false,
        }
    }

    /// A partner's `approve_update`: the installer may update, not remove.
    pub fn update_only(now_ms: i64) -> Self {
        Self {
            update_only: true,
            ..Self::new(now_ms, "partner")
        }
    }

    /// Still valid, and not stretched beyond what the service ever issues.
    pub fn valid(&self, now_ms: i64) -> bool {
        self.until_ms > now_ms && self.until_ms - now_ms <= UNINSTALL_APPROVAL_SECS as i64 * 1000
    }
}

pub fn ticket_path(data: &Path) -> PathBuf {
    data.join(TICKET_FILE)
}

pub fn write_ticket<S: SecretStore>(data: &Path, store: &S, t: &Ticket) -> std::io::Result<()> {
    let json = serde_json::to_vec(t).map_err(std::io::Error::other)?;
    let sealed = store
        .seal(&json)
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    let mut bytes = TICKET_MAGIC.to_vec();
    bytes.extend_from_slice(&sealed);
    crate::state::write_atomic(&ticket_path(data), &bytes)
}

/// The stored ticket, if there is one that unseals (validity not checked).
pub fn read_ticket<S: SecretStore>(data: &Path, store: &S) -> Option<Ticket> {
    let bytes = std::fs::read(ticket_path(data)).ok()?;
    let blob = bytes.strip_prefix(TICKET_MAGIC.as_slice())?;
    let plain = store.unseal(blob).ok()?;
    serde_json::from_slice(&plain).ok()
}

pub fn remove_ticket(data: &Path) {
    let _ = std::fs::remove_file(ticket_path(data));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allow(&'static str),
    Refuse(&'static str),
}

/// May block it. be uninstalled (or, with `upgrade`, updated) now?
pub fn decide(
    config: &Result<Loaded, String>,
    ticket: Option<&Ticket>,
    now_ms: i64,
    upgrade: bool,
) -> Verdict {
    if ticket.is_some_and(|t| t.valid(now_ms) && (upgrade || !t.update_only)) {
        return Verdict::Allow("approved in the app");
    }
    match config {
        Ok(Loaded::Fresh) => Verdict::Allow("no password set yet"),
        Ok(Loaded::Config(c) | Loaded::Backup(c, _)) if c.security.password_hash.is_none() => {
            Verdict::Allow("no password set yet")
        }
        // Unreadable settings never open the gate (same rule as first-run
        // setup in S9).
        Err(_) => Verdict::Refuse("settings unreadable and no approval"),
        Ok(_) => Verdict::Refuse("no approval from the app"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blockit_core::config::Config;
    use blockit_core::platform::{PlatformError, PlatformResult};

    #[derive(Debug)]
    struct Fake;
    impl SecretStore for Fake {
        fn seal(&self, p: &[u8]) -> PlatformResult<Vec<u8>> {
            let mut v = vec![0xA5];
            v.extend(p.iter().map(|b| b ^ 0x5A));
            Ok(v)
        }
        fn unseal(&self, s: &[u8]) -> PlatformResult<Vec<u8>> {
            match s.split_first() {
                Some((0xA5, rest)) => Ok(rest.iter().map(|b| b ^ 0x5A).collect()),
                _ => Err(PlatformError::Other("bad".into())),
            }
        }
    }

    fn locked() -> Result<Loaded, String> {
        let mut c = Config::default();
        c.security.password_hash = Some("$argon2id$x".into());
        Ok(Loaded::Config(c))
    }

    #[test]
    fn needs_a_fresh_ticket_once_a_password_exists() {
        let now = 1_000_000_000;
        let t = Ticket::new(now, "password");
        assert_eq!(
            decide(&locked(), None, now, false),
            Verdict::Refuse("no approval from the app")
        );
        assert!(matches!(
            decide(&locked(), Some(&t), now + 1000, false),
            Verdict::Allow(_)
        ));
        // Expired.
        let late = now + UNINSTALL_APPROVAL_SECS as i64 * 1000;
        assert!(matches!(
            decide(&locked(), Some(&t), late, false),
            Verdict::Refuse(_)
        ));
        // A ticket stretched further than the service issues is ignored.
        let long = Ticket {
            until_ms: now + 86_400_000,
            via: "password".into(),
            update_only: false,
        };
        assert!(matches!(
            decide(&locked(), Some(&long), now, true),
            Verdict::Refuse(_)
        ));
    }

    #[test]
    fn a_partners_update_approval_is_not_an_uninstall_approval() {
        let now = 1_000_000_000;
        let t = Ticket::update_only(now);
        assert!(matches!(decide(&locked(), Some(&t), now, true), Verdict::Allow(_)));
        assert!(matches!(decide(&locked(), Some(&t), now, false), Verdict::Refuse(_)));
        let late = now + UNINSTALL_APPROVAL_SECS as i64 * 1000;
        assert!(matches!(decide(&locked(), Some(&t), late, true), Verdict::Refuse(_)));
        // Tickets written before this field still read, as full approvals.
        let old: Ticket = serde_json::from_str(r#"{"until_ms":9,"via":"token"}"#).unwrap();
        assert!(!old.update_only);
    }

    #[test]
    fn open_before_a_password_closed_when_unreadable() {
        assert!(matches!(
            decide(&Ok(Loaded::Fresh), None, 0, false),
            Verdict::Allow(_)
        ));
        assert!(matches!(
            decide(&Ok(Loaded::Config(Config::default())), None, 0, false),
            Verdict::Allow(_)
        ));
        assert!(matches!(
            decide(&Err("bad".into()), None, 0, true),
            Verdict::Refuse(_)
        ));
    }

    #[test]
    fn ticket_is_sealed_on_disk() {
        let dir = std::env::temp_dir().join(format!("blockit-gate-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(read_ticket(&dir, &Fake), None);
        let t = Ticket::new(5, "token");
        write_ticket(&dir, &Fake, &t).unwrap();
        let raw = std::fs::read(ticket_path(&dir)).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("until_ms"));
        assert_eq!(read_ticket(&dir, &Fake), Some(t));
        // A plain (forged) file doesn't read.
        std::fs::write(ticket_path(&dir), br#"BLOCKITU{"until_ms":9,"via":"x"}"#).unwrap();
        assert_eq!(read_ticket(&dir, &Fake), None);
        remove_ticket(&dir);
        assert!(!ticket_path(&dir).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
