//! Offline decision replay + threshold tuning.
//!
//! The eval runs the models once in record mode (detector on everything above
//! the record floor) and keeps per-crop scores. Any [`Thresholds`] can then be
//! replayed through the same cascade + [`Voter`] the agent uses, so a grid
//! search per strictness costs no extra inference.

use crate::data::Label;
use crate::screen::Placement;
use blockit_detect::image::score::{ClassScores, CropVerdict, apply_check, judge};
use blockit_detect::image::{Thresholds, Voter};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CropRec {
    pub explicit: f32,
    pub sexy: f32,
    pub det: Option<[f32; 3]>,
    /// S16 checker score (absent in older trial files).
    #[serde(default)]
    pub check: Option<f32>,
}

/// One item shown in one placement: a scan per frame the gate passed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Trial {
    pub item: usize,
    pub label: Label,
    pub category: String,
    pub placement: Placement,
    pub scans: Vec<Vec<CropRec>>,
}

fn verdict(scan: &[CropRec], t: &Thresholds) -> CropVerdict {
    scan.iter()
        .map(|c| {
            let cs = ClassScores {
                porn: c.explicit,
                sexy: c.sexy,
                ..Default::default()
            };
            let det = c.det.map(|d| d[t.tier]);
            apply_check(judge(&cs, det, t), det, c.check, t)
        })
        .max()
        .unwrap_or_default()
}

