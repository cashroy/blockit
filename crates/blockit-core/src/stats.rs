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
    /// Count one finished probe.
    pub fn add(&mut self, s: Strictness, hit: bool, weak: bool, unix_now: u64) {
        if self.since == 0 {
            self.since = unix_now;
        }
        let t = self.tier_mut(s);
        t.domain_blocks += 1;
        t.pixel_hits += hit as u64;
        t.pixel_weak += (weak || hit) as u64;
    }

    /// Add another set of counts (an old local file being imported).
    pub fn merge(&mut self, other: &RecallCounts) {
        if other.since != 0 && (self.since == 0 || other.since < self.since) {
            self.since = other.since;
        }
        for s in [
            Strictness::Relaxed,
            Strictness::Standard,
            Strictness::Strict,
        ] {
            let o = *other.tier(s);
            let t = self.tier_mut(s);
            t.domain_blocks += o.domain_blocks;
            t.pixel_hits += o.pixel_hits;
            t.pixel_weak += o.pixel_weak;
        }
    }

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

/// Days since 1970-01-01 for a civil date (proleptic Gregorian). Used for
/// local calendar days: the caller passes the local date.
pub fn days_from_civil(y: i32, m: u32, d: u32) -> i32 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m as i32 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i32 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// What happened on one local day. Counts only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DayCounts {
    /// Every block (sites, images, text).
    pub blocks: u32,
    /// Blocklisted adult sites.
    pub sites: u32,
    /// Pixel (image/video) blocks.
    pub images: u32,
    /// Explicit or suggestive text.
    pub text: u32,
    pub pauses: u32,
    /// "I'm struggling" presses.
    pub struggling: u32,
    /// S17c: "This is wrong" used (after the wait).
    pub wrong: u32,
}

impl DayCounts {
    pub fn add(&mut self, o: &DayCounts) {
        self.blocks += o.blocks;
        self.sites += o.sites;
        self.images += o.images;
        self.text += o.text;
        self.pauses += o.pauses;
        self.struggling += o.struggling;
        self.wrong += o.wrong;
    }
}

/// Days of history kept.
pub const KEEP_DAYS: i32 = 120;

/// The streak counter and daily history (S15), kept by the service in
/// `stats.json`.
///
/// **Streak rule**: whole days since the last block of a blocklisted adult
/// site or explicit text. Pixel-only blocks don't break it: the image model
/// still has false positives (~0.45% per image, S5) and a streak shouldn't
/// end because of the model; S16's own model may change that. Pauses and
/// "I'm struggling" are counted, never punished.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Streaks {
    /// Local day the current streak started (`None` = nothing seen yet).
    pub start_day: Option<i32>,
    /// Longest streak so far, in days.
    pub best_days: u32,
    /// Local day → counts (the last [`KEEP_DAYS`]).
    pub days: std::collections::BTreeMap<i32, DayCounts>,
    /// Local day the last weekly partner summary covered (S15).
    pub summary_day: Option<i32>,
}

/// What a recorded event means for the stats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tally {
    Block(crate::event::Category),
    Pause,
    Struggling,
    /// S17c: "This is wrong" used.
    Wrong,
}

impl Streaks {
    /// Start counting (first run): the streak begins today.
    pub fn begin(&mut self, today: i32) {
        if self.start_day.is_none() {
            self.start_day = Some(today);
        }
    }

    pub fn current_days(&self, today: i32) -> u32 {
        self.start_day.map_or(0, |s| (today - s).max(0) as u32)
    }

    pub fn best(&self, today: i32) -> u32 {
        self.best_days.max(self.current_days(today))
    }

    /// Count one event on `day` (local). Returns true when it ended a streak.
    pub fn tally(&mut self, t: Tally, day: i32) -> bool {
        use crate::event::Category;
        self.begin(day);
        let d = self.days.entry(day).or_default();
        let mut broke = false;
        match t {
            Tally::Block(c) => {
                d.blocks += 1;
                match c {
                    Category::AdultDomain => d.sites += 1,
                    Category::ExplicitImage => d.images += 1,
                    Category::ExplicitText | Category::Suggestive => d.text += 1,
                }
                if matches!(c, Category::AdultDomain | Category::ExplicitText) {
                    self.best_days = self.best(day);
                    self.start_day = Some(day);
                    broke = true;
                }
            }
            Tally::Pause => d.pauses += 1,
            Tally::Struggling => d.struggling += 1,
            Tally::Wrong => d.wrong += 1,
        }
        let oldest = day - KEEP_DAYS;
        self.days.retain(|k, _| *k > oldest);
        broke
    }

    /// Sum of the `n` days ending with `today`.
    pub fn sum(&self, today: i32, n: i32) -> DayCounts {
        let mut out = DayCounts::default();
        for (_, c) in self.days.range(today - n + 1..=today) {
            out.add(c);
        }
        out
    }

    /// The last `n` days, oldest first (zero days included).
    pub fn series(&self, today: i32, n: i32) -> Vec<(i32, DayCounts)> {
        (today - n + 1..=today)
            .map(|d| (d, self.days.get(&d).copied().unwrap_or_default()))
            .collect()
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
        let old: RecallCounts =
            serde_json::from_str(r#"{"standard":{"domain_blocks":2}}"#).unwrap();
        assert_eq!(old.standard.domain_blocks, 2);
        assert_eq!(c.tier(Strictness::Standard).recall(), Some(0.75));
        assert_eq!(c.tier(Strictness::Strict).recall(), None);
    }

    #[test]
    fn civil_days() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2026, 12, 2) - days_from_civil(2026, 11, 25), 7);
        assert_eq!(days_from_civil(2024, 3, 1) - days_from_civil(2024, 2, 28), 2);
        assert_eq!(days_from_civil(2000, 1, 1), 10_957);
    }

    #[test]
    fn streak_breaks_on_sites_and_text_only() {
        use crate::event::Category;
        let mut s = Streaks::default();
        s.begin(100);
        assert_eq!(s.current_days(107), 7);
        assert!(!s.tally(Tally::Block(Category::ExplicitImage), 107));
        assert!(!s.tally(Tally::Pause, 107));
        assert!(!s.tally(Tally::Struggling, 107));
        assert_eq!(s.current_days(107), 7);
        assert!(s.tally(Tally::Block(Category::AdultDomain), 108));
        assert_eq!(s.current_days(108), 0);
        assert_eq!(s.best(108), 8);
        assert_eq!(s.current_days(110), 2);
        let w = s.sum(108, 7);
        assert_eq!((w.blocks, w.sites, w.images, w.pauses, w.struggling), (2, 1, 1, 1, 1));
        assert_eq!(s.series(108, 3).len(), 3);
        // Old days are dropped.
        s.tally(Tally::Pause, 108 + KEEP_DAYS + 1);
        assert!(!s.days.contains_key(&107));
    }

    #[test]
    fn add_and_merge() {
        let mut a = RecallCounts::default();
        a.add(Strictness::Standard, true, false, 50);
        a.add(Strictness::Standard, false, true, 60);
        a.add(Strictness::Strict, false, false, 70);
        assert_eq!(a.since, 50);
        let s = a.standard;
        assert_eq!((s.domain_blocks, s.pixel_hits, s.pixel_weak), (2, 1, 2));
        let mut b = RecallCounts::default();
        b.add(Strictness::Standard, true, true, 10);
        b.merge(&a);
        assert_eq!(b.since, 10);
        assert_eq!(b.standard.domain_blocks, 3);
        assert_eq!(b.strict.domain_blocks, 1);
    }
}
