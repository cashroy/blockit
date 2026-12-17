//! blockit-agent: runs in each user session with no window. Watches the
//! foreground context (process, title, browser URL, UI Automation text) and
//! decides what to block, then covers it (overlay, S3). Unless turned off
//! (`performance.pixel_scan`, `--no-pixels`) it also scans the screen (DXGI capture → change gate → image classifier →
//! detector, S4/S5). Since S8 the service (`blockit-service`) starts it in
//! each user session and talks to it over the named pipe (`win::ipc`):
//! config comes from the service, blocks / recall samples / usage go to it,
//! and the agent restarts a stopped service. Verdicts are still logged to
//! stderr for development; when the service started us (`--managed`) that
//! goes to `%LOCALAPPDATA%\blockit\agent.log` (`agent.verbose` there = verbose).
//!
//! Usage:
//!   blockit-agent [--managed] [--verbose] [--no-pixels | --pixels]
//!                 [--gpu] [--fp32] [--eager-detector]
//!                                               watch, cover and report to
//!                                               the service (config from it;
//!                                               defaults until it answers);
//!                                               --managed = the service
//!                                               started us (it restarts us
//!                                               when a config change needs a
//!                                               new process); pixel scanning
//!                                               is on by default (provisional
//!                                               gate, see models/MODELS.md);
//!                                               --eager-detector loads the
//!                                               detector at start (peak RAM)
//!   blockit-agent --config FILE [...]           same, standalone: config from
//!                                               FILE, no service link
//!   blockit-agent --probe [SECS]                wait SECS (default 3), then
//!                                               print one context reading
//!                                               (+ word blur counts, S16b)
//!   blockit-agent --demo [SECS] [--show-in-capture] [--verses]
//!                                               after 2 s, cover the window in
//!                                               front + a blur box for SECS
//!                                               (default 20); the flag lets
//!                                               screenshots see the overlay
//!   blockit-agent --settings-png [DIR]          macOS: draw the settings window and
//!                                               the Accessibility panel offscreen
//!                                               into PNGs (never the screen)
//!   blockit-agent --settings-check              macOS: run the settings requests
//!                                               against `blockit-service --console`
//!   blockit-agent --settings-hold [SECS]        macOS: open the window off screen
//!                                               between waits (memory check)
//!   blockit-agent --capture-bench [SECS] [--interval MS] [--max-width PX]
//!                                               run DXGI capture + change gate
//!                                               for SECS (default 60), print
//!                                               timings, CPU, RAM (headless)
//!   blockit-agent --ocr-file IMG [--scale F]    OCR an image (resized by F
//!                                               first) and print its text
//!   blockit-agent --ocr-bench [SECS] [--max-width PX]
//!                                               capture + gate + OCR of
//!                                               changed regions; prints
//!                                               counts, timings, CPU, RAM
//!   blockit-agent --capture-check               flash a small overlay box and
//!                                               check DXGI can't see it
//!
//! On macOS (S18) only the dev modes run: --capture-bench, --capture-check
//! (ScreenCaptureKit), --ocr-file / --ocr-bench (Vision's fast recogniser,
//! the default for the budget; --accurate = the accurate one) and --demo (AppKit overlay).
//! S19: with no dev flag it runs the agent ([`mac::watcher`]); `--managed`
//! when launchd starts it, `--config FILE` standalone, `--version`. Pixel
//! scanning ([`mac::pixels`]) takes the same flags as on Windows
//! (`--no-pixels`, `--pixels`, `--fp32`, `--eager-detector`, `--no-ocr`;
//! no `--gpu`: CPU only on the Mac for now).

// The mac build has only the dev modes so far (S19 wires the agent loop).
#![cfg_attr(target_os = "macos", allow(dead_code))]

mod agent;
mod game;
mod images;
#[cfg(target_os = "macos")]
mod mac;
mod recall;
#[cfg(windows)]
mod win;
mod words;

use agent::Transition;
use blockit_core::config::Config;
use blockit_core::platform::OverlayEvent;

