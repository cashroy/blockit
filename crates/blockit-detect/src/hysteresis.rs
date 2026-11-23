//! Hysteresis: when a stream of yes/no verdicts turns into "blocked" and back.
//!
//! Blocking needs `block_after` positive observations in a row (1 for certain
//! signals like a blocklisted domain; more for noisy pixel signals in S5).
//! Clearing needs `clear_after` clean observations in a row **and** at least
//! `clear_hold` since the last positive one, so a page that flickers clean for
//! a moment while loading never uncovers.

use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HysteresisConfig {
    pub block_after: u32,
    pub clear_after: u32,
    pub clear_hold: Duration,
}

impl HysteresisConfig {
    /// Context signals (process, title, URL, UIA text): block at once; clear
    /// after two clean reads at least a second apart from the last hit.
    pub const CONTEXT: Self = Self {
        block_after: 1,
        clear_after: 2,
        clear_hold: Duration::from_millis(1000),
    };
}

/// State change reported by [`Hysteresis::observe`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Blocked,
    Cleared,
}

#[derive(Debug, Clone)]
pub struct Hysteresis {
    cfg: HysteresisConfig,
    blocked: bool,
    positives: u32,
    cleans: u32,
    last_positive: Option<Instant>,
}

impl Hysteresis {
    pub fn new(cfg: HysteresisConfig) -> Self {
        Self {
            cfg,
            blocked: false,
            positives: 0,
            cleans: 0,
            last_positive: None,
        }
    }

    pub fn is_blocked(&self) -> bool {
        self.blocked
    }

    /// Feed one observation taken at `now`.
    pub fn observe(&mut self, positive: bool, now: Instant) -> Option<Change> {
        if positive {
            self.cleans = 0;
            self.positives = self.positives.saturating_add(1);
            self.last_positive = Some(now);
            if !self.blocked && self.positives >= self.cfg.block_after.max(1) {
                self.blocked = true;
                return Some(Change::Blocked);
            }
        } else {
            self.positives = 0;
            self.cleans = self.cleans.saturating_add(1);
            let held = self
                .last_positive
                .is_none_or(|t| now.saturating_duration_since(t) >= self.cfg.clear_hold);
            if self.blocked && self.cleans >= self.cfg.clear_after.max(1) && held {
                self.blocked = false;
                return Some(Change::Cleared);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn context_blocks_at_once_and_clears_slowly() {
        let t0 = Instant::now();
        let mut h = Hysteresis::new(HysteresisConfig::CONTEXT);
        assert_eq!(h.observe(false, t0), None);
        assert_eq!(h.observe(true, t0), Some(Change::Blocked));
        assert_eq!(h.observe(true, t0 + 100 * MS), None);
        // One clean read is not enough, nor are two inside the hold time.
        assert_eq!(h.observe(false, t0 + 200 * MS), None);
        assert_eq!(h.observe(false, t0 + 400 * MS), None);
        assert!(h.is_blocked());
        assert_eq!(h.observe(false, t0 + 1100 * MS), Some(Change::Cleared));
        assert!(!h.is_blocked());
    }

    #[test]
    fn flicker_does_not_uncover() {
        let t0 = Instant::now();
        let mut h = Hysteresis::new(HysteresisConfig::CONTEXT);
        h.observe(true, t0);
        assert_eq!(h.observe(false, t0 + 1500 * MS), None);
        // Positive again resets the clean run.
        assert_eq!(h.observe(true, t0 + 1600 * MS), None);
        assert_eq!(h.observe(false, t0 + 2700 * MS), None);
        assert_eq!(h.observe(false, t0 + 2800 * MS), Some(Change::Cleared));
    }

    #[test]
    fn noisy_signal_needs_a_run() {
        let t0 = Instant::now();
        let mut h = Hysteresis::new(HysteresisConfig {
            block_after: 3,
            clear_after: 5,
            clear_hold: Duration::ZERO,
        });
        assert_eq!(h.observe(true, t0), None);
        assert_eq!(h.observe(true, t0), None);
        assert_eq!(h.observe(false, t0), None); // run broken
        assert_eq!(h.observe(true, t0), None);
        assert_eq!(h.observe(true, t0), None);
        assert_eq!(h.observe(true, t0), Some(Change::Blocked));
        for _ in 0..4 {
            assert_eq!(h.observe(false, t0), None);
        }
        assert_eq!(h.observe(false, t0), Some(Change::Cleared));
    }
}
