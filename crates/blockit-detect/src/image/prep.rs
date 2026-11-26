//! Crop + resize a screen thumbnail into a model input (RGB, `f32` 0..1).
//!
//! Downscaling averages every source pixel under each output pixel (area
//! filter, integer sums), upscaling is bilinear. Both read only the crop, so
//! the cost is bounded by `crop area + output area`.

use blockit_core::platform::{ImageView, PixelFormat, Rect};

/// Tensor memory layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// `[1, H, W, 3]` (Keras / GantMan).
    Nhwc,
    /// `[1, 3, H, W]` (YOLO / NudeNet).
    Nchw,
}

/// How a non-square crop goes into a square input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    /// Squash to the input size (what GantMan was trained with).
    Stretch,
    /// Keep the aspect ratio; content top-left, black padding right/bottom
    /// (what NudeNet does).
    Letterbox,
}

/// Where the crop ended up inside the input, to map outputs back.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    pub crop: Rect,
    /// Source px per input px, per axis.
    pub sx: f32,
    pub sy: f32,
}

impl Placement {
    /// Input-space box (x, y, w, h) → source-image rect, clamped to the crop.
    pub fn to_source(&self, b: [f32; 4]) -> Rect {
        let c = self.crop;
        let x0 = (c.x as f32 + b[0] * self.sx).clamp(c.x as f32, (c.x + c.w as i32) as f32);
        let y0 = (c.y as f32 + b[1] * self.sy).clamp(c.y as f32, (c.y + c.h as i32) as f32);
        let x1 = (c.x as f32 + (b[0] + b[2]) * self.sx).clamp(x0, (c.x + c.w as i32) as f32);
        let y1 = (c.y as f32 + (b[1] + b[3]) * self.sy).clamp(y0, (c.y + c.h as i32) as f32);
        Rect {
            x: x0 as i32,
            y: y0 as i32,
            w: (x1 - x0).round() as u32,
            h: (y1 - y0).round() as u32,
        }
    }
}

/// Clamp `r` to the image; `None` if nothing is left.
pub fn clamp(img: &ImageView<'_>, r: Rect) -> Option<Rect> {
    let x0 = r.x.max(0) as u32;
    let y0 = r.y.max(0) as u32;
    let x1 = ((r.x as i64 + r.w as i64).max(0) as u64).min(img.width as u64) as u32;
    let y1 = ((r.y as i64 + r.h as i64).max(0) as u64).min(img.height as u64) as u32;
    (x1 > x0 && y1 > y0).then(|| Rect {
        x: x0 as i32,
        y: y0 as i32,
        w: x1 - x0,
        h: y1 - y0,
    })
}

#[inline]
fn rgb(img: &ImageView<'_>, x: u32, y: u32) -> [u32; 3] {
    let row = (y * img.stride) as usize;
    match img.format {
        PixelFormat::Bgra8 => {
            let i = row + x as usize * 4;
            let p = &img.data[i..i + 3];
            [p[2] as u32, p[1] as u32, p[0] as u32]
        }
        PixelFormat::Rgb8 => {
            let i = row + x as usize * 3;
            let p = &img.data[i..i + 3];
            [p[0] as u32, p[1] as u32, p[2] as u32]
        }
        PixelFormat::Gray8 => {
            let v = img.data[row + x as usize] as u32;
            [v, v, v]
        }
    }
}

/// Source span `[a, b)` per output index along one axis (area filter).
fn spans(start: u32, len: u32, out: u32) -> Vec<(u32, u32)> {
    (0..out)
        .map(|o| {
            let a = start + (o as u64 * len as u64 / out as u64) as u32;
            let b = start + ((o as u64 + 1) * len as u64 / out as u64) as u32;
            (a, b.max(a + 1))
        })
        .collect()
}