/// Log a verdict change. Never logs window titles, URLs or screen text.
pub(crate) fn log_transition(t: &Transition) {
    let ms = now_ms();
    match t {
        Transition::Blocked { hit, app, .. } => eprintln!(
            "[{ms}] BLOCK {:?} via {:?} (score {:.1}) in {app}",
            hit.category, hit.source, hit.score
        ),
        Transition::Cleared { .. } => eprintln!("[{ms}] clear"),
    }
}

fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

/// Log an overlay event (a card button was pressed, a covered window closed).
pub(crate) fn log_event(e: &OverlayEvent) {
    let ms = now_ms();
    match e {
        OverlayEvent::Closed(_) => eprintln!("[{ms}] closed (tab or window)"),
        OverlayEvent::Wrong(_) => eprintln!("[{ms}] \"This is wrong\" pressed on a card"),
        OverlayEvent::Struggling(_) => eprintln!("[{ms}] \"I'm struggling\" pressed on a card"),
        OverlayEvent::WindowGone(_) => eprintln!("[{ms}] covered window closed"),
    }
}

fn load_config(path: Option<&str>) -> Config {
    let Some(path) = path else {
        return Config::default();
    };
    match std::fs::read_to_string(path)
        .map_err(|e| e.to_string())
        .and_then(|s| Config::from_json(&s).map_err(|e| e.to_string()))
    {
        Ok(c) => c,
        Err(e) => {
            // Fail closed: a broken config must not switch protection off.
            eprintln!("blockit-agent: config {path}: {e}; using defaults");
            Config::default()
        }
    }
}

