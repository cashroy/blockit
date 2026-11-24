//! Change gate: decides which parts of a captured frame are worth scanning.
//!
//! Most of the time almost nothing on screen changes (a caret blinks, the
//! clock ticks). The gate compares the downscaled frame with the previous one
//! in square cells, only inside the backend's dirty rects, and returns the
//! changed areas as regions. Callers then:
//! - run the image classifier only when a region is image-shaped
//!   ([`Region::image`], at least `image_side` cells both ways), and only on
//!   those regions (tiling, S5);
//! - run OCR on changed regions (S6), rate-limited.
//!
//! Pure code (no OS calls), so it's the same on every platform.

use blockit_core::platform::{Frame, ImageView, PixelFormat, Rect};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GateConfig {
    /// Cell size in thumbnail pixels.
    pub cell: u32,
    /// A pixel counts as changed if its luma moved by more than this.
    pub pixel_tol: u8,
    /// A cell counts as changed if at least this many pixels changed.
    pub min_pixels: u32,
    /// A region is "image-shaped" if it spans at least this many cells in
    /// both directions.
    pub image_side: u32,
    /// More regions than this are merged into one bounding box (a full
    /// redraw, scattered changes).
    pub max_regions: usize,
}

impl Default for GateConfig {
    fn default() -> Self {
        Self {
            // At the default ~1/2 downscale a cell is 32 screen px, so an
            // image region (3 cells) is at least ~96 screen px each way.
            cell: 16,
            pixel_tol: 12,
            min_pixels: 4,
            image_side: 3,
            max_regions: 48,
        }
    }
}

/// One connected area of changed cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    /// In thumbnail (frame image) pixels.
    pub thumb: Rect,
    /// In screen coordinates.
    pub screen: Rect,
    /// Changed cells in this region.
    pub cells: u32,
    /// Big enough both ways to hold an image worth classifying.
    pub image: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GateOutcome {
    pub regions: Vec<Region>,
    pub changed_cells: u32,
    pub total_cells: u32,
}

impl GateOutcome {
    pub fn changed_fraction(&self) -> f32 {
        if self.total_cells == 0 {
            0.0
        } else {
            self.changed_cells as f32 / self.total_cells as f32
        }
    }
    /// Anything changed at all (OCR candidates).
    pub fn is_changed(&self) -> bool {
        !self.regions.is_empty()
    }
    /// At least one image-shaped region: run the pixel classifier.
    pub fn pass_pixels(&self) -> bool {
        self.regions.iter().any(|r| r.image)
    }
    pub fn image_regions(&self) -> impl Iterator<Item = &Region> {
        self.regions.iter().filter(|r| r.image)
    }
}

/// Per-monitor gate state: the previous frame's luma.
#[derive(Debug, Clone)]
pub struct ChangeGate {
    cfg: GateConfig,
    w: u32,
    h: u32,
    cols: u32,
    rows: u32,
    prev: Vec<u8>,
    touched: Vec<bool>,
    changed: Vec<bool>,
    primed: bool,
}

/// Maps between thumbnail and screen coordinates for one frame.
#[derive(Debug, Clone, Copy)]
pub struct Mapping {
    pub origin_x: i32,
    pub origin_y: i32,
    /// Thumbnail px per screen px.
    pub scale: f32,
}

impl Mapping {
    pub const IDENTITY: Self = Self {
        origin_x: 0,
        origin_y: 0,
        scale: 1.0,
    };

    pub fn to_screen(&self, r: Rect) -> Rect {
        let s = self.scale.max(1e-6);
        let x0 = (r.x as f32 / s).floor() as i32;
        let y0 = (r.y as f32 / s).floor() as i32;
        let x1 = ((r.x as f32 + r.w as f32) / s).ceil() as i32;
        let y1 = ((r.y as f32 + r.h as f32) / s).ceil() as i32;
        Rect {
            x: self.origin_x + x0,
            y: self.origin_y + y0,
            w: (x1 - x0).max(0) as u32,
            h: (y1 - y0).max(0) as u32,
        }
    }

