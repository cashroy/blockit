//! Pure geometry for the macOS backends (S18). Compiled and tested on every
//! platform, so CI on Windows checks it too.
//!
//! Coordinate spaces on macOS:
//! - **Screen** (what [`Rect`] means everywhere in block it. on macOS): Quartz
//!   global display coordinates in *points*, origin at the top-left of the
//!   main display, y down. `CGDisplayBounds`, `SCDisplay.frame` and
//!   `CGWindowListCopyWindowInfo` bounds all use it.
//! - **Cocoa**: `NSWindow`/`NSScreen` frames, points, origin at the
//!   *bottom*-left of the main display, y up.
//! - **Image**: pixels of a captured or OCR'd image, origin top-left.
//! - **Vision**: normalised `[0, 1]` boxes, origin bottom-left of the image.

use blockit_core::platform::Rect;

/// A rectangle in floating-point points (CGRect without the dependency).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RectF {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl RectF {
    /// Smallest integer [`Rect`] that contains this one.
    pub fn outer(&self) -> Rect {
        let x0 = self.x.floor();
        let y0 = self.y.floor();
        let x1 = (self.x + self.w).ceil();
        let y1 = (self.y + self.h).ceil();
        Rect {
            x: x0 as i32,
            y: y0 as i32,
            w: (x1 - x0).max(0.0) as u32,
            h: (y1 - y0).max(0.0) as u32,
        }
    }
}

impl From<Rect> for RectF {
    fn from(r: Rect) -> Self {
        Self {
            x: r.x as f64,
            y: r.y as f64,
            w: r.w as f64,
            h: r.h as f64,
        }
    }
}

