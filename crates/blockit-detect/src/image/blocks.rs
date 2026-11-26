//! Image-like boxes inside a big changed area (feed thumbnails).
//!
//! A scrolling feed or a freshly opened page changes most of the screen, so
//! the change gate hands over one huge region. Squashing that to 224² makes
//! each thumbnail ~50 px: too small for the classifier. This pass finds the
//! photo-like rectangles inside such a region so each one can be classified
//! at its own scale.
//!
//! Per 8 px cell of the thumbnail it looks at the luma histogram (16 bins):
//! UI is flat (one bin) and text is mostly two tones (background + ink), so
//! the top two bins hold nearly every pixel. Photos spread over many bins.
//! "Textured" cells are closed by one cell (to bridge smooth patches like sky)
//! and joined into 4-connected components; each component's bounding box,
//! if big enough and mostly textured, is a box. Cost: one pass over the
//! region's pixels plus a cell grid (~1 ms for a 960×540 thumbnail).

use blockit_core::platform::{ImageView, PixelFormat, Rect};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlockConfig {
    /// Cell side in thumbnail px.
    pub cell: u32,
    /// A cell is textured if the top two luma bins hold less than this share.
    pub max_top2: f32,
    /// ...and its luma range is at least this.
    pub min_range: u8,
    /// Smallest box side (thumbnail px).
    pub min_side: u32,
    /// Textured cells per box cell (after closing), at least.
    pub min_fill: f32,
    /// Most boxes returned (biggest first).
    pub max_boxes: usize,
}

impl Default for BlockConfig {
    fn default() -> Self {
        Self {
            cell: 8,
            max_top2: 0.7,
            min_range: 32,
            min_side: 40,
            min_fill: 0.25,
            max_boxes: 12,
        }
    }
}

#[inline]
fn luma(img: &ImageView<'_>, row: usize, x: u32) -> u8 {
    match img.format {
        PixelFormat::Bgra8 => {
            let p = &img.data[row + x as usize * 4..][..3];
            ((p[2] as u32 * 77 + p[1] as u32 * 150 + p[0] as u32 * 29) >> 8) as u8
        }
        PixelFormat::Rgb8 => {
            let p = &img.data[row + x as usize * 3..][..3];
            ((p[0] as u32 * 77 + p[1] as u32 * 150 + p[2] as u32 * 29) >> 8) as u8
        }
        PixelFormat::Gray8 => img.data[row + x as usize],
    }
}

/// Textured-cell grid for `area` (clamped to the image): `(grid, cols, rows)`.
fn texture_grid(img: &ImageView<'_>, area: Rect, cfg: &BlockConfig) -> (Vec<bool>, usize, usize) {
    let c = cfg.cell.max(2);
    let cols = (area.w / c) as usize;
    let rows = (area.h / c) as usize;
    let mut grid = vec![false; cols * rows];
    let n = (c * c) as f32;
    let mut hist = [0u16; 16];
    for gy in 0..rows {
        for gx in 0..cols {
            hist.fill(0);
            let (mut lo, mut hi) = (255u8, 0u8);
            let x0 = area.x as u32 + gx as u32 * c;
            let y0 = area.y as u32 + gy as u32 * c;
            for y in y0..y0 + c {
                let row = (y * img.stride) as usize;
                for x in x0..x0 + c {
                    let l = luma(img, row, x);
                    hist[(l >> 4) as usize] += 1;
                    lo = lo.min(l);
                    hi = hi.max(l);
                }
            }
            if hi - lo < cfg.min_range {
                continue;
            }
            let (mut a, mut b) = (0u16, 0u16);
            for &h in &hist {
                if h > a {
                    b = a;
                    a = h;
                } else if h > b {
                    b = h;
                }
            }
            grid[gy * cols + gx] = ((a + b) as f32 / n) < cfg.max_top2;
        }
    }
    (grid, cols, rows)
}

/// 3×3 dilation then erosion (fills one-cell holes and gaps).
fn close(g: &[bool], cols: usize, rows: usize) -> Vec<bool> {
    let pass = |src: &[bool], want: bool| -> Vec<bool> {
        let mut out = src.to_vec();
        for y in 0..rows {
            for x in 0..cols {
                let mut hit = false;
                for dy in -1i32..=1 {
                    for dx in -1i32..=1 {
                        let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                        let v = if nx < 0 || ny < 0 || nx >= cols as i32 || ny >= rows as i32 {
                            // Outside counts as "not textured" for dilation
                            // and as "textured" for erosion (keeps edges).
                            !want
                        } else {
                            src[ny as usize * cols + nx as usize]
                        };
                        hit |= v == want;
                    }
                }
                out[y * cols + x] = if want { hit } else { !hit };
            }
        }
        out
    };
    pass(&pass(g, true), false)
}

