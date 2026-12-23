//! OS-independent service state: the agent watchdog rules, the sealed
//! config, password lockout, the recall counts and the local event log. Pure enough to unit-test.

use blockit_core::config::Config;
use blockit_core::event::BlockEvent;
use blockit_core::ipc::{AGENT_EXIT_RESTART, PEER_TIMEOUT_SECS};
use blockit_core::platform::SecretStore;
use blockit_core::stats::RecallCounts;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Longest wait between restarts of an agent that keeps dying.
pub const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// An agent that ran this long before exiting counts as healthy again
/// (its next restart is immediate).
pub const STABLE_AFTER: Duration = Duration::from_secs(120);
/// A launched agent must connect within this time, or it's killed and
/// started again. Generous: the first start after boot can be slow.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
/// A connected agent silent this long is hung: killed and started again.
pub const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(PEER_TIMEOUT_SECS);

pub fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Watchdog bookkeeping for one user session's agent.
#[derive(Debug, Clone, Default)]
pub struct Watch {
    /// Running agent process (one we launched).
    pub pid: Option<u32>,
    pub started: Option<Instant>,
    /// Crashes/kills in a row (drives the backoff).
    pub fails: u32,
    /// Don't launch before this.
    pub retry_at: Option<Instant>,
    pub connected: bool,
    /// Last message from the agent.
    pub last_rx: Option<Instant>,
    /// Total restarts since the service started (stats/logs).
    pub restarts: u32,
}

/// Why a running agent should be killed and restarted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hung {
    NeverConnected,
    Silent,
}

impl Watch {
    pub fn launched(&mut self, pid: u32, now: Instant) {
        self.pid = Some(pid);
        self.started = Some(now);
        self.retry_at = None;
        self.connected = false;
        self.last_rx = None;
    }

    /// Launch failed (no user token yet, exe missing...): try again later.
    pub fn launch_failed(&mut self, now: Instant) -> Duration {
        self.fails = self.fails.saturating_add(1);
        let d = backoff(self.fails);
        self.retry_at = Some(now + d);
        d
    }

    /// The agent process exited with `code`. Returns how long to wait
    /// before starting it again.
    pub fn exited(&mut self, code: u32, now: Instant) -> Duration {
        let ran = self
            .started
            .map_or(Duration::ZERO, |s| now.duration_since(s));
        self.pid = None;
        self.started = None;
        self.connected = false;
        self.last_rx = None;
        self.restarts = self.restarts.saturating_add(1);
        if code == AGENT_EXIT_RESTART || ran >= STABLE_AFTER {
            self.fails = 0;
        } else {
            self.fails = self.fails.saturating_add(1);
        }
        let d = if self.fails == 0 {
            Duration::ZERO
        } else {
            backoff(self.fails)
        };
        self.retry_at = Some(now + d);
        d
    }

    /// Should an agent be started now?
    pub fn due(&self, now: Instant) -> bool {
        self.pid.is_none() && self.retry_at.is_none_or(|t| now >= t)
    }

    pub fn heard(&mut self, now: Instant) {
        self.last_rx = Some(now);
    }

    pub fn hung(&self, now: Instant) -> Option<Hung> {
        self.pid?;
        if self.connected {
            let last = self.last_rx.or(self.started)?;
            (now.duration_since(last) > HEARTBEAT_TIMEOUT).then_some(Hung::Silent)
        } else {
            let started = self.started?;
            (now.duration_since(started) > CONNECT_TIMEOUT).then_some(Hung::NeverConnected)
        }
    }
}

/// 1 s, 2 s, 4 s ... capped at [`MAX_BACKOFF`].
pub fn backoff(fails: u32) -> Duration {
    let secs = 1u64 << fails.saturating_sub(1).min(16);
    Duration::from_secs(secs).min(MAX_BACKOFF)
}

/// Magic at the start of `config.dat`, before the sealed blob.
const SEALED_MAGIC: &[u8; 8] = b"BLOCKIT1";

/// The service's config (S9): `config.dat` in the data dir, sealed with a
/// [`SecretStore`] (DPAPI for the service account), with the previous good
/// version kept as `config.dat.bak`. Only the service writes it; changes
/// come from the settings app over the pipe.
///
/// A plain `config.json` next to it is **imported** (sealed, then deleted)
/// when no sealed config exists yet (upgrading from S8), or always in
/// `--console` dev mode. Otherwise it's ignored, so dropping a file in
/// doesn't get around the password.
#[derive(Debug)]
pub struct SealedConfig<S> {
    pub dir: PathBuf,
    store: S,
    /// Import `config.json` even when a sealed config exists (dev mode).
    pub import_always: bool,
    import_stamp: Option<SystemTime>,
}

