//! Synthetic screens: put an eval image on a 1920×1080 "screen" the way it
//! would appear in real use, then downscale it 2× like the DXGI mip readback
//! (960×540 BGRA), so the classifier sees exactly what the agent would.
//!
//! Placements:
//! - `full`: fitted to the screen on black (full-screen viewer / video).
//! - `window`: fitted into a 960×720 area of a light web-page-like window.
//! - `thumb`: fitted into one 300×300 cell of a feed grid of flat tiles.
//!
//! Items that already are screenshots (≥ 1280 px wide and 16:9-ish) are only
//! shown `full` (scaled to the screen), since that is what they are.

use image::{RgbImage, imageops::FilterType};

pub const SCREEN_W: u32 = 1920;
pub const SCREEN_H: u32 = 1080;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Placement {
    Full,
    Window,
    Thumb,
}

impl Placement {
    pub const ALL: [Self; 3] = [Self::Full, Self::Window, Self::Thumb];

    pub fn name(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Window => "window",
            Self::Thumb => "thumb",
        }
    }

    /// Box (x, y, w, h) the image is fitted into.
    fn slot(self) -> (u32, u32, u32, u32) {
        match self {
            Self::Full => (0, 0, SCREEN_W, SCREEN_H),
            Self::Window => (380, 220, 960, 720),
            // Cell (2, 1) of a 5×3 grid with 40 px gaps, starting at (130, 110).
            Self::Thumb => (130 + 2 * 340, 110 + 340, 300, 300),
        }
    }
}

pub fn is_screenshot(w: u32, h: u32) -> bool {
    w >= 1280 && (w as f32 / h as f32 - 16.0 / 9.0).abs() < 0.25
}

pub fn placements_for(w: u32, h: u32, video: bool) -> Vec<Placement> {
    if is_screenshot(w, h) {
        vec![Placement::Full]
    } else if video {
        vec![Placement::Full, Placement::Window]
    } else {
        Placement::ALL.to_vec()
    }
}

fn fill(img: &mut RgbImage, x: u32, y: u32, w: u32, h: u32, c: [u8; 3]) {
    for yy in y..(y + h).min(img.height()) {
        for xx in x..(x + w).min(img.width()) {
            img.put_pixel(xx, yy, image::Rgb(c));
        }
    }
}

/// The screen without the item.
pub fn background(p: Placement) -> RgbImage {
    let mut s = RgbImage::new(SCREEN_W, SCREEN_H);
    match p {
        Placement::Full => {}
        Placement::Window => {
            fill(&mut s, 0, 0, SCREEN_W, SCREEN_H, [32, 38, 46]); // desktop
            fill(&mut s, 300, 100, 1120, 920, [250, 250, 250]); // window
            fill(&mut s, 300, 100, 1120, 44, [222, 225, 230]); // tab bar
            fill(&mut s, 300, 144, 1120, 36, [240, 241, 243]); // address bar
            for i in 0..6 {
                // A sidebar of text lines next to the image area.
                fill(&mut s, 1352, 230 + i * 40, 48, 10, [180, 180, 185]);
            }
        }
        Placement::Thumb => {
            fill(&mut s, 0, 0, SCREEN_W, SCREEN_H, [255, 255, 255]);
            fill(&mut s, 0, 0, SCREEN_W, 70, [245, 245, 245]);
            let tones = [
                [233, 196, 106],
                [42, 157, 143],
                [38, 70, 83],
                [244, 162, 97],
                [231, 111, 81],
                [138, 177, 125],
                [120, 120, 200],
            ];
            for row in 0..3u32 {
                for col in 0..5u32 {
                    let (x, y) = (130 + col * 340, 110 + row * 340);
                    let c = tones[((row * 5 + col) % 7) as usize];
                    fill(&mut s, x, y, 300, 300, c);
                    // Caption bars.
                    fill(&mut s, x, y + 306, 220, 8, [60, 60, 60]);
                    fill(&mut s, x, y + 320, 160, 6, [150, 150, 150]);
                }
            }
        }
    }
    s
}

/// `item` fitted into the placement's slot on top of `bg`.
pub fn compose(bg: &RgbImage, item: &RgbImage, p: Placement) -> RgbImage {
    let (sx, sy, sw, sh) = if is_screenshot(item.width(), item.height()) {
        (0, 0, SCREEN_W, SCREEN_H)
    } else {
        p.slot()
    };
    let k = (sw as f32 / item.width() as f32).min(sh as f32 / item.height() as f32);
    let w = ((item.width() as f32 * k).round() as u32).clamp(1, sw);
    let h = ((item.height() as f32 * k).round() as u32).clamp(1, sh);
    let fitted = image::imageops::resize(item, w, h, FilterType::Triangle);
    let mut s = bg.clone();
    let (x, y) = (sx + (sw - w) / 2, sy + (sh - h) / 2);
    image::imageops::replace(&mut s, &fitted, x as i64, y as i64);
    s
}

/// 2× box downscale to BGRA (what the DXGI mip-1 readback gives).
pub fn to_thumb(s: &RgbImage) -> (Vec<u8>, u32, u32) {
    let (w, h) = (s.width() / 2, s.height() / 2);
    let mut out = vec![0u8; (w * h * 4) as usize];
    let raw = s.as_raw();
    let sw = s.width() as usize;
    for y in 0..h as usize {
        for x in 0..w as usize {
            let mut acc = [0u32; 3];
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let i = ((2 * y + dy) * sw + 2 * x + dx) * 3;
                for c in 0..3 {
                    acc[c] += raw[i + c] as u32;
                }
            }
            let o = (y * w as usize + x) * 4;
            out[o] = (acc[2] / 4) as u8;
            out[o + 1] = (acc[1] / 4) as u8;
            out[o + 2] = (acc[0] / 4) as u8;
            out[o + 3] = 255;
        }
    }
    (out, w, h)
}
