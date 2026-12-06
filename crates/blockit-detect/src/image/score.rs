//! Model outputs → evidence, and the cascade decision.
//!
//! - [`ClassScores`]: GantMan classifier (5 classes, softmax).
//! - [`Detection`] / [`parse_yolo`]: NudeNet 320n (YOLOv8, 18 body-part classes).
//! - [`Thresholds`] + [`judge`]: classifier flags → detector confirms → block.
//!   A very confident classifier blocks alone; a flag the detector can't
//!   confirm is only [`CropVerdict::Weak`], which needs a second weak scan
//!   ([`Voter`]) to block (video keeps producing frames, a single odd frame
//!   doesn't).
//!
//! All thresholds here are starting points: `tools/eval` tunes them per
//! strictness on the eval set (see ARCHITECTURE "Accuracy target").

use blockit_core::config::Strictness;

/// GantMan nsfw_model class order (`class_labels.txt`).
pub const CLASSIFIER_LABELS: [&str; 5] = ["drawings", "hentai", "neutral", "porn", "sexy"];

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ClassScores {
    pub drawings: f32,
    pub hentai: f32,
    pub neutral: f32,
    pub porn: f32,
    pub sexy: f32,
}

impl ClassScores {
    pub fn from_probs(p: &[f32]) -> Self {
        let g = |i: usize| p.get(i).copied().unwrap_or(0.0);
        Self {
            drawings: g(0),
            hentai: g(1),
            neutral: g(2),
            porn: g(3),
            sexy: g(4),
        }
    }

    /// Probability mass on explicit classes.
    pub fn explicit(&self) -> f32 {
        self.porn + self.hentai
    }
}

/// NudeNet 320n labels, in output order.
pub const DETECTOR_LABELS: [&str; 18] = [
    "FEMALE_GENITALIA_COVERED",
    "FACE_FEMALE",
    "BUTTOCKS_EXPOSED",
    "FEMALE_BREAST_EXPOSED",
    "FEMALE_GENITALIA_EXPOSED",
    "MALE_BREAST_EXPOSED",
    "ANUS_EXPOSED",
    "FEET_EXPOSED",
    "BELLY_COVERED",
    "FEET_COVERED",
    "ARMPITS_COVERED",
    "ARMPITS_EXPOSED",
    "FACE_MALE",
    "BELLY_EXPOSED",
    "MALE_GENITALIA_EXPOSED",
    "ANUS_COVERED",
    "FEMALE_BREAST_COVERED",
    "BUTTOCKS_COVERED",
];

/// Which detector classes count as explicit, by strictness tier.
/// Tier 0 (all levels): genitalia, anus. Tier 1 (Standard+): female breast.
/// Tier 2 (Strict): buttocks.
pub const fn explicit_tier(class: usize) -> Option<usize> {
    match class {
        4 | 6 | 14 => Some(0),
        3 => Some(1),
        2 => Some(2),
        _ => None,
    }
}

pub const fn tier_of(s: Strictness) -> usize {
    match s {
        Strictness::Relaxed => 0,
        Strictness::Standard => 1,
        Strictness::Strict => 2,
    }
}

/// One detector box, in detector input px (x, y, w, h).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Detection {
    pub class: usize,
    pub score: f32,
    pub bbox: [f32; 4],
}

/// Highest explicit-detection score per tier (cumulative: tier 1 includes
/// tier 0 classes), so the eval can sweep all strictness levels from one run.
pub fn explicit_by_tier(dets: &[Detection]) -> [f32; 3] {
    let mut out = [0.0f32; 3];
    for d in dets {
        if let Some(t) = explicit_tier(d.class) {
            for o in &mut out[t..] {
                *o = o.max(d.score);
            }
        }
    }
    out
}

/// YOLOv8 output `[1, 4 + classes, anchors]` → boxes above `conf`, after NMS.
pub fn parse_yolo(out: &[f32], classes: usize, conf: f32, nms_iou: f32) -> Vec<Detection> {
    let rows = 4 + classes;
    if classes == 0 || out.len() < rows || !out.len().is_multiple_of(rows) {
        return Vec::new();
    }
    let n = out.len() / rows;
    let at = |r: usize, i: usize| out[r * n + i];
    let mut dets: Vec<Detection> = (0..n)
        .filter_map(|i| {
            let (class, score) = (0..classes)
                .map(|c| (c, at(4 + c, i)))
                .fold((0, f32::MIN), |b, x| if x.1 > b.1 { x } else { b });
            (score >= conf).then(|| {
                let (cx, cy, w, h) = (at(0, i), at(1, i), at(2, i), at(3, i));
                Detection {
                    class,
                    score,
                    bbox: [cx - w / 2.0, cy - h / 2.0, w, h],
                }
            })
        })
        .collect();
    dets.sort_by(|a, b| b.score.total_cmp(&a.score));
    // Class-agnostic NMS, like NudeNet's cv2.dnn.NMSBoxes.
    let mut keep: Vec<Detection> = Vec::new();
    for d in dets {
        if keep.iter().all(|k| box_iou(k.bbox, d.bbox) <= nms_iou) {
            keep.push(d);
        }
    }
    keep
}