/// Result of [`SealedConfig::load`].
#[derive(Debug, Clone, PartialEq)]
pub enum Loaded {
    /// Nothing stored yet: fresh install.
    Fresh,
    Config(Config),
    /// `config.dat` was unreadable; this is the backup. Carries the error.
    Backup(Config, String),
}

impl<S: SecretStore> SealedConfig<S> {
    pub fn new(dir: PathBuf, store: S) -> Self {
        Self {
            dir,
            store,
            import_always: false,
            import_stamp: None,
        }
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join("config.dat")
    }

    fn backup(&self) -> PathBuf {
        self.dir.join("config.dat.bak")
    }

    pub fn plain(&self) -> PathBuf {
        self.dir.join("config.json")
    }

    fn read(&self, path: &Path) -> Result<Option<Config>, String> {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        let blob = bytes
            .strip_prefix(SEALED_MAGIC.as_slice())
            .ok_or("not a sealed block it config")?;
        let plain = zeroize::Zeroizing::new(self.store.unseal(blob).map_err(|e| e.to_string())?);
        let text = std::str::from_utf8(&plain).map_err(|e| e.to_string())?;
        Config::from_json(text).map(Some).map_err(|e| e.to_string())
    }

    /// Read the stored config, falling back to the backup. `Err` when
    /// something is stored but no copy reads: the caller keeps protecting
    /// with defaults, and must not offer a first-run password setup.
    pub fn load(&self) -> Result<Loaded, String> {
        match self.read(&self.path()) {
            Ok(Some(c)) => Ok(Loaded::Config(c)),
            Ok(None) => match self.read(&self.backup()) {
                Ok(Some(c)) => Ok(Loaded::Backup(c, "config.dat missing".into())),
                Ok(None) => Ok(Loaded::Fresh),
                Err(e) => Err(format!("config.dat missing, backup unreadable: {e}")),
            },
            Err(e) => match self.read(&self.backup()) {
                Ok(Some(c)) => Ok(Loaded::Backup(c, e)),
                _ => Err(e),
            },
        }
    }

    /// Seal and write `config`; the current file (if it reads) becomes the
    /// backup.
    pub fn save(&self, config: &Config) -> std::io::Result<()> {
        let json = zeroize::Zeroizing::new(
            config
                .to_json()
                .map_err(|e| std::io::Error::other(e.to_string()))?,
        );
        let sealed = self
            .store
            .seal(json.as_bytes())
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        let mut bytes = SEALED_MAGIC.to_vec();
        bytes.extend_from_slice(&sealed);
        std::fs::create_dir_all(&self.dir)?;
        let tmp = self.dir.join("config.dat.tmp");
        std::fs::write(&tmp, &bytes)?;
        let cur = self.path();
        if matches!(self.read(&cur), Ok(Some(_))) {
            let _ = std::fs::remove_file(self.backup());
            let _ = std::fs::rename(&cur, self.backup());
        }
        std::fs::rename(&tmp, &cur)
    }

    /// A `config.json` to import, looked at when its modified time changes.
    /// `Some(Ok)` = import it (the caller saves it sealed, then calls
    /// [`Self::imported`]); `Some(Err)` = present but refused or broken
    /// (reported once per change).
    pub fn poll_import(&mut self, have_sealed: bool) -> Option<Result<Config, String>> {
        let p = self.plain();
        let stamp = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
        if stamp.is_none() || stamp == self.import_stamp {
            self.import_stamp = stamp;
            return None;
        }
        self.import_stamp = stamp;
        if have_sealed && !self.import_always {
            return Some(Err(
                "config.json ignored: settings are changed in the block it. app".into(),
            ));
        }
        let text = match std::fs::read_to_string(&p) {
            Ok(t) => t,
            Err(e) => return Some(Err(e.to_string())),
        };
        Some(Config::from_json(&text).map_err(|e| format!("config.json unreadable: {e}")))
    }