/// Image-like boxes inside `area` (image px), biggest first.
pub fn find(img: &ImageView<'_>, area: Rect, cfg: &BlockConfig) -> Vec<Rect> {
    let Some(area) = super::prep::clamp(img, area) else {
        return Vec::new();
    };
    let (raw, cols, rows) = texture_grid(img, area, cfg);
    if cols == 0 || rows == 0 {
        return Vec::new();
    }
    let grid = close(&raw, cols, rows);
    let mut label = vec![u32::MAX; cols * rows];
    let mut stack = Vec::new();
    let mut out: Vec<Rect> = Vec::new();
    let c = cfg.cell.max(2);
    for start in 0..grid.len() {
        if !grid[start] || label[start] != u32::MAX {
            continue;
        }
        let id = out.len() as u32;
        label[start] = id;
        stack.push(start);
        let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
        while let Some(i) = stack.pop() {
            let (x, y) = (i % cols, i / cols);
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
            let mut visit = |j: usize| {
                if grid[j] && label[j] == u32::MAX {
                    label[j] = id;
                    stack.push(j);
                }
            };
            if x > 0 {
                visit(i - 1);
            }
            if x + 1 < cols {
                visit(i + 1);
            }
            if y > 0 {
                visit(i - cols);
            }
            if y + 1 < rows {
                visit(i + cols);
            }
        }
        // Grow by one cell: edge cells of a photo that are half background
        // aren't textured, so the cell box can sit inside the photo. The
        // XY-cut trims the flat border back to the exact edge.
        let (gx0, gy0) = (x0.saturating_sub(1), y0.saturating_sub(1));
        let (gx1, gy1) = ((x1 + 1).min(cols - 1), (y1 + 1).min(rows - 1));
        out.push(Rect {
            x: area.x + (gx0 as u32 * c) as i32,
            y: area.y + (gy0 as u32 * c) as i32,
            w: (gx1 - gx0 + 1) as u32 * c,
            h: (gy1 - gy0 + 1) as u32 * c,
        });
    }
    // Share of textured cells (before closing) inside a rect.
    let fill = |r: Rect| -> f32 {
        let gx0 = ((r.x - area.x) as u32 / c) as usize;
        let gy0 = ((r.y - area.y) as u32 / c) as usize;
        let gx1 = (((r.x - area.x) as u32 + r.w).div_ceil(c) as usize).min(cols);
        let gy1 = (((r.y - area.y) as u32 + r.h).div_ceil(c) as usize).min(rows);
        let (mut t, mut n) = (0u32, 0u32);
        for gy in gy0..gy1 {
            for gx in gx0..gx1 {
                t += raw[gy * cols + gx] as u32;
                n += 1;
            }
        }
        if n == 0 { 0.0 } else { t as f32 / n as f32 }
    };
    let mut boxes: Vec<Rect> = Vec::new();
    for r in out {
        if r.w.min(r.h) < cfg.min_side {
            continue;
        }
        let mut parts = Vec::new();
        xy_cut(img, r, cfg, 0, &mut parts);
        boxes.extend(parts.into_iter().filter(|p| {
            p.w.min(p.h) >= cfg.min_side && fill(*p) >= cfg.min_fill && framed(img, area, *p)
        }));
    }
    boxes.sort_by_key(|r| std::cmp::Reverse(r.area()));
    boxes.truncate(cfg.max_boxes);
    boxes
}

/// Luma range along each side of the ring just outside a box for it to
/// count as framed by flat background.
const RING_FLAT: u8 = 16;

/// A thumbnail sits on flat page background: the line 2 px outside each
/// side is near one colour (or outside `area`). A piece of a bigger photo
/// (cut at a patch of sky) isn't framed like that, and classifying such
/// zoomed-in pieces of people on their own was the main source of false
/// positives.
fn framed(img: &ImageView<'_>, area: Rect, b: Rect) -> bool {
    const GAP: i32 = 2;
    let (ax0, ay0) = (area.x, area.y);
    let (ax1, ay1) = (area.x + area.w as i32, area.y + area.h as i32);
    let (x0, y0) = (b.x - GAP, b.y - GAP);
    let (x1, y1) = (b.x + b.w as i32 - 1 + GAP, b.y + b.h as i32 - 1 + GAP);
    let flat = |pts: &mut dyn Iterator<Item = (i32, i32)>| -> bool {
        let (mut lo, mut hi) = (255u8, 0u8);
        for (x, y) in pts {
            let l = luma(img, (y as u32 * img.stride) as usize, x as u32);
            lo = lo.min(l);
            hi = hi.max(l);
        }
        hi.saturating_sub(lo) <= RING_FLAT
    };
    let xs = b.x.max(ax0)..(b.x + b.w as i32).min(ax1);
    let ys = b.y.max(ay0)..(b.y + b.h as i32).min(ay1);
    let side_h = |y: i32| y < ay0 || y >= ay1 || flat(&mut xs.clone().map(|x| (x, y)));
    let side_v = |x: i32| x < ax0 || x >= ax1 || flat(&mut ys.clone().map(|y| (x, y)));
    side_h(y0) && side_h(y1) && side_v(x0) && side_v(x1)
}

/// Luma range under which a whole pixel row/column counts as a gutter.
const FLAT: u8 = 10;
/// Gutters at least this wide (px) split a box.
const MIN_GUTTER: u32 = 2;