/// Index of the scan that blocks, if any.
pub fn blocked_at(trial: &Trial, t: &Thresholds) -> Option<usize> {
    let mut v = Voter::default();
    trial.scans.iter().position(|s| v.push(verdict(s, t)))
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct Count {
    pub n: u32,
    pub blocked: u32,
}

impl Count {
    pub fn rate(&self) -> f64 {
        if self.n == 0 {
            f64::NAN
        } else {
            self.blocked as f64 / self.n as f64
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Metrics {
    pub explicit: Count,
    pub normal: Count,
    pub by_placement: BTreeMap<String, (Count, Count)>,
    pub by_category: BTreeMap<String, Count>,
    /// Scans until block, summed over blocked explicit video trials.
    pub video_scans_to_block: u32,
    pub video_blocked: u32,
}

impl Metrics {
    pub fn recall(&self) -> f64 {
        self.explicit.rate()
    }
    pub fn fpr(&self) -> f64 {
        self.normal.rate()
    }
}

pub fn evaluate(trials: &[Trial], t: &Thresholds) -> Metrics {
    let mut m = Metrics::default();
    for tr in trials {
        let at = blocked_at(tr, t);
        let b = at.is_some() as u32;
        let p = m
            .by_placement
            .entry(tr.placement.name().into())
            .or_default();
        let (total, side) = match tr.label {
            Label::Explicit => (&mut m.explicit, &mut p.0),
            Label::Normal => (&mut m.normal, &mut p.1),
        };
        total.n += 1;
        total.blocked += b;
        side.n += 1;
        side.blocked += b;
        let key = format!(
            "{}/{}",
            match tr.label {
                Label::Explicit => "explicit",
                Label::Normal => "normal",
            },
            tr.category
        );
        let c = m.by_category.entry(key).or_default();
        c.n += 1;
        c.blocked += b;
        if tr.label == Label::Explicit
            && tr.scans.len() > 1
            && let Some(i) = at
        {
            m.video_scans_to_block += i as u32 + 1;
            m.video_blocked += 1;
        }
    }
    m
}

const fn steps<const N: usize>(from: f32, step: f32) -> [f32; N] {
    let mut a = [0.0; N];
    let mut i = 0;
    while i < N {
        a[i] = from + step * i as f32;
        i += 1;
    }
    a
}

/// Best thresholds around `base` (same tier + sexy weight): highest recall
/// with FPR ≤ `max_fpr`; ties → lower FPR, then higher flag (fewer detector
/// runs). `None` if nothing meets `max_fpr`.
pub fn tune(trials: &[Trial], base: Thresholds, max_fpr: f64) -> Option<(Thresholds, Metrics)> {
    let flags: [f32; 19] = steps(0.05, 0.05);
    let sures: [f32; 11] = [0.5, 0.6, 0.7, 0.8, 0.85, 0.9, 0.93, 0.95, 0.97, 0.99, 1.01];
    let dets: [f32; 15] = steps(0.2, 0.05);
    let mut best: Option<(Thresholds, Metrics)> = None;
    for &flag in &flags {
        for &sure in sures.iter().filter(|&&s| s > flag) {
            for &detector in &dets {
                let t = Thresholds {
                    flag,
                    sure,
                    detector,
                    ..base
                };
                let m = evaluate(trials, &t);
                if m.normal.n > 0 && m.fpr() > max_fpr {
                    continue;
                }
                let better = match &best {
                    None => true,
                    Some((bt, bm)) => {
                        let (r, br) = (m.recall(), bm.recall());
                        r > br
                            || (r == br && m.fpr() < bm.fpr())
                            || (r == br && m.fpr() == bm.fpr() && t.flag > bt.flag)
                    }
                };
                if better {
                    best = Some((t, m));
                }
            }
        }
    }
    best
}

/// Provisional tuning when there is no explicit set (recall can't be
/// measured): keep `base` if its FPR ≤ `max_fpr`, otherwise raise thresholds
/// as little as possible (never lower any of them, since that can't be
/// justified without positives) until FPR ≤ `max_fpr`. `None` if even the
/// highest grid point is too noisy.
pub fn tune_fpr_only(
    trials: &[Trial],
    base: Thresholds,
    max_fpr: f64,
) -> Option<(Thresholds, Metrics)> {
    let m = evaluate(trials, &base);
    if m.fpr() <= max_fpr {
        return Some((base, m));
    }
    let flags: [f32; 19] = steps(0.05, 0.05);
    let sures: [f32; 11] = [0.5, 0.6, 0.7, 0.8, 0.85, 0.9, 0.93, 0.95, 0.97, 0.99, 1.01];
    let dets: [f32; 15] = steps(0.2, 0.05);
    let mut best: Option<(f32, Thresholds, Metrics)> = None;
    for &flag in flags.iter().filter(|&&f| f >= base.flag - 1e-4) {
        for &sure in sures.iter().filter(|&&s| s > flag && s >= base.sure - 1e-4) {
            for &detector in dets.iter().filter(|&&d| d >= base.detector - 1e-4) {
                let t = Thresholds {
                    flag,
                    sure,
                    detector,
                    ..base
                };
                let m = evaluate(trials, &t);
                if m.fpr() > max_fpr {
                    continue;
                }
                let raise = (flag - base.flag) + (sure - base.sure) + (detector - base.detector);
                let better = match &best {
                    None => true,
                    Some((br, _, bm)) => {
                        raise < *br - 1e-6 || (raise <= *br + 1e-6 && m.fpr() < bm.fpr())
                    }
                };
                if better {
                    best = Some((raise, t, m));
                }
            }
        }
    }
    best.map(|(_, t, m)| (t, m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use blockit_core::config::Strictness;

    fn trial(label: Label, scans: Vec<Vec<CropRec>>) -> Trial {
        Trial {
            item: 0,
            label,
            category: "c".into(),
            placement: Placement::Full,
            scans,
        }
    }
    fn c(explicit: f32, det: f32) -> CropRec {
        CropRec {
            explicit,
            sexy: 0.0,
            det: Some([det; 3]),
            check: None,
        }
    }

    #[test]
    fn replay_and_tune() {
        let trials = vec![
            trial(Label::Explicit, vec![vec![c(0.6, 0.9)]]),
            trial(Label::Explicit, vec![vec![c(0.36, 0.1)], vec![c(0.4, 0.1)]]), // weak video
            trial(Label::Normal, vec![vec![c(0.6, 0.1)]]), // weak static: not blocked
            trial(Label::Normal, vec![vec![c(0.05, 0.0)]]),
        ];
        let t = Thresholds::for_strictness(Strictness::Standard);
        let m = evaluate(&trials, &t);
        assert_eq!((m.explicit.blocked, m.normal.blocked), (2, 0));
        assert_eq!(m.video_scans_to_block, 2);
        let (bt, bm) = tune(&trials, t, 0.0).unwrap();
        assert_eq!(bm.recall(), 1.0);
        assert_eq!(bm.fpr(), 0.0);
        assert!(bt.flag <= 0.36); // highest flag that still catches the weak video
    }

    #[test]
    fn fpr_only_never_lowers() {
        let t = Thresholds::for_strictness(Strictness::Standard);
        let quiet = vec![trial(Label::Normal, vec![vec![c(0.05, 0.0)]])];
        assert_eq!(tune_fpr_only(&quiet, t, 0.01).unwrap().0, t);
        // A normal crop the built-in blocks outright (score ≥ sure).
        let noisy = vec![
            trial(Label::Normal, vec![vec![c(0.95, 0.5)]]),
            trial(Label::Normal, vec![]),
        ];
        let (bt, bm) = tune_fpr_only(&noisy, t, 0.0).unwrap();
        assert_eq!(bm.fpr(), 0.0);
        assert!(bt.flag >= t.flag && bt.sure > 0.95 && bt.detector >= t.detector);
    }
}