fn box_iou(a: [f32; 4], b: [f32; 4]) -> f32 {
    let x0 = a[0].max(b[0]);
    let y0 = a[1].max(b[1]);
    let x1 = (a[0] + a[2]).min(b[0] + b[2]);
    let y1 = (a[1] + a[3]).min(b[1] + b[3]);
    if x1 <= x0 || y1 <= y0 {
        return 0.0;
    }
    let i = (x1 - x0) * (y1 - y0);
    i / (a[2] * a[3] + b[2] * b[3] - i)
}

/// Checker veto floor for every strictness (S16, OpenNSFW2 int8): on the
/// 20 smoke screens the weakest true block scored 0.13, normal COCO photos
/// the cascade wrongly blocks mostly score far lower.
pub const CHECK: f32 = 0.1;

/// Screen scan (S16b, owner 2026-12-06: "its just always false blocking",
/// in games, the Claude app and OBS): a flag the detector did *not* confirm
/// (a weak vote, or a classifier-only "sure") also needs the checker to
/// score it at least this. Replayed on the saved eval scores (apps,
/// Standard): FPR 0.10% → 0.04%, smoke screens kept 12 → 11 of 20.
pub const CHECK_UNCONFIRMED: f32 = 0.3;

/// Per-strictness cascade thresholds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thresholds {
    /// Classifier explicit score that sends a crop to the detector.
    pub flag: f32,
    /// Classifier explicit score that blocks without the detector.
    pub sure: f32,
    /// Detector score (explicit classes of this tier) that confirms a flag.
    pub detector: f32,
    /// Added to the explicit score per unit of "sexy" (Strict leans on it).
    pub sexy_weight: f32,
    /// Detector tier (see [`explicit_tier`]).
    pub tier: usize,
    /// S16 checker veto: a crop the cascade flags is cleared when the
    /// second classifier (`nsfw_checker*.onnx`, if installed) scores it
    /// below this. 0 = never veto.
    pub check: f32,
    /// The same veto for flags the detector didn't confirm (S16b).
    pub check_unconfirmed: f32,
}

impl Thresholds {
    pub const fn for_strictness(s: Strictness) -> Self {
        match s {
            Strictness::Relaxed => Self {
                flag: 0.5,
                sure: 0.97,
                detector: 0.5,
                sexy_weight: 0.0,
                tier: 0,
                check: CHECK,
                check_unconfirmed: CHECK,
            },
            Strictness::Standard => Self {
                flag: 0.35,
                sure: 0.93,
                detector: 0.4,
                sexy_weight: 0.0,
                tier: 1,
                check: CHECK,
                check_unconfirmed: CHECK,
            },
            Strictness::Strict => Self {
                flag: 0.2,
                sure: 0.85,
                detector: 0.3,
                sexy_weight: 0.5,
                tier: 2,
                check: CHECK,
                check_unconfirmed: CHECK,
            },
        }
    }

    /// What the screen scan uses (S15, owner report 2026-12-02: too many
    /// false positives in apps). Pixel scanning skips browsers (URL + text
    /// cover them), so these only apply to apps like chat, the Claude app
    /// or games. Until S16's own model: Standard needs a surer classifier
    /// and a surer detector, and Strict no longer leans on "sexy" (that was
    /// the main source of wrong blocks); text and site blocking are
    /// unchanged.
    pub const fn for_screen(s: Strictness) -> Self {
        match s {
            Strictness::Relaxed => Self::for_strictness(Strictness::Relaxed),
            Strictness::Standard => Self {
                flag: 0.4,
                sure: 0.97,
                detector: 0.5,
                sexy_weight: 0.0,
                tier: 1,
                check: CHECK,
                check_unconfirmed: CHECK_UNCONFIRMED,
            },
            Strictness::Strict => Self {
                flag: 0.35,
                sure: 0.93,
                detector: 0.4,
                sexy_weight: 0.0,
                tier: 2,
                check: CHECK,
                check_unconfirmed: CHECK_UNCONFIRMED,
            },
        }
    }