    /// Delete the plain file after a successful import (it may hold a hash).
    pub fn imported(&mut self) {
        let _ = std::fs::remove_file(self.plain());
        self.import_stamp = None;
    }
}

/// Wrong-password throttling for unlocks (all UI connections share it).
/// Five free tries, then 30 s, doubling per further miss, capped at 15 min.
#[derive(Debug, Clone, Default)]
pub struct Lockout {
    pub fails: u32,
    until: Option<Instant>,
}

pub const FREE_TRIES: u32 = 5;
pub const LOCKOUT_BASE: Duration = Duration::from_secs(30);
pub const LOCKOUT_MAX: Duration = Duration::from_secs(15 * 60);

impl Lockout {
    /// `Err(wait)` while locked out.
    pub fn check(&self, now: Instant) -> Result<(), Duration> {
        match self.until {
            Some(t) if now < t => Err(t - now),
            _ => Ok(()),
        }
    }

    pub fn failed(&mut self, now: Instant) {
        self.fails = self.fails.saturating_add(1);
        if self.fails >= FREE_TRIES {
            let n = (self.fails - FREE_TRIES).min(10);
            self.until = Some(now + (LOCKOUT_BASE * (1 << n)).min(LOCKOUT_MAX));
        }
    }

    pub fn succeeded(&mut self) {
        *self = Self::default();
    }
}

/// The streak counter and daily counts (`stats.json`, S15). Counts only.
#[derive(Debug)]
pub struct StatsStore {
    pub path: PathBuf,
    pub streaks: blockit_core::stats::Streaks,
}

impl StatsStore {
    pub fn load(path: PathBuf) -> Self {
        let streaks = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        Self { path, streaks }
    }

    pub fn save(&self) -> std::io::Result<()> {
        write_atomic(
            &self.path,
            serde_json::to_string(&self.streaks)
                .unwrap_or_default()
                .as_bytes(),
        )
    }

    /// What a record means for the stats (`None` = nothing to count).
    pub fn tally_of(r: &Record) -> Option<blockit_core::stats::Tally> {
        use blockit_core::stats::Tally;
        match r {
            Record::Block { event, .. } => Some(Tally::Block(event.category)),
            Record::Paused { .. } => Some(Tally::Pause),
            Record::Struggling { .. } => Some(Tally::Struggling),
            Record::FalseBlockReport { .. } => Some(Tally::Wrong),
            _ => None,
        }
    }
}

/// Recall counts owned by the service (`recall.json`).
#[derive(Debug)]
pub struct RecallStore {
    pub path: PathBuf,
    pub counts: RecallCounts,
}

impl RecallStore {
    pub fn load(path: PathBuf) -> Self {
        let counts = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        Self { path, counts }
    }

