//! S16e image blur: cover one flagged picture (a thumbnail, album art, a
//! post) instead of the whole window.
//!
//! OS-independent. The scan thread sends, per window, the flagged crops of
//! one scan as [`Flag`]s (screen rects of the picture each crop was cut
//! from). [`decide`] says whether boxes over those pictures are enough or
//! the window must be blocked whole (a big picture or video, several
//! pictures, a very strong score). [`ImageBoxes`] keeps the boxes and,
//! like word blur, drops a box the moment the screen changes under it: a
//! scroll never leaves a stale box, and the next still scan finds the
//! picture again. A change *confined to* a box (the picture itself changes:
//! a playing preview, an animation) counts as video; twice in
//! [`PLAY_WINDOW`] blocks the window whole.

use crate::words::intersects;
use blockit_core::platform::{Rect, WindowId};
use blockit_detect::image::CropVerdict;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// More distinct flagged pictures than this in one window: block it whole.
pub const MAX_IMAGES: usize = 2;
/// A flagged picture covering at least this share of its window (a video
/// player, a full-window image): block the window whole.
pub const BIG_SHARE: f32 = 0.25;
/// Very strong: the detector's explicit score (this strictness's tier) at
/// least this, or the classifier at least [`STRONG_SCORE`] with the second
/// check (if it ran) at least [`STRONG_CHECK`]. Always a whole-window block.
pub const STRONG_DET: f32 = 0.8;
pub const STRONG_SCORE: f32 = 0.99;
pub const STRONG_CHECK: f32 = 0.9;
/// A change inside a box this many times within [`PLAY_WINDOW`] means the
/// picture is moving (video): block the window whole.
pub const PLAY_CHANGES: usize = 2;
pub const PLAY_WINDOW: Duration = Duration::from_secs(3);
/// A change counts as "inside the picture" when it lies within the box
/// grown by this much (gate regions are whole 32 px cells).
pub const PLAY_GROW: i32 = 40;
/// Most image boxes on screen at once.
pub const MAX_BOXES: usize = 8;
/// Image boxes are drawn this much bigger than the picture on every side.
pub const PAD: i32 = 2;

/// One flagged crop, in screen px.
#[derive(Debug, Clone, PartialEq)]
pub struct Flag {
    /// The picture the crop was cut from (clipped to its window).
    pub rect: Rect,
    pub verdict: CropVerdict,
    /// See [`STRONG_DET`].
    pub strong: bool,
    /// The detector's explicit boxes inside it.
    pub boxes: Vec<Rect>,
}

/// Whether one crop's scores are "very strong" (see [`STRONG_DET`]).
pub fn is_strong(score: f32, det: Option<f32>, check: Option<f32>) -> bool {
    det.is_some_and(|d| d >= STRONG_DET)
        || (score >= STRONG_SCORE && check.is_none_or(|c| c >= STRONG_CHECK))
}

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    /// Boxes over these pictures are enough.
    Blur(Vec<Rect>),
    /// Block the window whole.
    Block,
}

fn area(r: Rect) -> u64 {
    r.w as u64 * r.h as u64
}

pub fn clip(r: Rect, to: Rect) -> Option<Rect> {
    let x0 = r.x.max(to.x);
    let y0 = r.y.max(to.y);
    let x1 = (r.x + r.w as i32).min(to.x + to.w as i32);
    let y1 = (r.y + r.h as i32).min(to.y + to.h as i32);
    (x1 > x0 && y1 > y0).then(|| Rect {
        x: x0,
        y: y0,
        w: (x1 - x0) as u32,
        h: (y1 - y0) as u32,
    })
}

fn inside(a: Rect, b: Rect) -> bool {
    a.x >= b.x
        && a.y >= b.y
        && a.x + a.w as i32 <= b.x + b.w as i32
        && a.y + a.h as i32 <= b.y + b.h as i32
}

fn grow(r: Rect, by: i32) -> Rect {
    Rect {
        x: r.x - by,
        y: r.y - by,
        w: (r.w as i32 + 2 * by).max(0) as u32,
        h: (r.h as i32 + 2 * by).max(0) as u32,
    }
}

fn centre_in(a: Rect, b: Rect) -> bool {
    let (x, y) = (a.x + a.w as i32 / 2, a.y + a.h as i32 / 2);
    x >= b.x && y >= b.y && x < b.x + b.w as i32 && y < b.y + b.h as i32
}