    /// Screen rect → thumbnail rect, rounded outwards, clamped to `w`×`h`.
    pub fn to_thumb(&self, r: Rect, w: u32, h: u32) -> Rect {
        let s = self.scale;
        let fx0 = (r.x - self.origin_x) as f32 * s;
        let fy0 = (r.y - self.origin_y) as f32 * s;
        let x0 = (fx0.floor() as i64).clamp(0, w as i64);
        let y0 = (fy0.floor() as i64).clamp(0, h as i64);
        let x1 = ((fx0 + r.w as f32 * s).ceil() as i64).clamp(0, w as i64);
        let y1 = ((fy0 + r.h as f32 * s).ceil() as i64).clamp(0, h as i64);
        Rect {
            x: x0 as i32,
            y: y0 as i32,
            w: (x1 - x0) as u32,
            h: (y1 - y0) as u32,
        }
    }
}

impl Default for ChangeGate {
    fn default() -> Self {
        Self::new(GateConfig::default())
    }
}

impl ChangeGate {
    pub fn new(cfg: GateConfig) -> Self {
        Self {
            cfg: GateConfig {
                cell: cfg.cell.max(1),
                max_regions: cfg.max_regions.max(1),
                ..cfg
            },
            w: 0,
            h: 0,
            cols: 0,
            rows: 0,
            prev: Vec::new(),
            touched: Vec::new(),
            changed: Vec::new(),
            primed: false,
        }
    }

    pub fn config(&self) -> &GateConfig {
        &self.cfg
    }

    /// Forget the previous frame: the next check reports the whole screen.
    pub fn reset(&mut self) {
        self.primed = false;
    }

    /// Check a captured frame, trusting its dirty rects.
    pub fn check(&mut self, frame: &Frame<'_>) -> GateOutcome {
        let map = Mapping {
            origin_x: frame.bounds.x,
            origin_y: frame.bounds.y,
            scale: frame.scale,
        };
        let (w, h) = (frame.image.width, frame.image.height);
        // Avoid an allocation in the common few-rects case.
        let mut small = [Rect::default(); 16];
        let thumbs: Vec<Rect>;
        let dirty: &[Rect] = if frame.dirty.len() <= small.len() {
            for (d, r) in small.iter_mut().zip(frame.dirty) {
                *d = map.to_thumb(*r, w, h);
            }
            &small[..frame.dirty.len()]
        } else {
            thumbs = frame.dirty.iter().map(|r| map.to_thumb(*r, w, h)).collect();
            &thumbs
        };
        self.check_image(frame.image, Some(dirty), map)
    }

