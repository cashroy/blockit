//! In-use recall counter (see [`blockit_core::stats::RecallCounts`]).
//!
//! A blocklisted-domain block opens a probe on that window. Pixel
//! observations for the window during [`PROBE`] mark it as a hit (or weak).
//! When the probe ends with the window still open it is counted; probes whose
//! window closed early are dropped (e.g. `protection.close_tab`), so a quick
//! close can't count as a miss or a hit. Counts only, kept on this PC.

use blockit_core::config::Strictness;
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

#[derive(Debug, Default)]
pub struct RecallProbes {
    open: BTreeMap<WindowId, Probe>,
    pub counts: RecallCounts,
    /// Counts changed since the last save.
    pub dirty: bool,
}

impl RecallProbes {
    pub fn new(counts: RecallCounts) -> Self {
        Self {
            counts,
            ..Self::default()
        }
    }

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

    /// Count probes that ran their full time.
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
            if self.counts.since == 0 {
                self.counts.since = unix_now;
            }
            let t = self.counts.tier_mut(p.strictness);
            t.domain_blocks += 1;
            t.pixel_hits += (p.best == CropVerdict::Positive) as u64;
            t.pixel_weak += (p.best >= CropVerdict::Weak) as u64;
            self.dirty = true;
        }
    }
}

/// `%LOCALAPPDATA%\blockit\recall.json` (S8 moves stats to the service).
pub fn default_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("blockit").join("recall.json"))
}

pub fn load(path: &std::path::Path) -> RecallCounts {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save(path: &std::path::Path, c: &RecallCounts) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(c).unwrap_or_default())?;
    std::fs::rename(&tmp, path)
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
        r.observe(b, CropVerdict::Positive, t0 + PROBE + Duration::from_secs(1));
        r.forget(c);
        r.tick(t0 + Duration::from_secs(5), 100);
        assert_eq!(r.counts.standard.domain_blocks, 0);
        r.tick(t0 + PROBE + Duration::from_secs(2), 100);
        assert!(!r.active());
        let s = r.counts.standard;
        assert_eq!((s.domain_blocks, s.pixel_hits, s.pixel_weak), (2, 1, 2));
        assert_eq!(r.counts.strict.domain_blocks, 0);
        assert_eq!(r.counts.since, 100);
        assert!(r.dirty);
    }
}
