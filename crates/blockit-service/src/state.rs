//! OS-independent service state: the agent watchdog rules, the config file,
//! the recall counts and the local event log. Pure enough to unit-test.

use blockit_core::config::Config;
use blockit_core::event::BlockEvent;
use blockit_core::ipc::{AGENT_EXIT_RESTART, PEER_TIMEOUT_SECS};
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

/// `config.json` in the data dir, re-read when its modified time changes.
#[derive(Debug)]
pub struct ConfigFile {
    pub path: PathBuf,
    stamp: Option<SystemTime>,
    seen: bool,
}

impl ConfigFile {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            stamp: None,
            seen: false,
        }
    }

    /// `Some(config)` when the file changed since the last call. A missing
    /// file means defaults; a broken file keeps what we had (fail closed:
    /// a bad edit must not switch protection off) and returns the error.
    pub fn poll(&mut self) -> Result<Option<Config>, String> {
        let stamp = std::fs::metadata(&self.path)
            .and_then(|m| m.modified())
            .ok();
        if self.seen && stamp == self.stamp {
            return Ok(None);
        }
        self.seen = true;
        self.stamp = stamp;
        if stamp.is_none() {
            // Missing (first look, or deleted): defaults.
            return Ok(Some(Config::default()));
        }
        let text = std::fs::read_to_string(&self.path).map_err(|e| e.to_string())?;
        Config::from_json(&text)
            .map(Some)
            .map_err(|e| e.to_string())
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
    },
    ServiceStop {
        at_ms: i64,
    },
    UnblockRequest {
        at_ms: i64,
        session: u32,
        app: String,
    },
    FalseBlockReport {
        at_ms: i64,
        session: u32,
        app: String,
    },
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
mod tests {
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

    #[test]
    fn config_file_missing_broken_and_changed() {
        let p = tmp("config.json");
        let _ = std::fs::remove_file(&p);
        let mut f = ConfigFile::new(p.clone());
        assert_eq!(f.poll().unwrap(), Some(Config::default()));
        assert_eq!(f.poll().unwrap(), None);
        std::fs::write(&p, "{ not json").unwrap();
        assert!(f.poll().is_err());
        // Unchanged broken file: no new error, no new config.
        assert_eq!(f.poll().unwrap(), None);
        std::thread::sleep(Duration::from_millis(20));
        let mut c = Config::default();
        c.protection.close_tab = true;
        std::fs::write(&p, c.to_json().unwrap()).unwrap();
        assert_eq!(f.poll().unwrap(), Some(c));
        std::fs::remove_file(&p).unwrap();
        assert_eq!(f.poll().unwrap(), Some(Config::default()));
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
