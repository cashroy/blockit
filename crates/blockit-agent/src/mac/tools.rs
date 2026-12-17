//! macOS developer modes: `--capture-bench`, `--capture-check`, `--demo`.
//! They print counts, timings, CPU and RAM only: never screen content,
//! titles or text.

use super::overlay::MacOverlay;
use super::usage::Usage;
use blockit_capture::mac::{FullCrop, SckCapture, SckOptions, screen_access};
use blockit_capture::{GateConfig, Scanner};
use blockit_core::platform::{Cover, Frame, Overlay, Rect, WindowId};
use objc2::runtime::AnyObject;
use objc2_core_foundation::CFArray;
use objc2_core_graphics::{CGWindowListCopyWindowInfo, CGWindowListOption};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};
use std::time::{Duration, Instant};

fn need_access() {
    if !screen_access() {
        eprintln!(
            "blockit-agent: no Screen Recording permission (System Settings > Privacy & Security > Screen Recording)"
        );
        blockit_capture::mac::request_screen_access();
    }
}

/// `--capture-bench [SECS] [--interval MS] [--max-width PX]`: run
/// ScreenCaptureKit + the change gate as the scan thread does.
pub fn capture_bench(secs: u64, interval: Duration, max_width: u32) {
    need_access();
    let mut s = match SckCapture::new(SckOptions {
        max_width,
        ..Default::default()
    })
    .and_then(|c| Scanner::new(c, GateConfig::default()))
    {
        Ok(s) => s,
        Err(e) => {
            eprintln!("blockit-agent: capture unavailable: {e}");
            std::process::exit(1);
        }
    };
    for m in s.monitors() {
        println!(
            "monitor {:?} {}x{} pt at ({}, {}){}",
            m.id,
            m.bounds.w,
            m.bounds.h,
            m.bounds.x,
            m.bounds.y,
            if m.primary { " primary" } else { "" }
        );
    }
    let end = Instant::now() + Duration::from_secs(secs);
    let (mut polls, mut frames, mut changed, mut errors) = (0u64, 0u64, 0u64, 0u32);
    let (mut busy, mut busy_n, mut max) = (Duration::ZERO, 0u64, Duration::ZERO);
    let mut thumb = (0, 0);
    let mut changed_frac = 0.0f64;
    let mut whole = Usage::new();
    while Instant::now() < end {
        let t0 = Instant::now();
        let r = s.poll(Duration::ZERO, |f: &Frame<'_>, out| {
            thumb = (f.image.width, f.image.height);
            changed_frac += out.changed_fraction() as f64;
        });
        let dt = t0.elapsed();
        polls += 1;
        match r {
            Ok(p) => {
                frames += p.frames as u64;
                changed += p.changed as u64;
                if p.frames > 0 {
                    busy += dt;
                    busy_n += 1;
                    max = max.max(dt);
                }
            }
            Err(e) => {
                errors += 1;
                eprintln!("capture: {e}");
            }
        }
        if let Some(rest) = interval.checked_sub(t0.elapsed()) {
            std::thread::sleep(rest);
        }
    }
    let u = whole.sample();
    println!(
        "{polls} polls, {frames} frames ({}x{} thumb), {changed} changed (avg {:.1}% of cells), {errors} errors",
        thumb.0,
        thumb.1,
        changed_frac * 100.0 / changed.max(1) as f64
    );
    println!(
        "poll with a frame: avg {:.2} ms, max {:.2} ms",
        busy.as_secs_f64() * 1000.0 / busy_n.max(1) as f64,
        max.as_secs_f64() * 1000.0
    );
    println!(
        "cpu {:.2}% of all cores; rss {:.1} MB",
        u.cpu_percent, u.rss_mb
    );
}

/// Share of pixels in a BGRA crop that are the overlay tint (`#fff4f3`).
fn tint_share(c: &FullCrop) -> f64 {
    let px = c.data.as_chunks::<4>().0;
    let n = px.len().max(1);
    let hits = px
        .iter()
        .filter(|p| p[2] >= 0xf8 && p[1].abs_diff(0xf4) < 8 && p[0].abs_diff(0xf3) < 8)
        .count();
    hits as f64 / n as f64
}

