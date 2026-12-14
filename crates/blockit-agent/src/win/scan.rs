//! Screen scanning: DXGI capture → change gate. S5 hangs the image
//! classifier (and S6 OCR) off [`blockit_capture::Scanner::poll`]'s callback;
//! for now there are two headless tools:
//!
//! - `--capture-bench [SECS] [--interval MS] [--max-width PX]`: runs the
//!   capture + gate loop exactly as the scanner will and prints timings, gate
//!   pass rates, CPU and RAM. Shows nothing on screen.
//! - `--capture-check`: shows a small overlay box for ~2 s and checks that
//!   DXGI duplication can't see it (and, as a control, that it can see one
//!   that isn't excluded). This one does put something on screen.

use super::overlay::{BLUR_FILL, WinOverlay};
use super::usage::Usage;
use blockit_capture::win::{DxgiCapture, DxgiOptions};
use blockit_capture::{GateConfig, Scanner};
use blockit_core::platform::{
    Cover, Frame, Overlay, PixelFormat, PlatformError, PlatformResult, Rect, ScreenCapture,
};
use std::time::{Duration, Instant};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};

fn scanner(max_width: u32) -> PlatformResult<Scanner<DxgiCapture>> {
    Scanner::new(
        DxgiCapture::new(DxgiOptions { max_width })?,
        GateConfig::default(),
    )
}

#[derive(Debug, Default)]
struct Timing {
    n: u64,
    total: Duration,
    max: Duration,
}

impl Timing {
    fn add(&mut self, d: Duration) {
        self.n += 1;
        self.total += d;
        self.max = self.max.max(d);
    }
    fn avg_ms(&self) -> f64 {
        if self.n == 0 {
            0.0
        } else {
            self.total.as_secs_f64() * 1000.0 / self.n as f64
        }
    }
    fn max_ms(&self) -> f64 {
        self.max.as_secs_f64() * 1000.0
    }
}

pub fn bench(secs: u64, interval: Duration, max_width: u32) {
    let mut usage = Usage::new();
    let mut s = match scanner(max_width) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("blockit-agent: capture unavailable: {e}");
            std::process::exit(1);
        }
    };
    for m in s.monitors() {
        println!(
            "monitor {:?} {}x{} at ({}, {}){}",
            m.id,
            m.bounds.w,
            m.bounds.h,
            m.bounds.x,
            m.bounds.y,
            if m.primary { " primary" } else { "" }
        );
    }
    let start = Instant::now();
    let end = start + Duration::from_secs(secs);
    let mut next_report = start + Duration::from_secs(10);
    let (mut polls, mut frames, mut changed, mut pixel) = (0u64, 0u64, 0u64, 0u64);
    let mut idle = Timing::default();
    let mut busy = Timing::default();
    let mut changed_frac = 0.0f64;
    let mut image_regions = 0u64;
    let mut dirty_frac = 0.0f64;
    let mut thumb = (0, 0);
    let mut errors = 0u32;
    let mut whole = Usage::new();
    while Instant::now() < end {
        let t0 = Instant::now();
        let r = s.poll(Duration::ZERO, |f: &Frame<'_>, out| {
            thumb = (f.image.width, f.image.height);
            changed_frac += out.changed_fraction() as f64;
            let area: u64 = f.dirty.iter().map(|r| r.area()).sum();
            dirty_frac += (area as f64 / f.bounds.area().max(1) as f64).min(1.0);
            image_regions += out.image_regions().count() as u64;
        });
        let dt = t0.elapsed();
        polls += 1;
        match r {
            Ok(p) => {
                frames += p.frames as u64;
                changed += p.changed as u64;
                pixel += p.pixel_passes as u64;
                if p.frames > 0 {
                    busy.add(dt);
                } else {
                    idle.add(dt);
                }
            }
            Err(e) => {
                errors += 1;
                eprintln!("capture: {e}");
                std::thread::sleep(Duration::from_secs(1));
                if matches!(e, PlatformError::Lost(_) | PlatformError::AccessDenied(_))
                    && let Ok(n) = scanner(max_width)
                {
                    s = n;
                }
            }
        }
        if Instant::now() >= next_report {
            next_report += Duration::from_secs(10);
            let u = usage.sample();
            println!(
                "[{:>4}s] polls {polls} frames {frames} changed {changed} pixel-pass {pixel} | \
                 cpu {:.3}% ws {:.1} MB private {:.1} MB",
                start.elapsed().as_secs(),
                u.cpu_percent,
                u.rss_mb,
                u.private_mb
            );
        }
        let spent = t0.elapsed();
        if spent < interval {
            std::thread::sleep(interval - spent);
        }
    }
    let wall = start.elapsed().as_secs_f64();
    let u = whole.sample();
    println!(
        "--- {wall:.0} s, interval {} ms, thumbnail {}x{}",
        interval.as_millis(),
        thumb.0,
        thumb.1
    );
    println!(
        "polls {polls}; frames {frames} ({:.1}/s); changed {changed}; pixel-pass {pixel} ({:.0}% of frames); errors {errors}",
        frames as f64 / wall,
        if frames > 0 {
            pixel as f64 * 100.0 / frames as f64
        } else {
            0.0
        }
    );
    println!(
        "per changed frame: gate area {:.1}%, DXGI dirty area {:.1}%; image regions {image_regions}",
        if changed > 0 {
            changed_frac * 100.0 / changed as f64
        } else {
            0.0
        },
        if changed > 0 {
            dirty_frac * 100.0 / changed as f64
        } else {
            0.0
        }
    );
    println!(
        "poll with frame: avg {:.2} ms max {:.2} ms (n {}); empty poll: avg {:.3} ms max {:.2} ms",
        busy.avg_ms(),
        busy.max_ms(),
        busy.n,
        idle.avg_ms(),
        idle.max_ms()
    );
    println!(
        "whole run cpu {:.3}% (of all cores); ws {:.1} MB; private {:.1} MB",
        u.cpu_percent, u.rss_mb, u.private_mb
    );
}