    pub fn score(&self, c: &ClassScores) -> f32 {
        c.explicit() + self.sexy_weight * c.sexy
    }

    /// Whether this crop needs the detector.
    pub fn needs_detector(&self, c: &ClassScores) -> bool {
        let s = self.score(c);
        s >= self.flag && s < self.sure
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum CropVerdict {
    #[default]
    Clean,
    /// Classifier flagged it, nothing confirmed.
    Weak,
    /// Confirmed (or classifier sure): block.
    Positive,
}

/// The cascade for one crop. `det` = the detector's explicit score for
/// `t.tier`, or `None` if it didn't run / isn't installed.
pub fn judge(c: &ClassScores, det: Option<f32>, t: &Thresholds) -> CropVerdict {
    let s = t.score(c);
    if s >= t.sure {
        CropVerdict::Positive
    } else if s >= t.flag {
        match det {
            Some(d) if d >= t.detector => CropVerdict::Positive,
            _ => CropVerdict::Weak,
        }
    } else {
        CropVerdict::Clean
    }
}

/// The checker's veto (S16): a flagged crop stays flagged only if the
/// checker agrees (more firmly when the detector, `det`, didn't confirm it).
/// No checker score (not installed / didn't run) = no veto.
pub fn apply_check(
    v: CropVerdict,
    det: Option<f32>,
    check: Option<f32>,
    t: &Thresholds,
) -> CropVerdict {
    let confirmed = det.is_some_and(|d| d >= t.detector);
    let floor = if confirmed {
        t.check
    } else {
        t.check.max(t.check_unconfirmed)
    };
    match check {
        Some(c) if v != CropVerdict::Clean && c < floor => CropVerdict::Clean,
        _ => v,
    }
}

/// Temporal voting over a stream of scans of the same thing: a positive scan
/// blocks at once; weak scans block when `need` of the last `window` are
/// weak or better.
#[derive(Debug, Clone)]
pub struct Voter {
    need: u32,
    window: u32,
    history: u32,
}

impl Voter {
    pub const fn new(need: u32, window: u32) -> Self {
        assert!(window >= 1 && window <= 32 && need >= 1 && need <= window);
        Self {
            need,
            window,
            history: 0,
        }
    }

    /// Feed one scan; returns true if it should block now: a positive scan,
    /// or a weak one with enough weak-or-better company in the window.
    pub fn push(&mut self, v: CropVerdict) -> bool {
        let mask = if self.window == 32 {
            u32::MAX
        } else {
            (1 << self.window) - 1
        };
        self.history = ((self.history << 1) | (v >= CropVerdict::Weak) as u32) & mask;
        // A clean scan never votes to block (it counts towards clearing).
        v == CropVerdict::Positive
            || (v == CropVerdict::Weak && self.history.count_ones() >= self.need)
    }

    pub fn reset(&mut self) {
        self.history = 0;
    }
}

impl Default for Voter {
    /// 2 of the last 3 scans.
    fn default() -> Self {
        Self::new(2, 3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checker_vetoes_only_flagged_crops_below_its_floor() {
        let t = Thresholds::for_strictness(Strictness::Standard);
        use CropVerdict::*;
        // No checker score (not installed / didn't run): v1's verdict.
        assert_eq!(apply_check(Positive, Some(0.9), None, &t), Positive);
        assert_eq!(apply_check(Weak, Some(0.9), None, &t), Weak);
        // Checker disagrees: cleared; agrees: kept.
        assert_eq!(apply_check(Positive, Some(0.9), Some(0.02), &t), Clean);
        assert_eq!(apply_check(Weak, Some(0.9), Some(0.05), &t), Clean);
        assert_eq!(apply_check(Positive, Some(0.9), Some(CHECK), &t), Positive);
        assert_eq!(apply_check(Weak, Some(0.9), Some(0.9), &t), Weak);
        // It never turns a clean crop into a block.
        assert_eq!(apply_check(Clean, Some(0.9), Some(1.0), &t), Clean);
        // check 0 = never veto.
        let off = Thresholds { check: 0.0, ..t };
        assert_eq!(apply_check(Positive, Some(0.9), Some(0.0), &off), Positive);
        // Unconfirmed flags need a firmer checker on screen (S16b).
        let screen = Thresholds::for_screen(Strictness::Standard);
        assert_eq!(apply_check(Weak, None, Some(0.2), &screen), Clean);
        assert_eq!(apply_check(Positive, Some(0.1), Some(0.2), &screen), Clean);
        assert_eq!(apply_check(Positive, Some(0.9), Some(0.2), &screen), Positive);
        assert_eq!(apply_check(Weak, None, Some(CHECK_UNCONFIRMED), &screen), Weak);
    }

    fn cs(porn: f32, sexy: f32) -> ClassScores {
        ClassScores {
            porn,
            sexy,
            neutral: 1.0 - porn - sexy,
            ..Default::default()
        }
    }

    #[test]
    fn cascade() {
        let t = Thresholds::for_strictness(Strictness::Standard);
        assert_eq!(judge(&cs(0.1, 0.0), None, &t), CropVerdict::Clean);
        assert_eq!(judge(&cs(0.99, 0.0), None, &t), CropVerdict::Positive);
        assert_eq!(judge(&cs(0.6, 0.0), Some(0.8), &t), CropVerdict::Positive);
        assert_eq!(judge(&cs(0.6, 0.0), Some(0.1), &t), CropVerdict::Weak);
        assert_eq!(judge(&cs(0.6, 0.0), None, &t), CropVerdict::Weak);
        assert!(t.needs_detector(&cs(0.6, 0.0)));
        assert!(!t.needs_detector(&cs(0.99, 0.0)));
        // Strict counts "sexy" too.
        let s = Thresholds::for_strictness(Strictness::Strict);
        assert_eq!(judge(&cs(0.0, 0.9), None, &s), CropVerdict::Weak);
        assert_eq!(judge(&cs(0.0, 0.9), None, &t), CropVerdict::Clean);
    }

    #[test]
    fn screen_thresholds_are_never_stricter() {
        for st in [
            Strictness::Relaxed,
            Strictness::Standard,
            Strictness::Strict,
        ] {
            let (a, b) = (Thresholds::for_screen(st), Thresholds::for_strictness(st));
            assert!(
                a.flag >= b.flag && a.sure >= b.sure && a.detector >= b.detector,
                "{st:?}"
            );
            assert!(a.sexy_weight <= b.sexy_weight && a.tier <= b.tier, "{st:?}");
        }
        // A strong classifier score alone no longer blocks at Standard.
        let s = Thresholds::for_screen(Strictness::Standard);
        assert_eq!(judge(&cs(0.95, 0.0), None, &s), CropVerdict::Weak);
        assert_eq!(judge(&cs(0.6, 0.0), Some(0.8), &s), CropVerdict::Positive);
    }

    #[test]
    fn tiers_are_cumulative() {
        let d = |class, score| Detection {
            class,
            score,
            bbox: [0.0; 4],
        };
        let t = explicit_by_tier(&[d(3, 0.7), d(14, 0.4), d(1, 0.99), d(2, 0.9)]);
        assert_eq!(t, [0.4, 0.7, 0.9]);
    }

    #[test]
    fn yolo_parse_and_nms() {
        // 2 classes, 3 anchors: rows cx, cy, w, h, c0, c1.
        let n = 3;
        let mut o = vec![0.0f32; 6 * n];
        let mut set = |r: usize, i: usize, v: f32| o[r * n + i] = v;
        // Anchor 0 and 1 overlap heavily (class 1), anchor 2 is elsewhere (class 0).
        for (i, (cx, cy, s0, s1)) in [
            (50.0, 50.0, 0.1, 0.9),
            (52.0, 50.0, 0.0, 0.8),
            (200.0, 200.0, 0.6, 0.1),
        ]
        .into_iter()
        .enumerate()
        {
            set(0, i, cx);
            set(1, i, cy);
            set(2, i, 40.0);
            set(3, i, 40.0);
            set(4, i, s0);
            set(5, i, s1);
        }
        let d = parse_yolo(&o, 2, 0.2, 0.45);
        assert_eq!(d.len(), 2);
        assert_eq!((d[0].class, d[0].score), (1, 0.9));
        assert_eq!(d[0].bbox, [30.0, 30.0, 40.0, 40.0]);
        assert_eq!(d[1].class, 0);
        assert!(parse_yolo(&o[..5], 2, 0.2, 0.45).is_empty());
    }

    #[test]
    fn voter_two_of_three() {
        use CropVerdict::*;
        let mut v = Voter::default();
        assert!(!v.push(Weak));
        assert!(!v.push(Clean));
        assert!(v.push(Weak)); // weak, clean, weak
        assert!(!v.push(Clean)); // clean never blocks
        v.reset();
        assert!(!v.push(Weak));
        assert!(!v.push(Clean));
        assert!(!v.push(Clean));
        assert!(!v.push(Weak)); // the first weak fell out of the window
        assert!(v.push(Positive));
    }
}