fn pump(ov: &mut MacOverlay, d: Duration) {
    let end = Instant::now() + d;
    while Instant::now() < end {
        let _ = ov.refresh();
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `--capture-check`: show a tint box and read it back with
/// ScreenCaptureKit three ways: visible to capture (control, should be
/// ~100%), `sharingType = None` alone, and our app left out of the content
/// filter (what the scanner does). PASS = control seen and the filter hides
/// it. `sharingType` alone is reported: macOS 15+ may still capture it.
pub fn capture_check() -> bool {
    need_access();
    let area = Rect {
        x: 64,
        y: 64,
        w: 256,
        h: 160,
    };
    let mut cap = match SckCapture::new(SckOptions::default()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("blockit-agent: capture unavailable: {e}");
            return false;
        }
    };
    let mut shares = [0.0; 3];
    let variants = [(false, false), (true, false), (false, true)];
    for (i, (sharing_none, filter)) in variants.into_iter().enumerate() {
        let mut ov = match MacOverlay::new(sharing_none) {
            Ok(o) => o,
            Err(e) => {
                eprintln!("blockit-agent: overlay: {e}");
                return false;
            }
        };
        ov.use_check_tint();
        if let Err(e) = ov.show(&[Cover::Blur(area)]) {
            eprintln!("overlay: {e}");
            return false;
        }
        pump(&mut ov, Duration::from_millis(700));
        if let Err(e) = cap.exclude_own_windows(filter) {
            eprintln!("capture filter: {e}");
            return false;
        }
        let mut crop = FullCrop::default();
        match cap.read_full(area, 4096, 4096, &mut crop) {
            Ok(true) => shares[i] = tint_share(&crop),
            Ok(false) => {
                eprintln!("capture: test area is off screen");
                return false;
            }
            Err(e) => {
                eprintln!("capture: {e}");
                return false;
            }
        }
        let _ = ov.clear();
        drop(ov);
    }
    println!(
        "overlay pixels seen by ScreenCaptureKit: control {:.0}% (should be ~100%), sharingType none {:.0}%, filter {:.0}% (should be ~0%)",
        shares[0] * 100.0,
        shares[1] * 100.0,
        shares[2] * 100.0
    );
    let ok = shares[0] > 0.9 && shares[2] < 0.05;
    println!("{}", if ok { "PASS" } else { "FAIL" });
    ok
}

/// The frontmost app's top normal window (CGWindowID), if any.
fn front_window() -> Option<WindowId> {
    let pid = objc2_app_kit::NSWorkspace::sharedWorkspace()
        .frontmostApplication()?
        .processIdentifier();
    let arr = CGWindowListCopyWindowInfo(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        0,
    )?;
    // SAFETY: CFArray of CFDictionary, toll-free bridged.
    let arr: &NSArray<NSDictionary<NSString, AnyObject>> =
        unsafe { &*((&*arr) as *const CFArray).cast() };
    let num = |d: &NSDictionary<NSString, AnyObject>, k: &str| -> Option<i64> {
        d.objectForKey(&NSString::from_str(k))?
            .downcast::<NSNumber>()
            .ok()
            .map(|n| n.integerValue() as i64)
    };
    arr.iter().find_map(|d| {
        (num(&d, "kCGWindowOwnerPID")? == pid as i64 && num(&d, "kCGWindowLayer")? == 0)
            .then(|| num(&d, "kCGWindowNumber"))
            .flatten()
            .map(|n| WindowId(n as u64))
    })
}

/// `--demo [SECS] [--show-in-capture]`: after 2 s, cover the window in front
/// with a block card plus a blur box for SECS.
pub fn demo(exclude: bool, secs: u32, text: blockit_core::platform::CardText) {
    let mut ov = match MacOverlay::new(exclude) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("blockit-agent: overlay: {e}");
            std::process::exit(1);
        }
    };
    std::thread::sleep(Duration::from_secs(2));
    let Some(window) = front_window() else {
        eprintln!("blockit-agent: no window in front");
        std::process::exit(1);
    };
    let covers = [
        Cover::BlockCard {
            window,
            browser: true,
            text,
        },
        Cover::Blur(Rect {
            x: 40,
            y: 40,
            w: 320,
            h: 200,
        }),
    ];
    if let Err(e) = ov.show(&covers) {
        eprintln!("blockit-agent: overlay: {e}");
    }
    pump(&mut ov, Duration::from_millis(300));
    for line in ov.describe() {
        println!("{line}");
    }
    let end = Instant::now() + Duration::from_secs(secs as u64);
    let mut usage = Usage::new();
    let mut last = ov.describe();
    while Instant::now() < end {
        let _ = ov.refresh();
        for ev in ov.take_events() {
            crate::log_event(&ev);
        }
        let now = ov.describe();
        if now != last {
            for line in now
                .iter()
                .filter(|l| l.starts_with("card") && !l.starts_with("  "))
            {
                println!("{line}");
            }
            last = now;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let u = usage.sample();
    println!(
        "cpu {:.2}% of all cores; rss {:.1} MB",
        u.cpu_percent, u.rss_mb
    );
}
