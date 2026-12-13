//! S16b word blur: the screen boxes over single explicit words, per window.
//!
//! OS-independent bookkeeping only. Boxes come from OCR word boxes (apps,
//! the scan thread) or UI Automation text ranges (browsers, the watcher),
//! always in screen coordinates. A box lives until the screen changes under
//! it: the scan thread reports changed regions ([`WordBoxes::moved`]) and
//! every box they touch goes at once, so a scroll never leaves a stale box
//! over the wrong line. The words are found again once the screen is still
//! (OCR re-reads the settled region; the browser side re-locates).

use blockit_core::platform::{Rect, WindowId};
use std::collections::BTreeMap;

/// Most boxes on screen at once (more words than this is not "a few").
pub const MAX_BOXES: usize = 64;
/// Boxes are drawn this much bigger than the word on every side.
pub const PAD: i32 = 3;
/// A word found again this close to its box keeps the box where it is.
pub const STILL: i32 = 2;

fn near(a: Rect, b: Rect) -> bool {
    (a.x - b.x).abs() <= STILL
        && (a.y - b.y).abs() <= STILL
        && (a.w as i32 - b.w as i32).abs() <= STILL
        && (a.h as i32 - b.h as i32).abs() <= STILL
}

pub fn intersects(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.w as i32
        && b.x < a.x + a.w as i32
        && a.y < b.y + b.h as i32
        && b.y < a.y + a.h as i32
}

/// The box drawn for a word.
pub fn pad(r: Rect) -> Rect {
    Rect {
        x: r.x - PAD,
        y: r.y - PAD,
        w: r.w + 2 * PAD as u32,
        h: r.h + 2 * PAD as u32,
    }
}

#[derive(Debug, Default)]
pub struct WordBoxes {
    by_window: BTreeMap<WindowId, Vec<Rect>>,
    dirty: bool,
}

impl WordBoxes {
    fn total(&self) -> usize {
        self.by_window.values().map(Vec::len).sum()
    }

    fn put(&mut self, w: WindowId, boxes: impl IntoIterator<Item = Rect>) {
        let room = MAX_BOXES.saturating_sub(self.total());
        let mut new: Vec<Rect> = Vec::new();
        for b in boxes {
            if new.len() >= room {
                break;
            }
            let have = self.by_window.get(&w).is_some_and(|v| v.contains(&b));
            if !have && !new.contains(&b) {
                new.push(b);
            }
        }
        if !new.is_empty() {
            self.by_window.entry(w).or_default().extend(new);
            self.dirty = true;
        }
    }

    /// Replace all of `w`'s boxes (a fresh browser locate). Boxes found
    /// again within [`STILL`] px of where they are stay put (no redraw, no
    /// flash for sub-pixel layout noise).
    pub fn set(&mut self, w: WindowId, boxes: Vec<Rect>) {
        if let Some(old) = self.by_window.get(&w)
            && old.len() == boxes.len()
            && boxes.iter().all(|b| old.iter().any(|o| near(*o, *b)))
        {
            return;
        }
        let old = self.by_window.remove(&w).unwrap_or_default();
        let was_dirty = self.dirty;
        self.put(w, boxes);
        let now = self.by_window.get(&w).map_or(&[][..], |v| v.as_slice());
        self.dirty = was_dirty || old.as_slice() != now;
    }

    /// OCR re-read `read` (screen rects) of `w`: its boxes there are
    /// replaced by what it found now.
    pub fn replace_in(&mut self, w: WindowId, read: &[Rect], boxes: Vec<Rect>) {
        if let Some(v) = self.by_window.get_mut(&w) {
            let n = v.len();
            v.retain(|b| !read.iter().any(|r| intersects(*r, *b)));
            if v.len() != n {
                self.dirty = true;
            }
        }
        self.put(w, boxes);
        self.by_window.retain(|_, v| !v.is_empty());
    }

    /// Stream mode: OCR sees our own boxes (they are visible to capture),
    /// not the words under them, so a re-read only ever adds boxes.
    pub fn add(&mut self, w: WindowId, boxes: Vec<Rect>) {
        let fresh: Vec<Rect> = boxes
            .into_iter()
            .filter(|b| {
                !self
                    .by_window
                    .values()
                    .flatten()
                    .any(|o| intersects(pad(*o), *b))
            })
            .collect();
        self.put(w, fresh);
    }

    /// The screen changed in `regions`: drop every box they touch.
    /// Returns whether any went.
    pub fn moved(&mut self, regions: &[Rect]) -> bool {
        let n = self.total();
        for v in self.by_window.values_mut() {
            v.retain(|b| !regions.iter().any(|r| intersects(*r, pad(*b))));
        }
        self.by_window.retain(|_, v| !v.is_empty());
        let gone = self.total() != n;
        self.dirty |= gone;
        gone
    }

    pub fn clear_window(&mut self, w: WindowId) {
        if self.by_window.remove(&w).is_some() {
            self.dirty = true;
        }
    }