    pub fn save(&self) -> std::io::Result<()> {
        write_atomic(
            &self.path,
            serde_json::to_string_pretty(&self.counts)
                .unwrap_or_default()
                .as_bytes(),
        )
    }
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// One line of the local event log (`events.jsonl`). Counts, categories,
/// app names and times only: never titles, URLs, text or pixels. S13 syncs
/// these (blocks to partners, gaps/restarts as tamper alerts).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Record {
    Block {
        session: u32,
        #[serde(flatten)]
        event: BlockEvent,
    },
    /// The agent couldn't reach the service for this long.
    ServiceGap {
        at_ms: i64,
        session: u32,
        from_ms: i64,
        to_ms: i64,
    },
    /// The agent died (or was killed by us for hanging) and was restarted.
    AgentExit {
        at_ms: i64,
        session: u32,
        code: u32,
        /// We killed it because it hung.
        hung: bool,
    },
    ServiceStart {
        at_ms: i64,
        version: String,
        /// The previous run ended with a `ServiceStop` record (S13; absent
        /// in older logs).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        clean: Option<bool>,
    },
    ServiceStop {
        at_ms: i64,
        /// `shutdown` (Windows is shutting down), `stop` (someone stopped
        /// the service), `uninstall`, `update`, `console` (S13).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// The PC is going to sleep / woke up (S13: a clean silence).
    Suspend {
        at_ms: i64,
    },
    Wake {
        at_ms: i64,
    },
    /// A partner's "reset local password" command set a new password.
    PasswordReset {
        at_ms: i64,
    },
    /// A remote command was applied or rejected (S13).
    RemoteCommand {
        at_ms: i64,
        seq: u64,
        command: String,
        applied: bool,
    },
    /// Online features were turned off in the app (with the password).
    RemoteOff {
        at_ms: i64,
    },
    UnblockRequest {
        at_ms: i64,
        session: u32,
        app: String,
    },
    /// "Ask to update" on the locked screen.
    UpdateRequested {
        at_ms: i64,
        version: String,
    },
    FalseBlockReport {
        at_ms: i64,
        session: u32,
        app: String,
        /// S17c: the partner is asked (Parent mode or "Ask me"), so no
        /// "marked wrong" push (the request has its own).
        #[serde(default)]
        ask: bool,
        /// S17c: which use today (1 = first), from the PC's local day: the
        /// partner's push says "2nd today".
        #[serde(default)]
        nth: u32,
    },
    /// Settings saved from the app (which sections changed, not values).
    SettingsChanged {
        at_ms: i64,
        sections: Vec<String>,
    },
    PasswordSet {
        at_ms: i64,
    },
    PasswordChanged {
        at_ms: i64,
    },
    /// A wrong password in the settings app.
    UnlockFailed {
        at_ms: i64,
        fails: u32,
    },
    Paused {
        at_ms: i64,
        until_ms: i64,
    },
    Resumed {
        at_ms: i64,
    },
    /// A system protection (`hosts`, `browser_policies`, `dns`) was
    /// changed outside block it. and put back (S10).
    ProtectionRestored {
        at_ms: i64,
        part: String,
    },
    /// The app approved an uninstall/update (S11): `password`, `token` or
    /// `no_password`.
    UninstallApproved {
        at_ms: i64,
        via: String,
        until_ms: i64,
    },
    /// An uninstall without approval was stopped: `by` = `installer`
    /// (the MSI) or `service_control` (someone sent the uninstall control).
    UninstallRefused {
        at_ms: i64,
        by: String,
    },
    /// An approved uninstall (or update) is taking block it. away.
    UninstallStarted {
        at_ms: i64,
        upgrade: bool,
    },
    /// S15: "I'm struggling" was pressed (in the app or on a block card).
    Struggling {
        at_ms: i64,
        #[serde(default)]
        from_card: bool,
    },
}

impl Record {
    /// When it happened (Unix ms).
    pub fn at_ms(&self) -> i64 {
        match self {
            Self::Block { event, .. } => event.at_ms,
            Self::ServiceGap { at_ms, .. }
            | Self::AgentExit { at_ms, .. }
            | Self::ServiceStart { at_ms, .. }
            | Self::ServiceStop { at_ms, .. }
            | Self::Suspend { at_ms }
            | Self::Wake { at_ms }
            | Self::PasswordReset { at_ms }
            | Self::RemoteCommand { at_ms, .. }
            | Self::RemoteOff { at_ms }
            | Self::UnblockRequest { at_ms, .. }
            | Self::UpdateRequested { at_ms, .. }
            | Self::FalseBlockReport { at_ms, .. }
            | Self::SettingsChanged { at_ms, .. }
            | Self::PasswordSet { at_ms }
            | Self::PasswordChanged { at_ms }
            | Self::UnlockFailed { at_ms, .. }
            | Self::Paused { at_ms, .. }
            | Self::Resumed { at_ms }
            | Self::ProtectionRestored { at_ms, .. }
            | Self::UninstallApproved { at_ms, .. }
            | Self::UninstallRefused { at_ms, .. }
            | Self::UninstallStarted { at_ms, .. }
            | Self::Struggling { at_ms, .. } => *at_ms,
        }
    }
}

/// Append-only JSON-lines log, rotated to `*.1.jsonl` at `max_bytes`.
#[derive(Debug)]
pub struct EventLog {
    pub path: PathBuf,
    pub max_bytes: u64,
}

impl EventLog {
    pub fn append(&self, r: &Record) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        if std::fs::metadata(&self.path).is_ok_and(|m| m.len() >= self.max_bytes) {
            let old = self.path.with_extension("1.jsonl");
            let _ = std::fs::remove_file(&old);
            std::fs::rename(&self.path, &old)?;
        }
        let mut line = serde_json::to_vec(r)?;
        line.push(b'\n');
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?
            .write_all(&line)
    }
}

