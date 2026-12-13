//! Per-frame cost of the change gate on synthetic thumbnails, no screen
//! needed (CI runs it on Windows and macOS runners).
//!
//! `cargo run --release -p blockit-capture --example gate_bench [FRAMES]`
//!
//! Three cases at the default thumbnail size (960x540, ~1/2 of 1080p):
//! - `static`: nothing changed (the common case; dirty rects = none);
//! - `caret`: a small blinking area (dirty rect = that area);
//! - `scroll`: the whole frame moves (no dirty rects = look everywhere).
//!
//! At 2 fps the background budget (< 1% of one core) allows ~5 ms per frame
//! for capture + gate + whatever runs after it, so the gate should stay far
//! below that.

use blockit_capture::gate::{ChangeGate, GateConfig, Mapping};
use blockit_core::platform::{ImageView, PixelFormat, Rect};
use std::time::Instant;

const W: u32 = 960;
const H: u32 = 540;

fn view(data: &[u8]) -> ImageView<'_> {
    ImageView {
        width: W,
        height: H,
        stride: W * 4,
        format: PixelFormat::Bgra8,
        data,
    }
}

/// A busy page-like pattern, shifted down by `shift` rows.
fn page(shift: u32) -> Vec<u8> {
    let mut v = vec![0u8; (W * H * 4) as usize];
    for y in 0..H {
        let yy = y + shift;
        for x in 0..W {
            let i = ((y * W + x) * 4) as usize;
            let ink = !(yy / 9).is_multiple_of(3) && !(x / 7 + yy / 9).is_multiple_of(5);
            let c = if ink { 30 } else { 235 };
            v[i..i + 4].copy_from_slice(&[c, c, c, 255]);
        }
    }
    v
}

fn run(name: &str, frames: usize, mut next: impl FnMut(usize) -> (Vec<u8>, Option<Vec<Rect>>)) {
    let mut gate = ChangeGate::new(GateConfig::default());
    // Prime the gate with the first frame (not timed).
    let (f0, _) = next(0);
    gate.check_image(view(&f0), None, Mapping::IDENTITY);
    let inputs: Vec<_> = (1..=frames).map(&mut next).collect();
    let mut changed = 0usize;
    let t0 = Instant::now();
    let mut worst = 0f64;
    for (img, dirty) in &inputs {
        let t = Instant::now();
        let out = gate.check_image(view(img), dirty.as_deref(), Mapping::IDENTITY);
        worst = worst.max(t.elapsed().as_secs_f64() * 1e3);
        changed += usize::from(out.is_changed());
    }
    let avg = t0.elapsed().as_secs_f64() * 1e3 / frames as f64;
    println!(
        "{name:>6}: {avg:.3} ms/frame avg, {worst:.3} ms worst, {changed}/{frames} changed \
         -> {:.3}% of one core at 2 fps",
        avg * 2.0 / 10.0
    );
}

fn main() {
    let frames: usize = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(200);
    println!("change gate, {W}x{H} BGRA thumbnails, {frames} frames per case");
    let base = page(0);
    run("static", frames, |_| (base.clone(), Some(Vec::new())));
    let caret = Rect {
        x: 400,
        y: 200,
        w: 2,
        h: 18,
    };
    run("caret", frames, |i| {
        let mut f = base.clone();
        if i % 2 == 1 {
            for y in caret.y as u32..caret.y as u32 + caret.h {
                for x in caret.x as u32..caret.x as u32 + caret.w {
                    let p = ((y * W + x) * 4) as usize;
                    f[p..p + 3].copy_from_slice(&[0, 0, 0]);
                }
            }
        }
        (f, Some(vec![caret]))
    });
    let pages: Vec<Vec<u8>> = (0..8).map(|s| page(s * 6)).collect();
    run("scroll", frames, |i| (pages[i % pages.len()].clone(), None));
}