#[cfg(windows)]
fn main() {
    use blockit_core::platform::ContextSource;
    use blockit_detect::{ContextChecker, Policy};
    use std::time::Instant;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |f: &str| args.iter().position(|a| a == f);
    let verbose_file = flag("--managed").is_some() && win::log_to_file();
    let verbose = verbose_file || flag("--verbose").is_some();
    // Physical pixels everywhere (window bounds, overlay placement, card DPI).
    win::dpi_aware();

    if let Some(i) = flag("--capture-bench") {
        let num = |f: &str, d: u64| {
            flag(f)
                .and_then(|i| args.get(i + 1))
                .and_then(|s| s.parse().ok())
                .unwrap_or(d)
        };
        let secs: u64 = args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(60);
        win::scan::bench(
            secs,
            std::time::Duration::from_millis(num("--interval", 500)),
            num("--max-width", 1024) as u32,
        );
        return;
    }
    if let Some(i) = flag("--ocr-file") {
        let Some(path) = args.get(i + 1) else {
            eprintln!("usage: blockit-agent --ocr-file IMG [--scale F]");
            std::process::exit(2);
        };
        let scale = flag("--scale")
            .and_then(|i| args.get(i + 1))
            .and_then(|s| s.parse().ok())
            .unwrap_or(1.0);
        win::ocr::ocr_file(path, scale);
        return;
    }
    if let Some(i) = flag("--ocr-bench") {
        let secs: u64 = args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(60);
        let w = flag("--max-width")
            .and_then(|i| args.get(i + 1))
            .and_then(|s| s.parse().ok())
            .unwrap_or(1920);
        win::ocr::bench(secs, w);
        return;
    }
    if flag("--capture-check").is_some() {
        std::process::exit(if win::scan::capture_check() { 0 } else { 1 });
    }

    if let Some(i) = flag("--demo") {
        use blockit_core::platform::{Cover, Rect, WindowId};
        let secs: u32 = args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(20);
        let exclude = flag("--show-in-capture").is_none();
        let mut overlay = match win::overlay::WinOverlay::new(exclude) {
            Ok(o) => o,
            Err(e) => {
                eprintln!("blockit-agent: overlay: {e}");
                std::process::exit(1);
            }
        };
        std::thread::sleep(std::time::Duration::from_secs(2));
        let covers = [
            Cover::BlockCard {
                window: WindowId(win::foreground_window()),
                browser: true,
                text: {
                    let mut t = agent::card_text(blockit_core::event::Category::AdultDomain, true);
                    // S15: a quote like a real card (`--verses` for a verse).
                    let content = blockit_core::config::Content {
                        verses: flag("--verses").is_some(),
                        ..Default::default()
                    };
                    let mut p = blockit_core::quotes::Picker::new();
                    t.quote = (0..40)
                        .filter_map(|i| p.pick(&content, blockit_core::quotes::seed() ^ i))
                        .find(|q| !content.verses || q.attribution.contains(':'));
                    t
                },
            },
            Cover::Blur(Rect {
                x: 40,
                y: 40,
                w: 320,
                h: 200,
            }),
        ];
        win::watcher::demo(&mut overlay, &covers, secs);
        return;
    }
    let config_file = flag("--config")
        .and_then(|i| args.get(i + 1))
        .map(String::as_str);
    let config = load_config(config_file);

    let mut ctx = match win::context::WinContext::new() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("blockit-agent: UI Automation unavailable: {e}");
            std::process::exit(1);
        }
    };
    let checker = ContextChecker::builtin();

    if let Some(i) = flag("--probe") {
        let secs: u64 = args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(3);
        std::thread::sleep(std::time::Duration::from_secs(secs));
        let t0 = Instant::now();
        let fg = ctx.foreground().ok().flatten().unwrap_or_default();
        let t_fg = t0.elapsed();
        let t1 = Instant::now();
        let text = ctx.visible_text(agent::MAX_TEXT_CHARS).unwrap_or_default();
        let t_text = t1.elapsed();
        let (day, minute) = win::usage::local_clock();
        let p = Policy {
            strictness: config.effective_strictness(day, minute),
            allowlist: &config.allowlist,
        };
        let score = checker.terms.score(&text);
        println!("exe        {}", fg.exe);
        println!("title      {}", fg.title);
        println!("url        {:?}", fg.url);
        println!("bounds     {:?} fullscreen {}", fg.bounds, fg.fullscreen);
        println!(
            "foreground {:.1} ms (incl. URL)",
            t_fg.as_secs_f64() * 1000.0
        );
        println!(
            "text       {} chars, {} tokens in {:.1} ms; explicit {:.1} suggestive {:.1}",
            text.chars().count(),
            score.tokens,
            t_text.as_secs_f64() * 1000.0,
            score.explicit_score(),
            score.suggestive_score()
        );
        println!("strictness {:?}", p.strictness);
        println!("context    {:?}", checker.check_foreground(&fg, p));
        println!("text check {:?}", checker.check_text(&fg, &text, p));
        // S16b: what word blur would do (counts only: no words printed).
        println!(
            "blur words {} in the UIA text ({} distinct)",
            checker.blur.count(&text),
            checker.blur.words_in(&text, 64).len()
        );
        let t2 = Instant::now();
        let mut decision = None;
        let mut pick = |t: &str| {
            let d = blockit_detect::blur::decide(&checker.terms, &checker.blur, t, p.strictness);
            decision = Some(d);
            checker.blur.words_in(t, 16)
        };
        let located = ctx.visible_words(fg.window, &mut pick, crate::words::MAX_BOXES);
        println!(
            "located    {:?} boxes in {:.1} ms (visible-range decision {:?})",
            located.as_ref().map(|o| o.as_ref().map(Vec::len)),
            t2.elapsed().as_secs_f64() * 1000.0,
            decision
        );
        if let Ok(Some(rs)) = &located {
            println!("boxes      {rs:?}");
        }
        return;
    }

    // Config from the service unless a file was given (standalone).
    let managed = flag("--managed").is_some();
    let (config, link) = if config_file.is_some() {
        (config, None)
    } else {
        // The link thread posts to this thread: give it a message queue now.
        win::ensure_message_queue();
        // SAFETY: no arguments.
        let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let link = win::ipc::Link::start(tid);
        let wait = std::time::Duration::from_secs(if managed { 10 } else { 3 });
        let c = link.wait_config(wait).unwrap_or_else(|| {
            eprintln!("blockit-agent: no config from the service yet; using defaults");
            config
        });
        (c, Some(link))
    };
    eprintln!(
        "blockit-agent {} watching (strictness {:?}, {})",
        blockit_core::VERSION,
        config.strictness,
        if link.is_none() {
            "standalone"
        } else if managed {
            "started by the service"
        } else {
            "service link"
        }
    );
    let mut overlay = match win::overlay::WinOverlay::new(true) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("blockit-agent: overlay unavailable: {e}");
            std::process::exit(1);
        }
    };
    let mut agent = agent::Agent::new(ctx, checker, config, win::usage::local_clock);
    // Pixel scanning is on by default (provisional gate, models/MODELS.md);
    // `performance.pixel_scan: false` or `--no-pixels` turns it off,
    // `--pixels` forces it on for testing.
    let pixels_on = flag("--pixels").is_some()
        || (agent.config().performance.pixel_scan && flag("--no-pixels").is_none());
    let px = if pixels_on {
        // SAFETY: no arguments.
        let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let opts = win::pixels::Options {
            gpu: flag("--gpu").is_some() || agent.config().performance.use_gpu,
            int8: flag("--fp32").is_none(),
            eager_detector: flag("--eager-detector").is_some(),
            ocr: agent.config().performance.ocr && flag("--no-ocr").is_none(),
        };
        match win::pixels::start(tid, opts, agent.strictness()) {
            Ok(p) => Some(p),
            Err(e) => {
                // Context checks still protect; say why pixels are off.
                eprintln!("blockit-agent: pixel scan off: {e}");
                None
            }
        }
    } else {
        None
    };
    if let Some(p) = &px {
        p.shared
            .verbose
            .store(verbose, std::sync::atomic::Ordering::Relaxed);
    }
    let svc = win::watcher::Service {
        link: link.as_ref(),
        managed,
    };
    agent.set_words_on(px.is_some());
    win::watcher::run(&mut agent, &mut overlay, px.as_ref(), svc, verbose);
}

