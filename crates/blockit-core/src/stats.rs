//! Local, privacy-safe counters. Counts only: never URLs, titles, text,
//! images or app names.

use crate::config::Strictness;
use serde::{Deserialize, Serialize};

/// In-use recall check for pixel scanning.
///
/// There is no explicit eval set (owner decision 2026-11-25), so recall
/// can't be measured offline. Instead, every time a blocklisted adult domain
/// blocks a window (a high-precision signal), the agent watches whether the
/// pixel scan also flags that window within a few seconds. The overlay is
/// excluded from capture, so the scan still sees the page underneath.
/// `pixel_hits / domain_blocks` estimates pixel recall on real explicit
/// pages, per strictness.
///
/// Caveat: blocklisted sites aren't all explicit on every page (a home page
/// may be text and logos), so this is a lower bound.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecallCounts {
    /// Unix seconds of the first counted probe.
    pub since: u64,
    pub relaxed: RecallTier,
    pub standard: RecallTier,
    pub strict: RecallTier,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecallTier {
    /// Domain blocks whose window stayed open for the whole probe.
    pub domain_blocks: u64,
    /// Of those, how many the pixel scan flagged as positive (would block).
    pub pixel_hits: u64,
    /// Of those, how many it flagged at least weakly (suspicious crop).
    pub pixel_weak: u64,
}

impl RecallTier {
    /// `pixel_hits / domain_blocks`, or `None` with no probes yet.
    pub fn recall(&self) -> Option<f64> {
        (self.domain_blocks > 0).then(|| self.pixel_hits as f64 / self.domain_blocks as f64)
    }
}

impl RecallCounts {
    pub fn tier(&self, s: Strictness) -> &RecallTier {
        match s {
            Strictness::Relaxed => &self.relaxed,
            Strictness::Standard => &self.standard,
            Strictness::Strict => &self.strict,
        }
    }

    pub fn tier_mut(&mut self, s: Strictness) -> &mut RecallTier {
        match s {
            Strictness::Relaxed => &mut self.relaxed,
            Strictness::Standard => &mut self.standard,
            Strictness::Strict => &mut self.strict,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_tolerates_missing_fields() {
        let mut c = RecallCounts::default();
        c.tier_mut(Strictness::Standard).domain_blocks = 4;
        c.tier_mut(Strictness::Standard).pixel_hits = 3;
        let s = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<RecallCounts>(&s).unwrap(), c);
        let old: RecallCounts = serde_json::from_str(r#"{"standard":{"domain_blocks":2}}"#).unwrap();
        assert_eq!(old.standard.domain_blocks, 2);
        assert_eq!(c.tier(Strictness::Standard).recall(), Some(0.75));
        assert_eq!(c.tier(Strictness::Strict).recall(), None);
    }
}