/// Two rects show the same picture: one mostly inside the other.
fn same(a: Rect, b: Rect) -> bool {
    let Some(i) = clip(a, b) else { return false };
    area(i) * 2 >= area(a).min(area(b))
}

/// Boxes or a whole-window block for one scan's `flags` in a window at
/// `window` (screen px). `others`: boxes already up in that window.
pub fn decide(flags: &[Flag], window: Rect, others: &[Rect]) -> Decision {
    if flags.is_empty() {
        return Decision::Blur(Vec::new());
    }
    if window.w == 0 || window.h == 0 || flags.iter().any(|f| f.strong) {
        return Decision::Block;
    }
    let big = |r: Rect| area(r) as f32 >= BIG_SHARE * area(window) as f32;
    let small: Vec<&Flag> = flags.iter().filter(|f| !big(f.rect)).collect();
    // A big flag (a whole-frame tile) is "explained" by a small flagged
    // picture inside it when it is only weak, or the detector's boxes all
    // sit in small flagged pictures. Otherwise it is a big picture/video.
    for f in flags.iter().filter(|f| big(f.rect)) {
        let has_small = small.iter().any(|s| same(s.rect, f.rect));
        let boxes_in_small = !f.boxes.is_empty()
            && f
                .boxes
                .iter()
                .all(|b| small.iter().any(|s| centre_in(*b, s.rect)));
        let explained = has_small && (f.verdict == CropVerdict::Weak || boxes_in_small);
        if !explained {
            return Decision::Block;
        }
    }
    // Distinct pictures (two crops of one wide thumbnail are one picture).
    let mut pics: Vec<Rect> = Vec::new();
    for f in small {
        match pics.iter_mut().find(|p| same(**p, f.rect)) {
            Some(p) => *p = union(*p, f.rect),
            None => pics.push(f.rect),
        }
    }
    let more = others
        .iter()
        .filter(|o| !pics.iter().any(|p| same(*p, **o)))
        .count();
    if pics.len() + more > MAX_IMAGES {
        return Decision::Block;
    }
    Decision::Blur(pics)
}

fn union(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = (a.x + a.w as i32).max(b.x + b.w as i32);
    let y1 = (a.y + a.h as i32).max(b.y + b.h as i32);
    Rect {
        x: x0,
        y: y0,
        w: (x1 - x0) as u32,
        h: (y1 - y0) as u32,
    }
}

/// The box drawn over a picture.
pub fn pad(r: Rect) -> Rect {
    grow(r, PAD)
}

#[derive(Debug, Default)]
pub struct ImageBoxes {
    by_window: BTreeMap<WindowId, Vec<Rect>>,
    /// Boxes a change *inside them* took down lately: (window, box, when).
    played: Vec<(WindowId, Rect, Instant)>,
    dirty: bool,
}

impl ImageBoxes {
    fn total(&self) -> usize {
        self.by_window.values().map(Vec::len).sum()
    }

    /// A scan of `w` decided [`Decision::Blur`]: these pictures get boxes
    /// (a box already on the same picture moves to the new rect).
    pub fn place(&mut self, w: WindowId, pics: &[Rect]) {
        let total = self.total();
        let v = self.by_window.entry(w).or_default();
        let mut room = MAX_BOXES.saturating_sub(total);
        for p in pics {
            match v.iter_mut().find(|b| same(**b, *p)) {
                Some(b) if *b == *p => {}
                Some(b) => {
                    *b = *p;
                    self.dirty = true;
                }
                None if room > 0 => {
                    v.push(*p);
                    room -= 1;
                    self.dirty = true;
                }
                None => {}
            }
        }
        self.by_window.retain(|_, v| !v.is_empty());
    }

    /// A scan read these pictures of `w` (screen rects) as clean: their
    /// boxes go.
    pub fn clean(&mut self, w: WindowId, read: &[Rect]) {
        if let Some(v) = self.by_window.get_mut(&w) {
            let n = v.len();
            v.retain(|b| !read.iter().any(|r| same(*r, *b)));
            self.dirty |= v.len() != n;
        }
        self.by_window.retain(|_, v| !v.is_empty());
    }