/// S18: macOS dev modes (capture, OCR, overlay). The full agent loop
/// (context source, scan thread, service link) is S19.
#[cfg(target_os = "macos")]
fn main() {
    use std::time::Duration;
    mac::space_efficient_malloc();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |f: &str| args.iter().position(|a| a == f);
    let num = |f: &str, d: f64| {
        flag(f)
            .and_then(|i| args.get(i + 1))
            .and_then(|s| s.parse().ok())
            .unwrap_or(d)
    };
    let after = |i: usize, d: u64| args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(d);
    // Fast is the default: Accurate measured 188 MB RSS / ~650 ms a page on
    // the CI Mac vs 52 MB / ~32 ms (budget < 60 MB).
    let fast = flag("--accurate").is_none();

    if let Some(i) = flag("--capture-bench") {
        mac::tools::capture_bench(
            after(i, 60),
            Duration::from_millis(num("--interval", 500.0) as u64),
            num("--max-width", 1024.0) as u32,
        );
        return;
    }
    if let Some(i) = flag("--ocr-file") {
        let Some(path) = args.get(i + 1) else {
            eprintln!("usage: blockit-agent --ocr-file IMG [--scale F] [--accurate]");
            std::process::exit(2);
        };
        mac::ocr::ocr_file(path, num("--scale", 1.0) as f32, fast);
        return;
    }
    if let Some(i) = flag("--ocr-bench") {
        mac::ocr::bench(after(i, 60), num("--max-width", 1920.0) as u32, fast);
        return;
    }
    if flag("--capture-check").is_some() {
        std::process::exit(if mac::tools::capture_check() { 0 } else { 1 });
    }
    if let Some(i) = flag("--demo") {
        let mut t = agent::card_text(blockit_core::event::Category::AdultDomain, true);
        let content = blockit_core::config::Content {
            verses: flag("--verses").is_some(),
            ..Default::default()
        };
        let mut p = blockit_core::quotes::Picker::new();
        t.quote = (0..40)
            .filter_map(|i| p.pick(&content, blockit_core::quotes::seed() ^ i))
            .find(|q| !content.verses || q.attribution.contains(':'));
        mac::tools::demo(flag("--show-in-capture").is_none(), after(i, 20) as u32, t);
        return;
    }
    if let Some(i) = flag("--settings-hold") {
        mac::settings::hold(after(i, 8));
        return;
    }
    if flag("--settings-check").is_some() {
        std::process::exit(if mac::settings::self_check() { 0 } else { 1 });
    }
    if let Some(i) = flag("--settings-png") {
        // Our own windows drawn offscreen into PNGs (never the screen).
        let dir = args.get(i + 1).map_or("settings-png", String::as_str);
        if let Err(e) = mac::settings::render_png(std::path::Path::new(dir)) {
            eprintln!("blockit-agent: {e}");
            std::process::exit(1);
        }
        return;
    }
    if flag("--version").is_some() {
        println!("blockit-agent {}", blockit_core::VERSION);
        return;
    }

    // S19: the real agent (title, URL and accessibility text; screen
    // scanning joins later). Config from the service unless a file is given.
    let verbose = flag("--verbose").is_some();
    let config_file = flag("--config")
        .and_then(|i| args.get(i + 1))
        .map(String::as_str);
    let config = load_config(config_file);
    let managed = flag("--managed").is_some();
    let (config, link) = if config_file.is_some() {
        (config, None)
    } else {
        let link = mac::link::Link::start();
        let wait = Duration::from_secs(if managed { 10 } else { 3 });
        let c = link.wait_config(wait).unwrap_or_else(|| {
            eprintln!("blockit-agent: no config from the service yet; using defaults");
            config
        });
        (c, Some(link))
    };
    if !mac::overlay::accessibility_trusted() {
        eprintln!(
            "blockit-agent: no Accessibility permission: titles and addresses can't be read (System Settings > Privacy & Security > Accessibility, called Device Control and Data Access on newer macOS)"
        );
    }
    eprintln!(
        "blockit-agent {} watching (strictness {:?}, {})",
        blockit_core::VERSION,
        config.strictness,
        if link.is_none() {
            "standalone"
        } else if managed {
            "started by launchd"
        } else {
            "service link"
        }
    );
    let mut overlay = match mac::overlay::MacOverlay::new(true) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("blockit-agent: overlay unavailable: {e}");
            std::process::exit(1);
        }
    };
    let ctx = mac::context::MacContext::new();
    let checker = blockit_detect::ContextChecker::builtin();
    let mut agent = agent::Agent::new(ctx, checker, config, mac::usage::local_clock);
    // Pixel scanning (classifier + Vision OCR), as on Windows:
    // `performance.pixel_scan: false` or `--no-pixels` turns it off,
    // `--pixels` forces it on for testing.
    let pixels_on = flag("--pixels").is_some()
        || (agent.config().performance.pixel_scan && flag("--no-pixels").is_none());
    let px = if pixels_on {
        let opts = mac::pixels::Options {
            int8: flag("--fp32").is_none(),
            eager_detector: flag("--eager-detector").is_some(),
            ocr: agent.config().performance.ocr && flag("--no-ocr").is_none(),
        };
        match mac::pixels::start(opts, agent.strictness()) {
            Ok(p) => {
                p.shared
                    .verbose
                    .store(verbose, std::sync::atomic::Ordering::Relaxed);
                Some(p)
            }
            Err(e) => {
                // Context checks still protect; say why pixels are off.
                eprintln!("blockit-agent: pixel scan off: {e}");
                None
            }
        }
    } else {
        None
    };
    let svc = mac::watcher::Service {
        link: link.as_ref(),
        managed,
    };
    agent.set_words_on(px.is_some());
    mac::watcher::run(&mut agent, &mut overlay, svc, px.as_ref(), verbose);
}

#[cfg(not(any(windows, target_os = "macos")))]
fn main() {
    let _ = load_config(None);
    eprintln!("blockit-agent: only Windows and macOS are supported");
    std::process::exit(1);
}