/// Resample `crop` of `img` into a `size`×`size` RGB tensor in `out`
/// (`3 * size * size` floats, 0..1). Returns `None` if the crop is empty.
pub fn sample(
    img: &ImageView<'_>,
    crop: Rect,
    size: u32,
    fit: Fit,
    layout: Layout,
    out: &mut [f32],
) -> Option<Placement> {
    let crop = clamp(img, crop)?;
    let n = (size * size) as usize;
    assert!(out.len() >= 3 * n, "tensor buffer too small");
    // Content size inside the input.
    let (cw, ch) = match fit {
        Fit::Stretch => (size, size),
        Fit::Letterbox => {
            let long = crop.w.max(crop.h) as f32;
            (
                ((crop.w as f32 / long * size as f32).round() as u32).clamp(1, size),
                ((crop.h as f32 / long * size as f32).round() as u32).clamp(1, size),
            )
        }
    };
    if fit == Fit::Letterbox {
        out[..3 * n].fill(0.0);
    }
    let sx = crop.w as f32 / cw as f32;
    let sy = crop.h as f32 / ch as f32;
    let put = |out: &mut [f32], x: u32, y: u32, c: [f32; 3]| {
        let p = (y * size + x) as usize;
        match layout {
            Layout::Nhwc => out[p * 3..p * 3 + 3].copy_from_slice(&c),
            Layout::Nchw => {
                out[p] = c[0];
                out[n + p] = c[1];
                out[2 * n + p] = c[2];
            }
        }
    };
    const INV: f32 = 1.0 / 255.0;
    if sx >= 1.0 && sy >= 1.0 {
        // Area average.
        let xs = spans(crop.x as u32, crop.w, cw);
        let ys = spans(crop.y as u32, crop.h, ch);
        for (oy, &(y0, y1)) in ys.iter().enumerate() {
            for (ox, &(x0, x1)) in xs.iter().enumerate() {
                let mut s = [0u32; 3];
                for y in y0..y1 {
                    for x in x0..x1 {
                        let p = rgb(img, x, y);
                        s[0] += p[0];
                        s[1] += p[1];
                        s[2] += p[2];
                    }
                }
                let k = INV / ((y1 - y0) * (x1 - x0)) as f32;
                put(
                    out,
                    ox as u32,
                    oy as u32,
                    [s[0] as f32 * k, s[1] as f32 * k, s[2] as f32 * k],
                );
            }
        }
    } else {
        // Bilinear (also covers mixed up/down; fine for crops this small).
        let max_x = (crop.x as u32 + crop.w - 1) as f32;
        let max_y = (crop.y as u32 + crop.h - 1) as f32;
        for oy in 0..ch {
            let fy = (crop.y as f32 + (oy as f32 + 0.5) * sy - 0.5).clamp(crop.y as f32, max_y);
            let y0 = fy.floor() as u32;
            let y1 = (y0 + 1).min(max_y as u32);
            let wy = fy - y0 as f32;
            for ox in 0..cw {
                let fx = (crop.x as f32 + (ox as f32 + 0.5) * sx - 0.5).clamp(crop.x as f32, max_x);
                let x0 = fx.floor() as u32;
                let x1 = (x0 + 1).min(max_x as u32);
                let wx = fx - x0 as f32;
                let (a, b, c, d) = (
                    rgb(img, x0, y0),
                    rgb(img, x1, y0),
                    rgb(img, x0, y1),
                    rgb(img, x1, y1),
                );
                let mut v = [0.0f32; 3];
                for i in 0..3 {
                    let top = a[i] as f32 * (1.0 - wx) + b[i] as f32 * wx;
                    let bot = c[i] as f32 * (1.0 - wx) + d[i] as f32 * wx;
                    v[i] = (top * (1.0 - wy) + bot * wy) * INV;
                }
                put(out, ox, oy, v);
            }
        }
    }
    Some(Placement { crop, sx, sy })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bgra(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
        let mut v = vec![0; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let [r, g, b] = f(x, y);
                let i = ((y * w + x) * 4) as usize;
                v[i..i + 4].copy_from_slice(&[b, g, r, 255]);
            }
        }
        v
    }

    fn view(data: &[u8], w: u32, h: u32) -> ImageView<'_> {
        ImageView {
            width: w,
            height: h,
            stride: w * 4,
            format: PixelFormat::Bgra8,
            data,
        }
    }

    #[test]
    fn area_downscale_averages_and_swaps_channels() {
        // Left half red, right half blue, 8×4 → 2×2.
        let d = bgra(8, 4, |x, _| if x < 4 { [255, 0, 0] } else { [0, 0, 255] });
        let img = view(&d, 8, 4);
        let mut out = vec![0.0; 12];
        let crop = Rect {
            x: 0,
            y: 0,
            w: 8,
            h: 4,
        };
        let p = sample(&img, crop, 2, Fit::Stretch, Layout::Nhwc, &mut out).unwrap();
        assert_eq!((p.sx, p.sy), (4.0, 2.0));
        assert_eq!(&out[0..3], &[1.0, 0.0, 0.0]);
        assert_eq!(&out[3..6], &[0.0, 0.0, 1.0]);
        // NCHW: red plane first.
        sample(&img, crop, 2, Fit::Stretch, Layout::Nchw, &mut out).unwrap();
        assert_eq!(&out[0..4], &[1.0, 0.0, 1.0, 0.0]);
        assert_eq!(&out[8..12], &[0.0, 1.0, 0.0, 1.0]);
    }

    #[test]
    fn letterbox_pads_and_maps_back() {
        let d = bgra(8, 4, |_, _| [255, 255, 255]);
        let img = view(&d, 8, 4);
        let mut out = vec![9.0; 3 * 16];
        let crop = Rect {
            x: 0,
            y: 0,
            w: 8,
            h: 4,
        };
        let p = sample(&img, crop, 4, Fit::Letterbox, Layout::Nchw, &mut out).unwrap();
        // Content is 4×2: rows 0-1 white, rows 2-3 black.
        assert_eq!(&out[0..8], &[1.0; 8]);
        assert_eq!(&out[8..16], &[0.0; 8]);
        assert_eq!(
            p.to_source([1.0, 0.0, 2.0, 1.0]),
            Rect {
                x: 2,
                y: 0,
                w: 4,
                h: 2
            }
        );
    }

    #[test]
    fn upscale_is_bilinear_and_crop_is_clamped() {
        let d = bgra(4, 4, |x, _| [(x * 85) as u8, 0, 0]);
        let img = view(&d, 4, 4);
        let mut out = vec![0.0; 3 * 64];
        // Crop hangs off the right edge: clamped to x 2..4.
        let p = sample(
            &img,
            Rect {
                x: 2,
                y: 0,
                w: 10,
                h: 4,
            },
            8,
            Fit::Stretch,
            Layout::Nhwc,
            &mut out,
        )
        .unwrap();
        assert_eq!(
            p.crop,
            Rect {
                x: 2,
                y: 0,
                w: 2,
                h: 4
            }
        );
        let first = out[0];
        let last = out[(7 * 3) as usize];
        assert!((first - 170.0 / 255.0).abs() < 1e-3, "{first}");
        assert!((last - 1.0).abs() < 1e-3, "{last}");
        assert!(
            sample(
                &img,
                Rect {
                    x: 9,
                    y: 9,
                    w: 2,
                    h: 2
                },
                8,
                Fit::Stretch,
                Layout::Nhwc,
                &mut out
            )
            .is_none()
        );
    }
}
