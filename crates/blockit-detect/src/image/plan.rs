//! Tiling: which crops of a frame the classifier looks at.
//!
//! A whole 16:9 screen squashed to 224² hides a feed thumbnail, so besides
//! square tiles of the whole frame we classify every image-shaped changed
//! region at its own scale: near-square regions become one square crop
//! (grown around them, so the model sees some context), long strips (a row of
//! thumbnails) are cut into squares along their length. Crops that mostly
//! overlap an earlier one are dropped, and the total is capped (CPU budget).

use blockit_core::platform::Rect;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlanConfig {
    /// Most crops per frame.
    pub max_crops: usize,
    /// Square tiles of the whole frame (side = frame height): always when
    /// there are no region crops, else only if the regions cover at least
    /// this share of the frame (full-screen video, scrolling). The rest of
    /// the screen didn't change, so it was already scanned.
    pub whole_frame: bool,
    pub whole_frame_share: f32,
    /// Smallest region side (thumbnail px) worth its own crop.
    pub min_side: u32,
    /// Drop a crop whose IoU with an earlier one is above this.
    pub max_iou: f32,
}

impl Default for PlanConfig {
    fn default() -> Self {
        Self {
            max_crops: 6,
            whole_frame: true,
            whole_frame_share: 0.4,
            min_side: 32,
            max_iou: 0.6,
        }
    }
}

pub fn iou(a: Rect, b: Rect) -> f32 {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.w as i32).min(b.x + b.w as i32);
    let y1 = (a.y + a.h as i32).min(b.y + b.h as i32);
    if x1 <= x0 || y1 <= y0 {
        return 0.0;
    }
    let inter = (x1 - x0) as f32 * (y1 - y0) as f32;
    inter / (a.area() as f32 + b.area() as f32 - inter)
}

/// `n` evenly spaced squares of side `side` covering `[start, start+len)`.
fn squares_along(start: i32, len: u32, side: u32) -> Vec<i32> {
    if len <= side {
        return vec![start];
    }
    let n = len.div_ceil(side);
    let span = (len - side) as f32;
    (0..n)
        .map(|i| start + (span * i as f32 / (n - 1) as f32).round() as i32)
        .collect()
}

/// Square crop(s) for one region, kept inside a `w`×`h` frame.
fn region_crops(r: Rect, w: u32, h: u32) -> Vec<Rect> {
    let (long, short) = (r.w.max(r.h), r.w.min(r.h));
    if long > short * 2 {
        // Strip: squares of the short side along the long one.
        return if r.w >= r.h {
            squares_along(r.x, r.w, short)
                .into_iter()
                .map(|x| Rect { x, y: r.y, w: short, h: short })
                .collect()
        } else {
            squares_along(r.y, r.h, short)
                .into_iter()
                .map(|y| Rect { x: r.x, y, w: short, h: short })
                .collect()
        };
    }
    // Grow to a square of the long side, centred, shifted to stay inside.
    let side = long.min(w).min(h);
    let cx = r.x + r.w as i32 / 2;
    let cy = r.y + r.h as i32 / 2;
    let x = (cx - side as i32 / 2).clamp(0, (w - side) as i32);
    let y = (cy - side as i32 / 2).clamp(0, (h - side) as i32);
    vec![Rect { x, y, w: side, h: side }]
}

/// Crops for a `w`×`h` frame with changed image `regions` (frame px,
/// biggest first). Regions come first: they are what just appeared.
pub fn plan(w: u32, h: u32, regions: &[Rect], cfg: &PlanConfig) -> Vec<Rect> {
    let mut out: Vec<Rect> = Vec::with_capacity(cfg.max_crops);
    let push = |c: Rect, out: &mut Vec<Rect>| {
        if out.len() < cfg.max_crops && out.iter().all(|o| iou(*o, c) <= cfg.max_iou) {
            out.push(c);
        }
    };
    if w == 0 || h == 0 {
        return out;
    }
    for r in regions {
        if r.w.min(r.h) < cfg.min_side {
            continue;
        }
        // Most of the frame: the whole-frame tiles already cover it.
        if cfg.whole_frame && r.area() * 10 >= (w as u64 * h as u64) * 6 {
            continue;
        }
        for c in region_crops(*r, w, h) {
            push(c, &mut out);
        }
    }
    let frame_area = w as u64 * h as u64;
    let changed: u64 = regions.iter().map(Rect::area).sum();
    let wide = changed as f32 >= cfg.whole_frame_share * frame_area as f32;
    if cfg.whole_frame && (out.is_empty() || wide) {
        let side = w.min(h);
        if w >= h {
            for x in squares_along(0, w, side) {
                push(Rect { x, y: 0, w: side, h: side }, &mut out);
            }
        } else {
            for y in squares_along(0, h, side) {
                push(Rect { x: 0, y, w: side, h: side }, &mut out);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: fn(i32, i32, u32, u32) -> Rect = |x, y, w, h| Rect { x, y, w, h };

    #[test]
    fn whole_frame_is_two_squares_for_16_9() {
        let c = plan(960, 540, &[], &PlanConfig::default());
        assert_eq!(c, vec![R(0, 0, 540, 540), R(420, 0, 540, 540)]);
    }

    #[test]
    fn region_becomes_centred_square_inside_frame() {
        let c = plan(
            960,
            540,
            &[R(900, 10, 50, 40)],
            &PlanConfig { whole_frame: false, ..Default::default() },
        );
        assert_eq!(c, vec![R(900, 5, 50, 50)]);
    }

    #[test]
    fn strip_is_cut_into_squares() {
        let c = plan(
            960,
            540,
            &[R(0, 100, 400, 100)],
            &PlanConfig { whole_frame: false, ..Default::default() },
        );
        assert_eq!(
            c,
            vec![R(0, 100, 100, 100), R(100, 100, 100, 100), R(200, 100, 100, 100), R(300, 100, 100, 100)]
        );
    }

    #[test]
    fn overlaps_are_dropped_and_total_is_capped() {
        // A full-screen region duplicates the whole-frame tiles.
        let c = plan(960, 540, &[R(0, 0, 960, 540)], &PlanConfig::default());
        assert_eq!(c.len(), 2);
        let many: Vec<_> = (0..20).map(|i| R(i * 48, 0, 40, 40)).collect();
        assert_eq!(plan(960, 540, &many, &PlanConfig::default()).len(), 6);
        // Too small for its own crop.
        assert_eq!(
            plan(960, 540, &[R(0, 0, 20, 20)], &PlanConfig { whole_frame: false, ..Default::default() }),
            vec![]
        );
    }

    #[test]
    fn whole_frame_only_when_needed() {
        // A small changed region: just its crop.
        let c = plan(960, 540, &[R(100, 100, 120, 120)], &PlanConfig::default());
        assert_eq!(c, vec![R(100, 100, 120, 120)]);
        // A big one (window-sized video): its crop + the whole frame.
        let c = plan(960, 540, &[R(50, 20, 600, 450)], &PlanConfig::default());
        assert_eq!(c, vec![R(80, 0, 540, 540), R(420, 0, 540, 540)]);
    }

    #[test]
    fn iou_basics() {
        assert_eq!(iou(R(0, 0, 10, 10), R(20, 0, 10, 10)), 0.0);
        assert_eq!(iou(R(0, 0, 10, 10), R(0, 0, 10, 10)), 1.0);
        assert!((iou(R(0, 0, 10, 10), R(5, 0, 10, 10)) - 1.0 / 3.0).abs() < 1e-6);
    }
}