/// Flat flag per column (`cols`) or per row of `r`.
fn flat_lines(img: &ImageView<'_>, r: Rect, cols: bool) -> Vec<bool> {
    let n = if cols { r.w } else { r.h } as usize;
    let mut lo = vec![255u8; n];
    let mut hi = vec![0u8; n];
    for y in 0..r.h {
        let row = ((r.y as u32 + y) * img.stride) as usize;
        for x in 0..r.w {
            let l = luma(img, row, r.x as u32 + x);
            let i = if cols { x } else { y } as usize;
            lo[i] = lo[i].min(l);
            hi[i] = hi[i].max(l);
        }
    }
    lo.iter().zip(&hi).map(|(a, b)| b - a <= FLAT).collect()
}

/// Recursive XY-cut: trim flat borders, split at flat gutters (columns
/// first, then rows), until nothing splits. Feeds put thumbnails a few px
/// apart, which the cell grid can't see.
fn xy_cut(img: &ImageView<'_>, r: Rect, cfg: &BlockConfig, depth: u32, out: &mut Vec<Rect>) {
    if r.w.min(r.h) < cfg.min_side {
        return;
    }
    for cols in [true, false] {
        let flat = flat_lines(img, r, cols);
        // Content spans between gutters (flat runs ≥ MIN_GUTTER, or any
        // flat run at the border).
        let n = flat.len() as u32;
        let mut spans: Vec<(u32, u32)> = Vec::new();
        let (mut start, mut i) = (None::<u32>, 0u32);
        while i < n {
            if !flat[i as usize] {
                start.get_or_insert(i);
                i += 1;
                continue;
            }
            let g0 = i;
            while i < n && flat[i as usize] {
                i += 1;
            }
            if (i - g0 >= MIN_GUTTER || g0 == 0 || i == n)
                && let Some(s0) = start.take()
            {
                spans.push((s0, g0));
            }
        }
        if let Some(s0) = start {
            spans.push((s0, n));
        }
        let whole = spans.len() == 1 && spans[0] == (0, n);
        if whole {
            continue;
        }
        if depth >= 8 {
            break;
        }
        for (a, b) in spans {
            let sub = if cols {
                Rect {
                    x: r.x + a as i32,
                    y: r.y,
                    w: b - a,
                    h: r.h,
                }
            } else {
                Rect {
                    x: r.x,
                    y: r.y + a as i32,
                    w: r.w,
                    h: b - a,
                }
            };
            xy_cut(img, sub, cfg, depth + 1, out);
        }
        return;
    }
    out.push(r);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// White page, grey "text" lines, and noisy "photos" at `photos`.
    fn page(w: u32, h: u32, photos: &[Rect]) -> Vec<u8> {
        let mut v = vec![255u8; (w * h * 4) as usize];
        let mut s = 12345u32;
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                let inside = photos.iter().any(|r| {
                    x as i32 >= r.x
                        && (x as i32) < r.x + r.w as i32
                        && y as i32 >= r.y
                        && (y as i32) < r.y + r.h as i32
                });
                let px = if inside {
                    s ^= s << 13;
                    s ^= s >> 17;
                    s ^= s << 5;
                    let base = (x / 3 + y / 5) as u8;
                    [base.wrapping_add(s as u8 >> 1), (s >> 8) as u8, base]
                } else if x >= 300 && y % 12 < 3 && x % 7 < 5 {
                    // text-ish: two tones only
                    [40, 40, 40]
                } else {
                    [255, 255, 255]
                };
                v[i..i + 3].copy_from_slice(&px);
            }
        }
        v
    }

    #[test]
    fn finds_thumbnails_and_skips_text() {
        let (w, h) = (480, 270);
        let photos = [
            Rect {
                x: 16,
                y: 16,
                w: 96,
                h: 96,
            },
            Rect {
                x: 160,
                y: 16,
                w: 96,
                h: 96,
            },
            Rect {
                x: 16,
                y: 150,
                w: 200,
                h: 100,
            },
        ];
        let buf = page(w, h, &photos);
        let img = ImageView {
            width: w,
            height: h,
            stride: w * 4,
            format: PixelFormat::Bgra8,
            data: &buf,
        };
        let b = find(&img, Rect { x: 0, y: 0, w, h }, &BlockConfig::default());
        assert_eq!(b.len(), 3, "{b:?}");
        for p in photos {
            assert!(
                b.iter().any(|r| super::super::plan::iou(*r, p) > 0.8),
                "{p:?} not in {b:?}"
            );
        }
    }

    #[test]
    fn flat_page_has_no_boxes() {
        let (w, h) = (320, 200);
        let buf = page(w, h, &[]);
        let img = ImageView {
            width: w,
            height: h,
            stride: w * 4,
            format: PixelFormat::Bgra8,
            data: &buf,
        };
        assert!(find(&img, Rect { x: 0, y: 0, w, h }, &BlockConfig::default()).is_empty());
    }
}