    pub fn clear(&mut self) {
        if !self.by_window.is_empty() {
            self.by_window.clear();
            self.dirty = true;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.by_window.is_empty()
    }

    /// Every box with its window (unpadded word rects).
    pub fn iter(&self) -> impl Iterator<Item = (WindowId, Rect)> + '_ {
        self.by_window
            .iter()
            .flat_map(|(w, v)| v.iter().map(move |r| (*w, *r)))
    }

    /// Something changed since the last call (the overlay needs a redraw).
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }
}

/// The whitespace-separated words of an OCR line with their ranges in UTF-16
/// code units (`location`, `length`), as macOS Vision's
/// `boundingBoxForRange:` wants them (S18). Windows OCR gives word boxes
/// directly, so only the macOS backend uses this.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn utf16_words(line: &str) -> Vec<(&str, usize, usize)> {
    let mut out = Vec::new();
    let mut at = 0usize; // UTF-16 offset of the current char
    let mut start: Option<(usize, usize)> = None; // (byte, utf16) of the word
    for (b, c) in line.char_indices() {
        if c.is_whitespace() {
            if let Some((sb, su)) = start.take() {
                out.push((&line[sb..b], su, at - su));
            }
        } else if start.is_none() {
            start = Some((b, at));
        }
        at += c.len_utf16();
    }
    if let Some((sb, su)) = start {
        out.push((&line[sb..], su, at - su));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, w: u32, h: u32) -> Rect {
        Rect { x, y, w, h }
    }
    const A: WindowId = WindowId(1);
    const B: WindowId = WindowId(2);

    #[test]
    fn set_replaces_and_marks_dirty_only_on_change() {
        let mut b = WordBoxes::default();
        b.set(A, vec![r(10, 10, 40, 12), r(10, 10, 40, 12)]);
        assert_eq!(b.iter().count(), 1, "duplicates dropped");
        assert!(b.take_dirty());
        b.set(A, vec![r(10, 10, 40, 12)]);
        assert!(!b.take_dirty(), "same boxes: no redraw");
        b.set(A, vec![r(11, 9, 41, 12)]);
        assert!(!b.take_dirty(), "1 px layout noise: no redraw");
        assert_eq!(b.iter().next(), Some((A, r(10, 10, 40, 12))));
        b.set(A, vec![r(30, 10, 40, 12)]);
        assert!(b.take_dirty(), "moved: redraw");
        b.set(A, vec![]);
        assert!(b.take_dirty());
        assert!(b.is_empty());
    }

    #[test]
    fn motion_drops_touched_boxes_only() {
        let mut b = WordBoxes::default();
        b.set(A, vec![r(10, 10, 40, 12), r(10, 500, 40, 12)]);
        b.set(B, vec![r(900, 10, 40, 12)]);
        b.take_dirty();
        assert!(!b.moved(&[r(200, 200, 100, 100)]));
        assert!(!b.take_dirty());
        // A scroll region over the top of window A (touching the padding).
        assert!(b.moved(&[r(0, 0, 800, 8)]));
        assert!(b.take_dirty());
        let left: Vec<_> = b.iter().collect();
        assert_eq!(left, vec![(A, r(10, 500, 40, 12)), (B, r(900, 10, 40, 12))]);
    }

    #[test]
    fn ocr_reread_replaces_inside_read_region() {
        let mut b = WordBoxes::default();
        b.set(A, vec![r(10, 10, 40, 12), r(10, 500, 40, 12)]);
        // Re-read the top half: the top box moved down a little.
        b.replace_in(A, &[r(0, 0, 800, 300)], vec![r(10, 30, 40, 12)]);
        let mut got: Vec<_> = b.iter().map(|(_, r)| r).collect();
        got.sort_by_key(|r| r.y);
        assert_eq!(got, vec![r(10, 30, 40, 12), r(10, 500, 40, 12)]);
        // Read again, nothing there now.
        b.replace_in(A, &[r(0, 0, 800, 300)], vec![]);
        assert_eq!(b.iter().count(), 1);
    }

    #[test]
    fn stream_mode_only_adds() {
        let mut b = WordBoxes::default();
        b.set(A, vec![r(10, 10, 40, 12)]);
        // OCR now reads our box instead of the word: finds nothing there,
        // and a new word elsewhere.
        b.add(A, vec![r(12, 11, 38, 12), r(10, 200, 40, 12)]);
        assert_eq!(b.iter().count(), 2);
    }

    #[test]
    fn capped() {
        let mut b = WordBoxes::default();
        b.set(A, (0..100).map(|i| r(0, i * 20, 30, 10)).collect());
        assert_eq!(b.iter().count(), MAX_BOXES);
    }

    #[test]
    fn utf16_word_ranges() {
        assert_eq!(
            utf16_words("  hello  wide\u{1F600}x end "),
            vec![("hello", 2, 5), ("wide\u{1F600}x", 9, 7), ("end", 17, 3)]
        );
        assert!(utf16_words(" \t ").is_empty());
        assert_eq!(utf16_words("é"), vec![("é", 0, 1)]);
    }
}