/// What may be logged from an agent's block event: the domain only when the
/// owner turned domain reporting on.
pub fn redact(mut e: BlockEvent, config: &Config) -> BlockEvent {
    if !config.reporting.include_domains {
        e.domain = None;
    }
    e
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use blockit_core::event::{Action, Category, Source};

    const S: Duration = Duration::from_secs(1);

    #[test]
    fn backoff_grows_and_caps() {
        assert_eq!(backoff(1), S);
        assert_eq!(backoff(2), 2 * S);
        assert_eq!(backoff(4), 8 * S);
        assert_eq!(backoff(10), MAX_BACKOFF);
        assert_eq!(backoff(u32::MAX), MAX_BACKOFF);
    }

    #[test]
    fn crash_loop_backs_off_and_stable_run_resets() {
        let t0 = Instant::now();
        let mut w = Watch::default();
        assert!(w.due(t0));
        w.launched(10, t0);
        assert!(!w.due(t0));
        // Killed after 1 s: wait 1 s.
        assert_eq!(w.exited(1, t0 + S), S);
        assert!(!w.due(t0 + S));
        assert!(w.due(t0 + 2 * S));
        w.launched(11, t0 + 2 * S);
        // Again quickly: 2 s.
        assert_eq!(w.exited(1, t0 + 3 * S), 2 * S);
        w.launched(12, t0 + 5 * S);
        // Ran for a long time, then killed: restart at once.
        let late = t0 + 5 * S + STABLE_AFTER;
        assert_eq!(w.exited(1, late), Duration::ZERO);
        assert!(w.due(late));
        assert_eq!(w.restarts, 3);
    }

    #[test]
    fn restart_request_is_not_a_crash() {
        let t0 = Instant::now();
        let mut w = Watch {
            fails: 5,
            ..Watch::default()
        };
        w.launched(1, t0);
        assert_eq!(w.exited(AGENT_EXIT_RESTART, t0 + S), Duration::ZERO);
        assert_eq!(w.fails, 0);
    }

    #[test]
    fn hang_detection() {
        let t0 = Instant::now();
        let mut w = Watch::default();
        assert_eq!(w.hung(t0), None);
        w.launched(1, t0);
        assert_eq!(w.hung(t0 + 10 * S), None);
        assert_eq!(w.hung(t0 + CONNECT_TIMEOUT + S), Some(Hung::NeverConnected));
        w.connected = true;
        w.heard(t0 + 5 * S);
        assert_eq!(w.hung(t0 + 20 * S), None);
        assert_eq!(
            w.hung(t0 + 5 * S + HEARTBEAT_TIMEOUT + S),
            Some(Hung::Silent)
        );
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("blockit-svc-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d.join(name)
    }

    /// XOR "sealing" that fails without its marker byte, for tests.
    #[derive(Debug)]
    pub struct Fake;
    impl SecretStore for Fake {
        fn seal(&self, p: &[u8]) -> blockit_core::platform::PlatformResult<Vec<u8>> {
            let mut v = vec![0xA5];
            v.extend(p.iter().map(|b| b ^ 0x5A));
            Ok(v)
        }
        fn unseal(&self, s: &[u8]) -> blockit_core::platform::PlatformResult<Vec<u8>> {
            match s.split_first() {
                Some((0xA5, rest)) => Ok(rest.iter().map(|b| b ^ 0x5A).collect()),
                _ => Err(blockit_core::platform::PlatformError::Other("bad".into())),
            }
        }
    }

    fn tmp_dir(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("blockit-svc-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn sealed_config_round_trip_backup_and_corruption() {
        let dir = tmp_dir("sealed");
        let s = SealedConfig::new(dir.clone(), Fake);
        assert_eq!(s.load().unwrap(), Loaded::Fresh);
        let mut a = Config::default();
        a.protection.close_tab = true;
        s.save(&a).unwrap();
        let raw = std::fs::read(s.path()).unwrap();
        assert!(raw.starts_with(SEALED_MAGIC));
        assert!(!String::from_utf8_lossy(&raw).contains("close_tab"));
        assert_eq!(s.load().unwrap(), Loaded::Config(a.clone()));
        let mut b = a.clone();
        b.strictness = blockit_core::config::Strictness::Strict;
        s.save(&b).unwrap();
        assert_eq!(s.load().unwrap(), Loaded::Config(b.clone()));
        // Corrupt the current file: the backup (a) is used.
        std::fs::write(s.path(), b"BLOCKIT1junk").unwrap();
        assert!(matches!(s.load().unwrap(), Loaded::Backup(c, _) if c == a));
        // Saving now must not turn the broken file into the backup.
        s.save(&b).unwrap();
        assert_eq!(s.load().unwrap(), Loaded::Config(b.clone()));
        std::fs::write(s.path(), b"x").unwrap();
        assert!(matches!(s.load().unwrap(), Loaded::Backup(c, _) if c == a));
        // Both broken: an error, never "fresh".
        std::fs::write(dir.join("config.dat.bak"), b"y").unwrap();
        assert!(s.load().is_err());
        // Current missing, backup readable.
        std::fs::remove_file(s.path()).unwrap();
        std::fs::remove_file(dir.join("config.dat.bak")).unwrap();
        s.save(&a).unwrap();
        s.save(&b).unwrap();
        std::fs::remove_file(s.path()).unwrap();
        assert!(matches!(s.load().unwrap(), Loaded::Backup(c, _) if c == a));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn plain_config_imported_only_when_allowed() {
        let dir = tmp_dir("import");
        let mut s = SealedConfig::new(dir.clone(), Fake);
        assert_eq!(s.poll_import(false), None);
        let mut c = Config::default();
        c.protection.close_tab = true;
        std::fs::write(s.plain(), c.to_json().unwrap()).unwrap();
        assert_eq!(s.poll_import(false), Some(Ok(c.clone())));
        s.imported();
        assert!(!s.plain().exists());
        // With a sealed config, a dropped-in file is refused (reported once).
        std::fs::write(s.plain(), c.to_json().unwrap()).unwrap();
        assert!(matches!(s.poll_import(true), Some(Err(_))));
        assert_eq!(s.poll_import(true), None);
        assert!(s.plain().exists());
        // Dev mode reads it (after it changes); a broken one is an error.
        s.import_always = true;
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(s.plain(), "{ broken").unwrap();
        assert!(matches!(s.poll_import(true), Some(Err(e)) if e.contains("unreadable")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn lockout_after_five_misses_and_grows() {
        let t0 = Instant::now();
        let mut l = Lockout::default();
        for _ in 0..4 {
            l.failed(t0);
            assert!(l.check(t0).is_ok());
        }
        l.failed(t0);
        assert_eq!(l.check(t0), Err(LOCKOUT_BASE));
        assert!(l.check(t0 + LOCKOUT_BASE).is_ok());
        l.failed(t0 + LOCKOUT_BASE);
        assert_eq!(l.check(t0 + LOCKOUT_BASE), Err(2 * LOCKOUT_BASE));
        for _ in 0..20 {
            l.failed(t0);
        }
        assert_eq!(l.check(t0), Err(LOCKOUT_MAX));
        l.succeeded();
        assert!(l.check(t0).is_ok());
    }

    #[test]
    fn event_log_rotates_and_redacts() {
        let p = tmp("events.jsonl");
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_file(p.with_extension("1.jsonl"));
        let log = EventLog {
            path: p.clone(),
            max_bytes: 200,
        };
        let ev = BlockEvent {
            at_ms: 1,
            category: Category::AdultDomain,
            source: Source::BrowserUrl,
            action: Action::BlockCard,
            app: "msedge.exe".into(),
            domain: Some("example.com".into()),
        };
        let ev = redact(ev, &Config::default());
        assert_eq!(ev.domain, None);
        for _ in 0..5 {
            log.append(&Record::Block {
                session: 1,
                event: ev.clone(),
            })
            .unwrap();
        }
        assert!(p.with_extension("1.jsonl").exists());
        let text = std::fs::read_to_string(&p).unwrap();
        let first = text.lines().next().unwrap();
        assert!(first.contains(r#""kind":"block""#), "{first}");
        assert!(first.contains(r#""app":"msedge.exe""#), "{first}");
        let back: Record = serde_json::from_str(first).unwrap();
        assert!(matches!(back, Record::Block { session: 1, .. }));
    }

    #[test]
    fn recall_store_round_trip() {
        let p = tmp("recall.json");
        let _ = std::fs::remove_file(&p);
        let mut s = RecallStore::load(p.clone());
        s.counts
            .add(blockit_core::config::Strictness::Standard, true, true, 9);
        s.save().unwrap();
        assert_eq!(RecallStore::load(p).counts, s.counts);
    }
}
