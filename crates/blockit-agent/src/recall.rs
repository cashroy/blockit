//! In-use recall probes (see [`blockit_core::stats::RecallCounts`]).
//!
//! A blocklisted-domain block opens a probe on that window. Pixel
//! observations for the window during [`PROBE`] mark it as a hit (or weak).
//! When the probe ends with the window still open it becomes a [`Sample`];
//! probes whose window closed early are dropped (e.g. `protection.close_tab`),
//! so a quick close can't count as a miss or a hit. Since S8 the **service
//! owns the counts**: the watcher sends each sample over the pipe.

use blockit_core::config::Strictness;
use blockit_core::ipc::AgentToService;
use blockit_core::platform::WindowId;
use blockit_core::stats::RecallCounts;
use blockit_detect::image::CropVerdict;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// How long pixels get to flag a domain-blocked window.
pub const PROBE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy)]
struct Probe {
    start: Instant,
    strictness: Strictness,
    best: CropVerdict,
}

/// One finished probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    pub strictness: Strictness,
    pub hit: bool,
    pub weak: bool,
}

impl Sample {
    pub fn message(self) -> AgentToService {
        AgentToService::RecallSample {
            strictness: self.strictness,
            hit: self.hit,
            weak: self.weak,
        }
    }
}

#[derive(Debug, Default)]
pub struct RecallProbes {
    open: BTreeMap<WindowId, Probe>,
    /// Finished probes not yet sent to the service.
    pub finished: Vec<Sample>,
    /// This run's own counts (`--verbose` only; the service has the totals).
    pub session: RecallCounts,
}

impl RecallProbes {
    /// A blocklisted domain just blocked `window`.
    pub fn start(&mut self, window: WindowId, strictness: Strictness, now: Instant) {
        self.open.entry(window).or_insert(Probe {
            start: now,
            strictness,
            best: CropVerdict::Clean,
        });
    }

    /// A probe is running (the scan thread should rescan so it sees the
    /// page under the overlay).
    pub fn active(&self) -> bool {
        !self.open.is_empty()
    }

    /// What one scan saw in `window`.
    pub fn observe(&mut self, window: WindowId, verdict: CropVerdict, now: Instant) {
        if let Some(p) = self.open.get_mut(&window)
            && now.duration_since(p.start) <= PROBE
        {
            p.best = p.best.max(verdict);
        }
    }

    /// Drop every open probe uncounted (stream mode: the scan can't see
    /// under a capture-visible card).
    pub fn cancel_all(&mut self) {
        self.open.clear();
    }

    /// The window closed: drop its probe uncounted.
    pub fn forget(&mut self, window: WindowId) {
        self.open.remove(&window);
    }

    /// Finish probes that ran their full time.
    pub fn tick(&mut self, now: Instant, unix_now: u64) {
        let done: Vec<WindowId> = self
            .open
            .iter()
            .filter(|(_, p)| now.duration_since(p.start) > PROBE)
            .map(|(w, _)| *w)
            .collect();
        for w in done {
            let Some(p) = self.open.remove(&w) else {
                continue;
            };
            let s = Sample {
                strictness: p.strictness,
                hit: p.best == CropVerdict::Positive,
                weak: p.best >= CropVerdict::Weak,
            };
            self.session.add(s.strictness, s.hit, s.weak, unix_now);
            self.finished.push(s);
        }
    }
}

/// Where S6/S7 agents kept the counts (`%LOCALAPPDATA%\blockit\recall.json`).
/// Sent to the service once ([`AgentToService::RecallImport`]) and deleted.
pub fn legacy_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("blockit").join("recall.json"))
}

pub fn load(path: &std::path::Path) -> Option<RecallCounts> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_full_probes_only() {
        let mut r = RecallProbes::default();
        let t0 = Instant::now();
        let (a, b, c) = (WindowId(1), WindowId(2), WindowId(3));
        r.start(a, Strictness::Standard, t0);
        r.start(b, Strictness::Standard, t0);
        r.start(c, Strictness::Strict, t0);
        assert!(r.active());
        r.observe(a, CropVerdict::Positive, t0 + Duration::from_secs(2));
        r.observe(b, CropVerdict::Weak, t0 + Duration::from_secs(3));
        // Too late to count.
        r.observe(
            b,
            CropVerdict::Positive,
            t0 + PROBE + Duration::from_secs(1),
        );
        r.forget(c);
        r.tick(t0 + Duration::from_secs(5), 100);
        assert!(r.finished.is_empty());
        r.tick(t0 + PROBE + Duration::from_secs(2), 100);
        assert!(!r.active());
        let mut got = r.finished.clone();
        got.sort_by_key(|s| (s.hit, s.weak));
        let st = Strictness::Standard;
        assert_eq!(
            got,
            vec![
                Sample {
                    strictness: st,
                    hit: false,
                    weak: true
                },
                Sample {
                    strictness: st,
                    hit: true,
                    weak: true
                },
            ]
        );
        let s = r.session.standard;
        assert_eq!((s.domain_blocks, s.pixel_hits, s.pixel_weak), (2, 1, 2));
        assert_eq!(r.session.strict.domain_blocks, 0);
        assert_eq!(r.session.since, 100);
    }
}