    /// Check an image. `dirty` (thumbnail px) limits where to look; `None`
    /// means "anything may have changed".
    pub fn check_image(
        &mut self,
        img: ImageView<'_>,
        dirty: Option<&[Rect]>,
        map: Mapping,
    ) -> GateOutcome {
        let cell = self.cfg.cell;
        if img.width != self.w || img.height != self.h {
            self.w = img.width;
            self.h = img.height;
            self.cols = img.width.div_ceil(cell);
            self.rows = img.height.div_ceil(cell);
            self.prev = vec![0; (img.width * img.height) as usize];
            let n = (self.cols * self.rows) as usize;
            self.touched = vec![false; n];
            self.changed = vec![false; n];
            self.primed = false;
        }
        let total = self.cols * self.rows;
        let mut out = GateOutcome {
            total_cells: total,
            ..Default::default()
        };
        if total == 0 || !bytes_ok(&img) {
            return out;
        }

        // 1. Which cells to look at.
        let all = !self.primed || dirty.is_none();
        self.touched.fill(all);
        self.changed.fill(false);
        if !all {
            for r in dirty.unwrap_or_default() {
                if r.w == 0 || r.h == 0 {
                    continue;
                }
                let x0 = r.x.max(0) as u32 / cell;
                let y0 = r.y.max(0) as u32 / cell;
                let x1 = ((r.x.max(0) as u32 + r.w).min(self.w)).div_ceil(cell);
                let y1 = ((r.y.max(0) as u32 + r.h).min(self.h)).div_ceil(cell);
                for cy in y0..y1.min(self.rows) {
                    for cx in x0..x1.min(self.cols) {
                        self.touched[(cy * self.cols + cx) as usize] = true;
                    }
                }
            }
        }

        // 2. Compare touched cells with the previous luma (and update it).
        let first = !self.primed;
        for cy in 0..self.rows {
            for cx in 0..self.cols {
                let i = (cy * self.cols + cx) as usize;
                if !self.touched[i] {
                    continue;
                }
                let n = self.diff_cell(&img, cx * cell, cy * cell);
                self.changed[i] = first || n >= self.cfg.min_pixels;
            }
        }
        self.primed = true;

        // 3. Connected changed cells (8-neighbour) → regions.
        let mut seen = vec![false; total as usize];
        let mut stack = Vec::new();
        for start in 0..total as usize {
            if !self.changed[start] || seen[start] {
                continue;
            }
            seen[start] = true;
            stack.push(start);
            let (mut x0, mut y0, mut x1, mut y1, mut cells) = (u32::MAX, u32::MAX, 0, 0, 0u32);
            while let Some(i) = stack.pop() {
                let (cx, cy) = (i as u32 % self.cols, i as u32 / self.cols);
                cells += 1;
                x0 = x0.min(cx);
                y0 = y0.min(cy);
                x1 = x1.max(cx);
                y1 = y1.max(cy);
                for dy in -1i32..=1 {
                    for dx in -1i32..=1 {
                        let (nx, ny) = (cx as i32 + dx, cy as i32 + dy);
                        if nx < 0 || ny < 0 || nx >= self.cols as i32 || ny >= self.rows as i32 {
                            continue;
                        }
                        let j = (ny as u32 * self.cols + nx as u32) as usize;
                        if self.changed[j] && !seen[j] {
                            seen[j] = true;
                            stack.push(j);
                        }
                    }
                }
            }
            out.changed_cells += cells;
            out.regions.push(self.region(x0, y0, x1, y1, cells, map));
        }

        if out.regions.len() > self.cfg.max_regions {
            let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
            for r in &out.regions {
                x0 = x0.min(r.thumb.x as u32 / cell);
                y0 = y0.min(r.thumb.y as u32 / cell);
                x1 = x1.max((r.thumb.x as u32 + r.thumb.w - 1) / cell);
                y1 = y1.max((r.thumb.y as u32 + r.thumb.h - 1) / cell);
            }
            let cells = out.changed_cells;
            out.regions = vec![self.region(x0, y0, x1, y1, cells, map)];
        }
        // Biggest first: the scanner may only have budget for a few.
        out.regions.sort_by_key(|r| std::cmp::Reverse(r.cells));
        out
    }

    fn region(&self, x0: u32, y0: u32, x1: u32, y1: u32, cells: u32, map: Mapping) -> Region {
        let c = self.cfg.cell;
        let px = x0 * c;
        let py = y0 * c;
        let thumb = Rect {
            x: px as i32,
            y: py as i32,
            w: ((x1 + 1) * c).min(self.w) - px,
            h: ((y1 + 1) * c).min(self.h) - py,
        };
        Region {
            thumb,
            screen: map.to_screen(thumb),
            cells,
            image: x1 - x0 + 1 >= self.cfg.image_side && y1 - y0 + 1 >= self.cfg.image_side,
        }
    }

    /// Changed pixels in the cell at (`x`, `y`); writes the new luma back.
    fn diff_cell(&mut self, img: &ImageView<'_>, x: u32, y: u32) -> u32 {
        let cw = self.cfg.cell.min(self.w - x);
        let ch = self.cfg.cell.min(self.h - y);
        let tol = self.cfg.pixel_tol as i16;
        let bpp = bpp(img.format);
        let mut n = 0;
        for row in y..y + ch {
            let src = &img.data[(row * img.stride + x * bpp) as usize..][..(cw * bpp) as usize];
            let dst = &mut self.prev[(row * self.w + x) as usize..][..cw as usize];
            for (d, px) in dst.iter_mut().zip(src.chunks_exact(bpp as usize)) {
                let l = luma(img.format, px);
                if (l as i16 - *d as i16).abs() > tol {
                    n += 1;
                }
                *d = l;
            }
        }
        n
    }
}

fn bpp(f: PixelFormat) -> u32 {
    match f {
        PixelFormat::Bgra8 => 4,
        PixelFormat::Rgb8 => 3,
        PixelFormat::Gray8 => 1,
    }
}