fn pump(for_: Duration) {
    let end = Instant::now() + for_;
    let mut msg = MSG::default();
    while Instant::now() < end {
        // SAFETY: standard message pump on the thread that owns the windows.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

/// Share of pixels inside `area` (screen coords) that have the blur fill.
fn tint_share(cap: &mut DxgiCapture, area: Rect) -> PlatformResult<f64> {
    let monitors = cap.monitors()?;
    let m = monitors
        .iter()
        .find(|m| m.primary)
        .or(monitors.first())
        .ok_or_else(|| PlatformError::Other("no monitor".into()))?
        .clone();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let Some(f) = cap.next_frame(m.id, Duration::from_millis(500))? else {
            continue;
        };
        if f.image.format != PixelFormat::Bgra8 {
            break;
        }
        let map = blockit_capture::gate::Mapping {
            origin_x: f.bounds.x,
            origin_y: f.bounds.y,
            scale: f.scale,
        };
        let t = map.to_thumb(area, f.image.width, f.image.height);
        // Stay 2 px inside: mip filtering blends the edges.
        let (r, g, b) = (
            (BLUR_FILL >> 16) as i32,
            ((BLUR_FILL >> 8) & 0xff) as i32,
            (BLUR_FILL & 0xff) as i32,
        );
        let (mut hit, mut n) = (0u64, 0u64);
        for y in t.y as u32 + 2..(t.y as u32 + t.h).saturating_sub(2) {
            for x in t.x as u32 + 2..(t.x as u32 + t.w).saturating_sub(2) {
                let i = (y * f.image.stride + x * 4) as usize;
                let p = &f.image.data[i..i + 4];
                n += 1;
                let close = (p[0] as i32 - b).abs() <= 3
                    && (p[1] as i32 - g).abs() <= 3
                    && (p[2] as i32 - r).abs() <= 3;
                hit += close as u64;
            }
        }
        return Ok(if n == 0 { 0.0 } else { hit as f64 / n as f64 });
    }
    Err(PlatformError::Other("no frame".into()))
}

/// Returns true if the overlay is invisible to DXGI duplication.
pub fn capture_check() -> bool {
    let mut ov = match WinOverlay::new(false) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("blockit-agent: overlay: {e}");
            return false;
        }
    };
    let area = Rect {
        x: 64,
        y: 64,
        w: 256,
        h: 160,
    };
    let mut shares = [0.0; 2];
    for (i, exclude) in [false, true].into_iter().enumerate() {
        ov.set_exclude_from_capture(exclude);
        if let Err(e) = ov.show(&[Cover::Blur(area)]) {
            eprintln!("overlay: {e}");
            return false;
        }
        pump(Duration::from_millis(700));
        // A fresh duplication: its first frame is the whole desktop now.
        let share =
            DxgiCapture::new(DxgiOptions::default()).and_then(|mut c| tint_share(&mut c, area));
        let _ = ov.clear();
        pump(Duration::from_millis(100));
        match share {
            Ok(s) => shares[i] = s,
            Err(e) => {
                eprintln!("capture: {e}");
                return false;
            }
        }
    }
    println!(
        "overlay pixels seen by DXGI: not excluded {:.0}% (control, should be ~100%), excluded {:.0}% (should be ~0%)",
        shares[0] * 100.0,
        shares[1] * 100.0
    );
    let ok = shares[0] > 0.9 && shares[1] < 0.05;
    println!("{}", if ok { "PASS" } else { "FAIL" });
    ok
}