    /// The screen changed in `regions`: every box they touch goes. Returns
    /// the windows whose picture itself keeps changing (video: block them).
    pub fn moved(&mut self, regions: &[Rect], now: Instant) -> Vec<WindowId> {
        self.played
            .retain(|(_, _, at)| now.duration_since(*at) < PLAY_WINDOW);
        let mut playing = Vec::new();
        for (w, v) in self.by_window.iter_mut() {
            let n = v.len();
            v.retain(|b| {
                let touched: Vec<&Rect> = regions
                    .iter()
                    .filter(|r| intersects(**r, pad(*b)))
                    .collect();
                if touched.is_empty() {
                    return true;
                }
                // Only the picture changed (not a scroll of the page).
                if touched.iter().all(|r| inside(**r, grow(*b, PLAY_GROW))) {
                    self.played.push((*w, *b, now));
                }
                false
            });
            self.dirty |= v.len() != n;
        }
        self.by_window.retain(|_, v| !v.is_empty());
        // Changes inside where a picture just was (its box went already).
        for r in regions {
            let hit: Vec<(WindowId, Rect)> = self
                .played
                .iter()
                .filter(|(_, b, at)| *at != now && inside(*r, grow(*b, PLAY_GROW)))
                .map(|(w, b, _)| (*w, *b))
                .collect();
            for (w, b) in hit {
                self.played.push((w, b, now));
            }
        }
        for (w, b, _) in &self.played {
            let n = self
                .played
                .iter()
                .filter(|(w2, b2, _)| w2 == w && same(*b2, *b))
                .count();
            if n >= PLAY_CHANGES && !playing.contains(w) {
                playing.push(*w);
            }
        }
        if !playing.is_empty() {
            self.played.retain(|(w, _, _)| !playing.contains(w));
        }
        playing
    }

    pub fn clear_window(&mut self, w: WindowId) {
        if self.by_window.remove(&w).is_some() {
            self.dirty = true;
        }
        self.played.retain(|(pw, _, _)| *pw != w);
    }

    pub fn clear(&mut self) {
        if !self.by_window.is_empty() {
            self.by_window.clear();
            self.dirty = true;
        }
        self.played.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.by_window.is_empty()
    }

    pub fn of(&self, w: WindowId) -> &[Rect] {
        self.by_window.get(&w).map_or(&[], |v| v.as_slice())
    }