/// Thumbnail size for a display of `w_pt`×`h_pt` points shown at
/// `px_per_pt` (2 on Retina): the native pixel size, halved until it is at
/// most `max_width` wide (like the DXGI mip chain), never below 1×1.
/// ScreenCaptureKit scales on the GPU, so this is all the CPU ever reads.
pub fn thumb_size(w_pt: f64, h_pt: f64, px_per_pt: f64, max_width: u32) -> (u32, u32) {
    let mut w = (w_pt * px_per_pt.max(1.0)).round().max(1.0) as u32;
    let mut h = (h_pt * px_per_pt.max(1.0)).round().max(1.0) as u32;
    while w > max_width.max(1) && w > 1 {
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    (w, h)
}

/// Quartz (top-left, y down) → Cocoa (bottom-left, y up) for a rect, given
/// the main display's height in points. The conversion is its own inverse.
pub fn quartz_to_cocoa(r: RectF, main_height: f64) -> RectF {
    RectF {
        x: r.x,
        y: main_height - (r.y + r.h),
        w: r.w,
        h: r.h,
    }
}

/// Cocoa → Quartz (same formula; named for readability).
pub fn cocoa_to_quartz(r: RectF, main_height: f64) -> RectF {
    quartz_to_cocoa(r, main_height)
}

/// A Vision bounding box (normalised, origin bottom-left) → image pixels
/// (origin top-left), clamped to the image.
pub fn vision_to_pixels(b: RectF, img_w: u32, img_h: u32) -> Rect {
    let (iw, ih) = (img_w as f64, img_h as f64);
    let x0 = (b.x * iw).clamp(0.0, iw);
    let x1 = ((b.x + b.w) * iw).clamp(0.0, iw);
    // Flip: Vision's y is the box's bottom edge measured from the bottom.
    let y0 = ((1.0 - (b.y + b.h)) * ih).clamp(0.0, ih);
    let y1 = ((1.0 - b.y) * ih).clamp(0.0, ih);
    RectF {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    }
    .outer()
}

/// The part of `r` inside `bounds`, or `None` if they don't overlap.
pub fn clip(r: Rect, bounds: Rect) -> Option<Rect> {
    let x0 = r.x.max(bounds.x);
    let y0 = r.y.max(bounds.y);
    let x1 = (r.x + r.w as i32).min(bounds.x + bounds.w as i32);
    let y1 = (r.y + r.h as i32).min(bounds.y + bounds.h as i32);
    (x1 > x0 && y1 > y0).then(|| Rect {
        x: x0,
        y: y0,
        w: (x1 - x0) as u32,
        h: (y1 - y0) as u32,
    })
}

/// Copy `h` rows of `row_bytes` each from a strided buffer into a tight one
/// (CVPixelBuffer rows are padded for alignment).
pub fn copy_rows(src: &[u8], src_stride: usize, row_bytes: usize, h: usize, dst: &mut Vec<u8>) {
    dst.clear();
    dst.reserve(row_bytes * h);
    for y in 0..h {
        let start = y * src_stride;
        match src.get(start..start + row_bytes) {
            Some(row) => dst.extend_from_slice(row),
            None => break,
        }
    }
}

/// `SCFrameStatus` values. Only `Complete` frames carry new pixels; `Idle`
/// means nothing changed, which ScreenCaptureKit sends instead of a frame.
pub mod frame_status {
    pub const COMPLETE: i64 = 0;
    pub const IDLE: i64 = 1;
    pub const BLANK: i64 = 2;
    pub const SUSPENDED: i64 = 3;
    pub const STARTED: i64 = 4;
    pub const STOPPED: i64 = 5;

    /// A frame worth handing to the change gate.
    pub fn has_pixels(status: i64) -> bool {
        status == COMPLETE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumb_halves_until_it_fits() {
        // 1512×982 pt MacBook Pro at 2× = 3024×1964 px → 1512×982 → 756×491.
        assert_eq!(thumb_size(1512.0, 982.0, 2.0, 1024), (756, 491));
        // Already small enough: native pixels.
        assert_eq!(thumb_size(800.0, 600.0, 1.0, 1024), (800, 600));
        // Exactly the limit stays.
        assert_eq!(thumb_size(1024.0, 768.0, 1.0, 1024), (1024, 768));
        // Degenerate input never gives zero.
        assert_eq!(thumb_size(0.0, 0.0, 0.0, 0), (1, 1));
    }

    #[test]
    fn quartz_cocoa_round_trip() {
        // Main display 900 pt tall; a window 100 pt from the top, 200 tall.
        let q = RectF {
            x: 10.0,
            y: 100.0,
            w: 300.0,
            h: 200.0,
        };
        let c = quartz_to_cocoa(q, 900.0);
        assert_eq!(c.y, 600.0); // bottom edge 300 pt up from the bottom
        assert_eq!(cocoa_to_quartz(c, 900.0), q);
        // A display above the main one has negative Quartz y and Cocoa y > height.
        let above = quartz_to_cocoa(
            RectF {
                x: 0.0,
                y: -1080.0,
                w: 1920.0,
                h: 1080.0,
            },
            900.0,
        );
        assert_eq!(above.y, 900.0);
    }

    #[test]
    fn vision_boxes_flip_to_top_left() {
        // Bottom-left quarter of a 200×100 image.
        let r = vision_to_pixels(
            RectF {
                x: 0.0,
                y: 0.0,
                w: 0.5,
                h: 0.5,
            },
            200,
            100,
        );
        assert_eq!(
            r,
            Rect {
                x: 0,
                y: 50,
                w: 100,
                h: 50
            }
        );
        // A word near the top: y = 0.9..1.0 → pixel rows 0..10.
        let top = vision_to_pixels(
            RectF {
                x: 0.25,
                y: 0.9,
                w: 0.1,
                h: 0.1,
            },
            200,
            100,
        );
        assert_eq!((top.x, top.y, top.w, top.h), (50, 0, 20, 10));
        // Out-of-range boxes are clamped.
        let out = vision_to_pixels(
            RectF {
                x: -0.1,
                y: -0.1,
                w: 1.5,
                h: 1.5,
            },
            10,
            10,
        );
        assert_eq!(
            out,
            Rect {
                x: 0,
                y: 0,
                w: 10,
                h: 10
            }
        );
    }

    #[test]
    fn outer_rounds_outwards() {
        let r = RectF {
            x: 1.5,
            y: -0.5,
            w: 2.0,
            h: 1.0,
        }
        .outer();
        assert_eq!(
            r,
            Rect {
                x: 1,
                y: -1,
                w: 3,
                h: 2
            }
        );
    }

    #[test]
    fn clip_to_bounds() {
        let b = Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 100,
        };
        let r = Rect {
            x: 90,
            y: -10,
            w: 20,
            h: 20,
        };
        assert_eq!(
            clip(r, b),
            Some(Rect {
                x: 90,
                y: 0,
                w: 10,
                h: 10
            })
        );
        assert_eq!(
            clip(
                Rect {
                    x: 200,
                    y: 0,
                    w: 5,
                    h: 5
                },
                b
            ),
            None
        );
    }

    #[test]
    fn copy_rows_drops_padding() {
        // 2 rows of 3 bytes, stride 4.
        let src = [1, 2, 3, 0, 4, 5, 6, 0];
        let mut dst = Vec::new();
        copy_rows(&src, 4, 3, 2, &mut dst);
        assert_eq!(dst, [1, 2, 3, 4, 5, 6]);
        // Short source: stops instead of panicking.
        copy_rows(&src[..6], 4, 3, 2, &mut dst);
        assert_eq!(dst, [1, 2, 3]);
    }

    #[test]
    fn only_complete_frames_have_pixels() {
        use frame_status::*;
        assert!(has_pixels(COMPLETE));
        for s in [IDLE, BLANK, SUSPENDED, STARTED, STOPPED] {
            assert!(!has_pixels(s));
        }
    }
}