fn bytes_ok(img: &ImageView<'_>) -> bool {
    let row = img.width as u64 * bpp(img.format) as u64;
    img.stride as u64 >= row
        && img.height > 0
        && img.data.len() as u64 >= img.stride as u64 * (img.height as u64 - 1) + row
}

#[inline]
fn luma(f: PixelFormat, px: &[u8]) -> u8 {
    let (r, g, b) = match f {
        PixelFormat::Bgra8 => (px[2], px[1], px[0]),
        PixelFormat::Rgb8 => (px[0], px[1], px[2]),
        PixelFormat::Gray8 => return px[0],
    };
    ((r as u32 * 77 + g as u32 * 150 + b as u32 * 29) >> 8) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use blockit_core::platform::MonitorId;

    const W: u32 = 160;
    const H: u32 = 96;

    fn img(data: &[u8]) -> ImageView<'_> {
        ImageView {
            width: W,
            height: H,
            stride: W,
            format: PixelFormat::Gray8,
            data,
        }
    }

    fn fill(buf: &mut [u8], x: u32, y: u32, w: u32, h: u32, v: u8) {
        for row in y..y + h {
            for col in x..x + w {
                buf[(row * W + col) as usize] = v;
            }
        }
    }

    fn full() -> Rect {
        Rect {
            x: 0,
            y: 0,
            w: W,
            h: H,
        }
    }

    fn primed(a: &[u8]) -> ChangeGate {
        let mut g = ChangeGate::default();
        let o = g.check_image(img(a), None, Mapping::IDENTITY);
        assert_eq!(o.regions.len(), 1, "first frame is one full region");
        assert!(o.pass_pixels());
        assert_eq!(o.changed_cells, o.total_cells);
        g
    }

    #[test]
    fn unchanged_frame_has_no_regions() {
        let a = vec![100; (W * H) as usize];
        let mut g = primed(&a);
        let o = g.check_image(img(&a), Some(&[full()]), Mapping::IDENTITY);
        assert!(!o.is_changed());
        assert_eq!(o.changed_fraction(), 0.0);
    }

    #[test]
    fn caret_sized_change_is_ocr_only() {
        let mut a = vec![100; (W * H) as usize];
        let mut g = primed(&a);
        fill(&mut a, 20, 20, 2, 10, 0);
        let o = g.check_image(img(&a), Some(&[full()]), Mapping::IDENTITY);
        assert_eq!(o.regions.len(), 1);
        assert!(o.is_changed());
        assert!(!o.pass_pixels());
    }

    #[test]
    fn image_sized_change_passes() {
        let mut a = vec![100; (W * H) as usize];
        let mut g = primed(&a);
        fill(&mut a, 40, 20, 50, 50, 220);
        let o = g.check_image(img(&a), Some(&[full()]), Mapping::IDENTITY);
        assert!(o.pass_pixels());
        let r = o.regions[0];
        // Cells 2..=5 both ways (16 px cells).
        assert_eq!(
            r.thumb,
            Rect {
                x: 32,
                y: 16,
                w: 64,
                h: 64
            }
        );
        assert_eq!(r.cells, 16);
    }

    #[test]
    fn noise_below_tolerance_is_ignored() {
        let mut a = vec![100; (W * H) as usize];
        let mut g = primed(&a);
        fill(&mut a, 0, 0, W, H, 108);
        let o = g.check_image(img(&a), Some(&[full()]), Mapping::IDENTITY);
        assert!(!o.is_changed());
    }

    #[test]
    fn changes_outside_dirty_rects_are_not_read() {
        let mut a = vec![100; (W * H) as usize];
        let mut g = primed(&a);
        fill(&mut a, 100, 50, 40, 40, 0);
        let dirty = [Rect {
            x: 0,
            y: 0,
            w: 30,
            h: 30,
        }];
        let o = g.check_image(img(&a), Some(&dirty), Mapping::IDENTITY);
        assert!(!o.is_changed());
        // No dirty rects at all: nothing to do.
        let o = g.check_image(img(&a), Some(&[]), Mapping::IDENTITY);
        assert!(!o.is_changed());
    }

    #[test]
    fn separate_changes_are_separate_regions_biggest_first() {
        let mut a = vec![100; (W * H) as usize];
        let mut g = primed(&a);
        fill(&mut a, 0, 0, 10, 10, 0);
        fill(&mut a, 96, 32, 60, 60, 0);
        let o = g.check_image(img(&a), None, Mapping::IDENTITY);
        assert_eq!(o.regions.len(), 2);
        assert!(o.regions[0].cells > o.regions[1].cells);
        assert!(o.regions[0].image && !o.regions[1].image);
    }

    #[test]
    fn too_many_regions_merge_into_one() {
        let mut a = vec![100; (W * H) as usize];
        let mut g = ChangeGate::new(GateConfig {
            max_regions: 2,
            ..Default::default()
        });
        g.check_image(img(&a), None, Mapping::IDENTITY);
        for i in 0..4 {
            fill(&mut a, i * 40, 0, 4, 4, 0);
        }
        let o = g.check_image(img(&a), None, Mapping::IDENTITY);
        assert_eq!(o.regions.len(), 1);
        assert_eq!(o.regions[0].cells, 4);
        assert_eq!(o.regions[0].thumb.x, 0);
        assert_eq!(o.regions[0].thumb.w, 128);
    }

    #[test]
    fn size_change_reprimes() {
        let a = vec![100; (W * H) as usize];
        let mut g = primed(&a);
        let b = vec![100; 64 * 64];
        let o = g.check_image(
            ImageView {
                width: 64,
                height: 64,
                stride: 64,
                format: PixelFormat::Gray8,
                data: &b,
            },
            Some(&[]),
            Mapping::IDENTITY,
        );
        assert_eq!(o.changed_cells, 16);
    }

    #[test]
    fn bgra_frame_maps_dirty_and_regions_to_screen() {
        // Second monitor at x = 1920, captured at half scale.
        let (w, h) = (64u32, 64u32);
        let mut a = vec![0u8; (w * h * 4) as usize];
        let mut g = ChangeGate::default();
        let bounds = Rect {
            x: 1920,
            y: 0,
            w: 128,
            h: 128,
        };
        let mut frame = |data: &[u8], dirty: &[Rect]| -> GateOutcome {
            let f = Frame {
                monitor: MonitorId(2),
                bounds,
                image: ImageView {
                    width: w,
                    height: h,
                    stride: w * 4,
                    format: PixelFormat::Bgra8,
                    data,
                },
                scale: 0.5,
                dirty,
            };
            g.check(&f)
        };
        let _ = frame(&a, &[bounds]);
        // Thumb pixels 40..56 both ways go white; dirty rect in screen px.
        for y in 40..56 {
            for x in 40..56 {
                let i = ((y * w + x) * 4) as usize;
                a[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        let dirty = [Rect {
            x: 1920 + 80,
            y: 80,
            w: 32,
            h: 32,
        }];
        let o = frame(&a, &dirty);
        assert_eq!(o.regions.len(), 1);
        let r = o.regions[0];
        assert_eq!(
            r.thumb,
            Rect {
                x: 32,
                y: 32,
                w: 32,
                h: 32
            }
        );
        assert_eq!(
            r.screen,
            Rect {
                x: 1920 + 64,
                y: 64,
                w: 64,
                h: 64
            }
        );
    }

    #[test]
    fn mapping_round_trips_and_clamps() {
        let m = Mapping {
            origin_x: -1280,
            origin_y: 100,
            scale: 0.25,
        };
        let t = m.to_thumb(
            Rect {
                x: -1280 + 8,
                y: 100 + 8,
                w: 16,
                h: 16,
            },
            320,
            180,
        );
        assert_eq!(
            t,
            Rect {
                x: 2,
                y: 2,
                w: 4,
                h: 4
            }
        );
        assert_eq!(
            m.to_screen(t),
            Rect {
                x: -1272,
                y: 108,
                w: 16,
                h: 16
            }
        );
        let off = m.to_thumb(
            Rect {
                x: -5000,
                y: 0,
                w: 100,
                h: 100,
            },
            320,
            180,
        );
        assert_eq!(off.w, 0);
    }
}