    /// Every box with its window (unpadded picture rects).
    pub fn iter(&self) -> impl Iterator<Item = (WindowId, Rect)> + '_ {
        self.by_window
            .iter()
            .flat_map(|(w, v)| v.iter().map(move |r| (*w, *r)))
    }

    /// Where a picture just went because it changed (watch for it again).
    pub fn watch_played(&self) -> impl Iterator<Item = Rect> + '_ {
        self.played.iter().map(|(_, b, _)| grow(*b, PLAY_GROW))
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, w: u32, h: u32) -> Rect {
        Rect { x, y, w, h }
    }
    fn flag(rect: Rect, verdict: CropVerdict) -> Flag {
        Flag {
            rect,
            verdict,
            strong: false,
            boxes: Vec::new(),
        }
    }
    const WIN: Rect = Rect {
        x: 0,
        y: 0,
        w: 1920,
        h: 1040,
    };
    const A: WindowId = WindowId(1);

    #[test]
    fn strong_scores() {
        assert!(is_strong(0.5, Some(0.85), None));
        assert!(is_strong(0.995, None, None));
        assert!(is_strong(0.995, None, Some(0.95)));
        assert!(!is_strong(0.995, None, Some(0.5)));
        assert!(!is_strong(0.97, Some(0.6), Some(0.99)));
    }

    #[test]
    fn one_thumbnail_blurs() {
        let thumb = r(300, 400, 360, 200);
        let d = decide(&[flag(thumb, CropVerdict::Positive)], WIN, &[]);
        assert_eq!(d, Decision::Blur(vec![thumb]));
    }

    #[test]
    fn big_strong_or_many_block() {
        let player = r(100, 100, 1280, 720);
        assert_eq!(
            decide(&[flag(player, CropVerdict::Weak)], WIN, &[]),
            Decision::Block
        );
        let mut s = flag(r(300, 400, 360, 200), CropVerdict::Positive);
        s.strong = true;
        assert_eq!(decide(&[s], WIN, &[]), Decision::Block);
        let three: Vec<Flag> = (0..3)
            .map(|i| flag(r(10 + i * 400, 400, 360, 200), CropVerdict::Weak))
            .collect();
        assert_eq!(decide(&three, WIN, &[]), Decision::Block);
        // Two new + one already blurred elsewhere = three pictures.
        assert_eq!(
            decide(&three[..2], WIN, &[r(10, 900, 300, 100)]),
            Decision::Block
        );
        // ...but the same picture again is not a new one.
        assert!(matches!(
            decide(&three[..2], WIN, &[r(12, 402, 360, 200)]),
            Decision::Blur(_)
        ));
        assert_eq!(
            decide(&[flag(r(0, 0, 10, 10), CropVerdict::Weak)], r(0, 0, 0, 0), &[]),
            Decision::Block
        );
    }

    #[test]
    fn two_crops_of_one_picture_are_one() {
        let d = decide(
            &[
                flag(r(300, 400, 360, 200), CropVerdict::Weak),
                flag(r(320, 400, 360, 200), CropVerdict::Weak),
            ],
            WIN,
            &[],
        );
        assert_eq!(d, Decision::Blur(vec![r(300, 400, 380, 200)]));
    }

    #[test]
    fn whole_frame_tile_explained_by_its_thumbnail() {
        let thumb = r(300, 400, 360, 200);
        let tile = r(0, 0, 1040, 1040);
        // Weak tile + flagged thumbnail inside: just the thumbnail.
        let d = decide(
            &[flag(tile, CropVerdict::Weak), flag(thumb, CropVerdict::Positive)],
            WIN,
            &[],
        );
        assert_eq!(d, Decision::Blur(vec![thumb]));
        // Confirmed tile whose detector boxes are in the thumbnail: same.
        let mut t = flag(tile, CropVerdict::Positive);
        t.boxes = vec![r(400, 450, 40, 40)];
        let d = decide(&[t.clone(), flag(thumb, CropVerdict::Weak)], WIN, &[]);
        assert_eq!(d, Decision::Blur(vec![thumb]));
        // A box elsewhere (something big outside the thumbnail): block.
        t.boxes.push(r(900, 100, 40, 40));
        assert_eq!(
            decide(&[t, flag(thumb, CropVerdict::Weak)], WIN, &[]),
            Decision::Block
        );
        // Classifier-sure tile with no boxes: block.
        assert_eq!(
            decide(
                &[flag(tile, CropVerdict::Positive), flag(thumb, CropVerdict::Weak)],
                WIN,
                &[]
            ),
            Decision::Block
        );
        // A tile alone: block.
        assert_eq!(decide(&[flag(tile, CropVerdict::Weak)], WIN, &[]), Decision::Block);
    }

    #[test]
    fn scroll_hides_and_clean_read_removes() {
        let mut b = ImageBoxes::default();
        let now = Instant::now();
        b.place(A, &[r(300, 400, 360, 200)]);
        assert!(b.take_dirty());
        b.place(A, &[r(300, 400, 360, 200)]);
        assert!(!b.take_dirty(), "same picture: no redraw");
        b.place(A, &[r(300, 380, 360, 200)]);
        assert!(b.take_dirty(), "moved a little: redraw");
        // A change elsewhere: stays.
        assert!(b.moved(&[r(1500, 0, 100, 100)], now).is_empty());
        assert_eq!(b.iter().count(), 1);
        // A scroll (a region much bigger than the picture): goes, no video.
        assert!(b.moved(&[r(0, 0, 1920, 1040)], now).is_empty());
        assert!(b.is_empty());
        assert!(b.take_dirty());
        b.place(A, &[r(300, 400, 360, 200)]);
        b.clean(A, &[r(298, 402, 360, 200)]);
        assert!(b.is_empty());
    }

    #[test]
    fn picture_that_keeps_changing_is_video() {
        let mut b = ImageBoxes::default();
        let t0 = Instant::now();
        let pic = r(300, 400, 360, 200);
        b.place(A, &[pic]);
        // The picture itself changed once (a lazy hi-res swap): just hide.
        assert!(b.moved(&[r(320, 416, 320, 160)], t0).is_empty());
        assert!(b.is_empty());
        // It changes again soon after, box or not: video.
        let t1 = t0 + Duration::from_millis(500);
        assert_eq!(b.moved(&[r(320, 416, 320, 160)], t1), vec![A]);
        // Long after: a single change again is not video.
        let mut b = ImageBoxes::default();
        b.place(A, &[pic]);
        assert!(b.moved(&[r(320, 416, 320, 160)], t0).is_empty());
        let late = t0 + PLAY_WINDOW + Duration::from_millis(10);
        assert!(b.moved(&[r(320, 416, 320, 160)], late).is_empty());
    }

    #[test]
    fn capped() {
        let mut b = ImageBoxes::default();
        for i in 0..20 {
            b.place(WindowId(i), &[r(0, i as i32 * 300, 200, 200)]);
        }
        assert_eq!(b.iter().count(), MAX_BOXES);
    }
}
