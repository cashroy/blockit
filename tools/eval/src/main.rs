//! blockit-eval: the accuracy + budget gate for pixel models.
//!
//! ```text
//! blockit-eval run     [--data DIR] [--models DIR] [--gpu] [--no-detector]
//!                      [--int8] [--low-memory] [--threads N] [--max-crops N]
//!                      [--classifier FILE] [--checker FILE] [--no-checker]
//!     Every item in DIR (default tools/eval/data) is shown on a synthetic
//!     screen (full / window / thumb), downscaled like the DXGI readback, put
//!     through the change gate, tiling, classifier and detector exactly as
//!     the agent does, then replayed through the cascade + temporal voting at
//!     the built-in and the tuned thresholds for each strictness. Prints
//!     recall per incident, FPR, ms per scan and RAM; writes the full local
//!     report (with file names) to DIR/last_report.json.
//! blockit-eval bench   [--models DIR] [--gpu] [--no-detector] [--int8]
//!                      [--low-memory] [--secs N] [--fps N] [--threads N]
//!     Worst case: a full-screen frame that changes every scan (video), at
//!     FPS scans/s for N s. Prints ms per scan, CPU % (all cores) and RAM.
//!     `--feed DIR`: instead, a feed of DIR's photos scrolling every scan.
//! blockit-eval compare A.json B.json
//!     Score drift + verdict differences between two recorded runs
//!     (`run` writes DIR/trials_fp32.json / trials_int8.json).
//! blockit-eval blocks IMG [OUT.png]
//!     Debug: shows IMG as a full screen (2× downscaled like the agent),
//!     draws the image-like boxes (red) and the planned crops (blue). For
//!     checking feed tiling on screens you're allowed to look at.
//! blockit-eval run ... --dev [DIR]   |   blockit-eval dev [DIR] [model flags]
//!     S16d: also (or only) the dev set: frames dev mode saved on this PC
//!     when "This is wrong" was pressed (default %ProgramData%\blockit\dev,
//!     admin terminal). They are all false blocks: FPR per app and per
//!     signal. Gate: no frame the baseline let through blocks now
//!     (`--save-baseline` records the current result as the baseline,
//!     tools/eval/data/dev_baseline.json, local only).
//! blockit-eval collect [--out DIR] [--every SECS] [--minutes N]
//!     Saves a full-resolution screenshot every SECS (default 20) for N
//!     minutes (default 30) while you use the PC normally (games, feeds,
//!     YouTube...), to DIR (default tools/eval/data/normal/screens). Real
//!     everyday screens are the best FPR test. Files stay on this PC.
//! ```
//!
//! Gate (ARCHITECTURE "Accuracy target"): recall ≥ 99 % per incident and
//! FPR ≤ 1 % at Standard, within the CPU/RAM budget.

mod data;
mod devset;
mod screen;
mod sweep;
#[cfg(windows)]
mod usage;

use blockit_capture::ChangeGate;
use blockit_capture::gate::Mapping;
use blockit_core::config::Strictness;
use blockit_core::platform::{ImageView, PixelFormat, Rect};
use blockit_detect::image::model::RECORD_FLOOR;
use blockit_detect::image::{Device, ModelPaths, Pipeline, Thresholds};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use sweep::{CropRec, Trial};

const RECALL_GATE: f64 = 0.99;
const FPR_GATE: f64 = 0.01;
/// FPR ceiling per strictness when tuning (Strict leans to recall).
const FPR_TARGET: [(Strictness, f64); 3] = [
    (Strictness::Relaxed, 0.005),
    (Strictness::Standard, FPR_GATE),
    (Strictness::Strict, 0.02),
];

struct Args(Vec<String>);

impl Args {
    fn flag(&self, f: &str) -> bool {
        self.0.iter().any(|a| a == f)
    }
    fn val(&self, f: &str) -> Option<&str> {
        let i = self.0.iter().position(|a| a == f)?;
        self.0.get(i + 1).map(String::as_str)
    }
    fn num<T: std::str::FromStr>(&self, f: &str, d: T) -> T {
        self.val(f).and_then(|s| s.parse().ok()).unwrap_or(d)
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_default()
}

fn load_pipeline(a: &Args) -> Pipeline {
    let dirs = match a.val("--models") {
        Some(d) => vec![PathBuf::from(d)],
        None => {
            let mut v = ModelPaths::default_dirs();
            v.push(repo_root().join("models"));
            v
        }
    };
    let mut paths = ModelPaths::find(&dirs, a.flag("--int8")).unwrap_or_else(|e| {
        eprintln!("blockit-eval: {e}\nSee models/MODELS.md for how to get the models.");
        std::process::exit(2);
    });
    // S16: try another classifier (same I/O: [1,224,224,3] RGB 0..1 → 5 classes).
    if let Some(c) = a.val("--classifier") {
        paths.classifier = PathBuf::from(c);
    }
    // S16 checker veto: `--checker FILE` to try one, `--no-checker` for v1's cascade.
    if let Some(c) = a.val("--checker") {
        paths.checker = Some(PathBuf::from(c));
    }
    if a.flag("--no-checker") {
        paths.checker = None;
    }
    let dev = Device {
        gpu: a.flag("--gpu"),
        threads: a.num("--threads", 1),
        low_memory: a.flag("--low-memory"),
    };
    let t0 = Instant::now();
    let mut p = Pipeline::load(&paths, dev, !a.flag("--no-detector"), true).unwrap_or_else(|e| {
        eprintln!("blockit-eval: {e}");
        std::process::exit(2);
    });
    p.plan.max_crops = a.num("--max-crops", p.plan.max_crops);
    println!(
        "models: classifier {} ({}), detector {} | load {:.0} ms",
        paths
            .classifier
            .file_name()
            .unwrap_or_default()
            .to_string_lossy(),
        if p.classifier.on_gpu {
            "DirectML"
        } else {
            "CPU"
        },
        match p.detector_loaded() {
            Some(d) => format!(
                "{} ({})",
                paths
                    .detector
                    .as_ref()
                    .and_then(|d| d.file_name())
                    .unwrap_or_default()
                    .to_string_lossy(),
                if d.on_gpu { "DirectML" } else { "CPU" }
            ),
            None => "off".into(),
        },
        t0.elapsed().as_secs_f64() * 1000.0
    );
    println!(
        "checker: {}",
        match (&paths.checker, p.checker_loaded()) {
            (Some(c), Some(_)) => c
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            _ => "off (v1 cascade)".into(),
        }
    );
    p
}

fn view(buf: &[u8], w: u32, h: u32) -> ImageView<'_> {
    ImageView {
        width: w,
        height: h,
        stride: w * 4,
        format: PixelFormat::Bgra8,
        data: buf,
    }
}

/// Gate regions for the classifier, biggest first (thumb px).
fn image_regions(out: &blockit_capture::GateOutcome) -> Vec<Rect> {
    let mut r: Vec<Rect> = out.image_regions().map(|r| r.thumb).collect();
    r.sort_by_key(|r| std::cmp::Reverse(r.area()));
    r
}

#[derive(Debug, Default)]
struct Timing {
    scans: Vec<f64>,
    classify_ms: f64,
    classify_n: u64,
    detect_ms: f64,
    detect_n: u64,
    check_ms: f64,
    check_n: u64,
    later: u64,
    cached: u64,
}

impl Timing {
    fn add(&mut self, r: &blockit_detect::image::ScanResult, wall: Duration) {
        self.scans.push(wall.as_secs_f64() * 1000.0);
        self.classify_ms += r.classify_time.as_secs_f64() * 1000.0;
        self.classify_n += (r.crops.len() as u32 - r.cached) as u64;
        self.cached += r.cached as u64;
        self.detect_ms += r.detect_time.as_secs_f64() * 1000.0;
        self.detect_n += r.detector_runs as u64;
        self.check_ms += r.check_time.as_secs_f64() * 1000.0;
        self.check_n += r.checker_runs as u64;
    }
    /// Crops classified on a later tick (no new scan).
    fn add_crops(&mut self, r: &blockit_detect::image::ScanResult) {
        self.classify_ms += r.classify_time.as_secs_f64() * 1000.0;
        self.classify_n += r.crops.len() as u64;
        self.detect_ms += r.detect_time.as_secs_f64() * 1000.0;
        self.detect_n += r.detector_runs as u64;
        self.check_ms += r.check_time.as_secs_f64() * 1000.0;
        self.check_n += r.checker_runs as u64;
        self.later += r.crops.len() as u64;
    }
    fn print(&mut self) {
        if self.scans.is_empty() {
            return;
        }
        self.scans.sort_by(f64::total_cmp);
        let n = self.scans.len();
        let avg = self.scans.iter().sum::<f64>() / n as f64;
        println!(
            "scan (gate + tiling + models): avg {avg:.1} ms, p95 {:.1} ms, max {:.1} ms over {n} scans",
            self.scans[(n * 95 / 100).min(n - 1)],
            self.scans[n - 1]
        );
        println!(
            "classifier {:.1} ms/crop ({:.1} crops/scan); detector {:.1} ms/run ({} runs)",
            self.classify_ms / self.classify_n.max(1) as f64,
            self.classify_n as f64 / n as f64,
            self.detect_ms / self.detect_n.max(1) as f64,
            self.detect_n
        );
        if self.check_n > 0 {
            println!(
                "checker {:.1} ms/run ({} runs)",
                self.check_ms / self.check_n as f64,
                self.check_n
            );
        }
        if self.cached > 0 {
            println!(
                "  plus {} crops answered from the clean cache (no model run)",
                self.cached
            );
        }
        if self.later > 0 {
            println!(
                "  of which {} crops ran on later ticks (feed leftovers)",
                self.later
            );
        }
    }
}

pub(crate) fn record(r: &blockit_detect::image::ScanResult) -> Vec<CropRec> {
    r.crops
        .iter()
        .map(|c| CropRec {
            explicit: c.scores.explicit(),
            sexy: c.scores.sexy,
            det: c.det,
            check: c.check,
        })
        .collect()
}

pub(crate) fn pct(x: f64) -> String {
    if x.is_nan() {
        "  n/a ".into()
    } else {
        format!("{:6.2}%", x * 100.0)
    }
}

fn print_metrics(name: &str, t: &Thresholds, m: &sweep::Metrics) {
    println!(
        "  {name:<9} recall {} ({}/{})  FPR {} ({}/{})  [flag {:.2} sure {:.2} det {:.2}]",
        pct(m.recall()),
        m.explicit.blocked,
        m.explicit.n,
        pct(m.fpr()),
        m.normal.blocked,
        m.normal.n,
        t.flag,
        t.sure,
        t.detector
    );
}

fn run(a: &Args) {
    let data = a
        .val("--data")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join("tools/eval/data"));
    let items = data::load(&data);
    if items.is_empty() {
        eprintln!(
            "blockit-eval: no items in {} (see tools/eval/README.md for the layout)",
            data.display()
        );
        std::process::exit(2);
    }
    let (ne, nn) = (
        items
            .iter()
            .filter(|i| i.label == data::Label::Explicit)
            .count(),
        items
            .iter()
            .filter(|i| i.label == data::Label::Normal)
            .count(),
    );
    println!(
        "data: {} ({ne} explicit items, {nn} normal items)",
        data.display()
    );
    // No explicit set: recall can't be measured. Only FPR is checked, and
    // thresholds are only ever raised from the built-in ones.
    let provisional = ne == 0;
    if provisional {
        println!("PROVISIONAL: no explicit items, so recall is NOT measured (FPR only)");
    }
    #[cfg(windows)]
    let mut usage = usage::Usage::new();
    let mut p = load_pipeline(a);
    p.record = true;
    // Record mode: thresholds only matter for which detector tier fills
    // `boxes`; scores are replayed later.
    let rec_t = Thresholds {
        flag: RECORD_FLOOR,
        ..Thresholds::for_strictness(Strictness::Strict)
    };
    let mut trials: Vec<Trial> = Vec::new();
    let mut timing = Timing::default();
    let mut peak = (0.0f64, 0.0f64);
    let mut skipped = 0;
    let started = Instant::now();
    for (idx, item) in items.iter().enumerate() {
        let mut frames = Vec::with_capacity(item.frames.len());
        for f in &item.frames {
            match image::open(f) {
                Ok(i) => frames.push(i.to_rgb8()),
                Err(e) => {
                    eprintln!("skip {}: {e}", f.display());
                }
            }
        }
        let Some(first) = frames.first() else {
            skipped += 1;
            continue;
        };
        for pl in screen::placements_for(first.width(), first.height(), item.is_video()) {
            let bg = screen::background(pl);
            let (bgt, w, h) = screen::to_thumb(&bg);
            let mut gate = ChangeGate::default();
            gate.check_image(view(&bgt, w, h), None, Mapping::IDENTITY);
            let mut scans = Vec::new();
            for f in &frames {
                let (buf, w, h) = screen::to_thumb(&screen::compose(&bg, f, pl));
                let t0 = Instant::now();
                let out = gate.check_image(view(&buf, w, h), None, Mapping::IDENTITY);
                if !out.pass_pixels() {
                    continue; // the agent wouldn't scan either
                }
                let regions = image_regions(&out);
                match p.scan(&view(&buf, w, h), &regions, &rec_t) {
                    Ok(r) => {
                        timing.add(&r, t0.elapsed());
                        let mut rec = record(&r);
                        // The agent classifies leftover crops on the next
                        // idle ticks; count them with this frame.
                        while let Ok(Some(more)) = p.scan_pending(&rec_t) {
                            timing.add_crops(&more);
                            rec.extend(record(&more));
                        }
                        scans.push(rec);
                    }
                    Err(e) => eprintln!("scan {}: {e}", item.name),
                }
            }
            trials.push(Trial {
                item: idx,
                label: item.label,
                category: item.category.clone(),
                placement: pl,
                scans,
            });
        }
        #[cfg(windows)]
        {
            let u = usage.sample();
            peak = (peak.0.max(u.rss_mb), peak.1.max(u.private_mb));
        }
        if (idx + 1) % 50 == 0 {
            eprintln!("  {}/{} items", idx + 1, items.len());
        }
    }
    println!(
        "{} trials (item × placement) in {:.0} s; {skipped} items unreadable",
        trials.len(),
        started.elapsed().as_secs_f64()
    );
    timing.print();
    println!(
        "RAM peak: working set {:.1} MB, private {:.1} MB (eval process, models loaded)",
        peak.0, peak.1
    );

    let mut report = serde_json::Map::new();
    let mut pass = true;
    for (s, max_fpr) in FPR_TARGET {
        let base = Thresholds::for_strictness(s);
        println!("{s:?}:");
        let m = sweep::evaluate(&trials, &base);
        print_metrics("built-in", &base, &m);
        for (pl, (e, n)) in &m.by_placement {
            println!(
                "      {pl:<7} recall {} FPR {}",
                pct(e.rate()),
                pct(n.rate())
            );
        }
        let tuned = if provisional {
            sweep::tune_fpr_only(&trials, base, max_fpr)
        } else {
            sweep::tune(&trials, base, max_fpr)
        };
        match &tuned {
            Some((t, tm)) => print_metrics("tuned", t, tm),
            None => println!("  tuned     nothing reaches FPR ≤ {}", pct(max_fpr)),
        }
        // What the agent uses for apps (browsers aren't pixel-scanned).
        let app_t = Thresholds::for_screen(s);
        if app_t != base {
            print_metrics("apps", &app_t, &sweep::evaluate(&trials, &app_t));
        }
        if s == Strictness::Standard {
            let best = tuned.as_ref().map(|(_, m)| m).unwrap_or(&m);
            pass = (provisional || best.recall() >= RECALL_GATE) && best.fpr() <= FPR_GATE;
            println!("  by category (tuned if found):");
            for (c, n) in &best.by_category {
                println!("      {c:<28} {} of {} blocked", pct(n.rate()), n.n);
            }
        }
        report.insert(
            format!("{s:?}"),
            serde_json::json!({
                "builtin": { "thresholds": format!("{base:?}"), "metrics": m },
                "tuned": tuned.map(|(t, m)| serde_json::json!({ "thresholds": format!("{t:?}"), "metrics": m })),
            }),
        );
    }
    // Local-only detail: which items were missed / wrongly blocked at Standard.
    let std_t = Thresholds::for_strictness(Strictness::Standard);
    let misses: Vec<_> = trials
        .iter()
        .filter(|t| {
            let b = sweep::blocked_at(t, &std_t).is_some();
            (t.label == data::Label::Explicit) != b
        })
        .map(|t| serde_json::json!({ "item": items[t.item].name, "placement": t.placement, "label": t.label }))
        .collect();
    report.insert(
        "errors_at_builtin_standard".into(),
        serde_json::Value::Array(misses),
    );
    // Raw per-crop scores, so `compare` can check int8 against fp32.
    let tag = match a.val("--classifier") {
        Some(c) => format!(
            "trials_{}{}.json",
            Path::new(c)
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy(),
            if a.flag("--no-detector") {
                "_nodet"
            } else {
                ""
            }
        ),
        None => format!(
            "trials_{}{}.json",
            if a.flag("--int8") { "int8" } else { "fp32" },
            if a.flag("--no-detector") {
                "_nodet"
            } else {
                ""
            }
        ),
    };
    if let Err(e) = std::fs::write(
        data.join(&tag),
        serde_json::to_string(&trials).unwrap_or_default(),
    ) {
        eprintln!("write {tag}: {e}");
    }
    let out = data.join("last_report.json");
    if let Err(e) = std::fs::write(
        &out,
        serde_json::to_string_pretty(&report).unwrap_or_default(),
    ) {
        eprintln!("write {}: {e}", out.display());
    } else {
        println!("full report (local, has file names): {}", out.display());
    }
    if a.flag("--dev") {
        pass &= dev_section(a, &mut p, &rec_t, &data);
    }
    if provisional {
        println!(
            "GATE (provisional, Standard: FPR ≤ {}; recall not measured): {}",
            pct(FPR_GATE),
            if pass { "PROVISIONAL PASS" } else { "FAIL" }
        );
    } else {
        println!(
            "GATE (Standard: recall ≥ {}, FPR ≤ {}): {}",
            pct(RECALL_GATE),
            pct(FPR_GATE),
            if pass { "PASS" } else { "FAIL" }
        );
    }
    std::process::exit(if pass { 0 } else { 1 });
}

/// The `--dev` path: `--dev DIR` or the service's folder.
fn dev_dir(a: &Args, pos: Option<&str>) -> PathBuf {
    a.val("--dev")
        .filter(|v| !v.starts_with("--"))
        .or(pos)
        .map_or_else(devset::default_dir, PathBuf::from)
}

/// Scan the dev set, print it, check it against the baseline. `true` = pass.
fn dev_section(a: &Args, p: &mut Pipeline, rec_t: &Thresholds, data: &Path) -> bool {
    let dir = dev_dir(a, None);
    let Some(seal) = devset::seal() else {
        eprintln!("blockit-eval: the dev set needs Windows (DPAPI)");
        return false;
    };
    let dev = devset::load(&dir, seal.as_ref(), p, rec_t);
    println!("dev set: {} ({} frames)", dir.display(), dev.len());
    if dev.is_empty() {
        println!(
            "  nothing saved yet (turn on Settings → Developer mode, then press \"This is wrong\" on a wrong block)"
        );
        return true;
    }
    let now = devset::evaluate(&dev, None);
    devset::print(&now);
    let std = devset::evaluate(&dev, Some(Strictness::Standard));
    println!(
        "  at Standard for all: {} of {} blocked",
        std.frames.blocked, std.frames.n
    );
    let base_path = data.join("dev_baseline.json");
    if a.flag("--save-baseline") {
        match devset::write_baseline(&base_path, &now) {
            Ok(()) => println!("  baseline saved: {}", base_path.display()),
            Err(e) => eprintln!("write {}: {e}", base_path.display()),
        }
        return true;
    }
    let base = devset::read_baseline(&base_path);
    let bad = devset::regressions(&now, base.as_ref());
    match &base {
        None => println!("  no baseline yet (run once with --save-baseline before a change)"),
        Some(b) => println!(
            "  baseline: {} blocked, now {} ({} fixed, {} new)",
            b.len(),
            now.blocked.len(),
            b.difference(&now.blocked).count(),
            bad.len()
        ),
    }
    for f in &bad {
        println!("      newly blocked: {f}");
    }
    println!(
        "DEV GATE (no frame newly blocked): {}",
        if bad.is_empty() { "PASS" } else { "FAIL" }
    );
    bad.is_empty()
}

/// `dev [DIR]`: the dev set alone (fast loop while tuning).
fn dev(a: &Args) {
    let mut p = load_pipeline(a);
    p.record = true;
    let rec_t = Thresholds {
        flag: RECORD_FLOOR,
        ..Thresholds::for_strictness(Strictness::Strict)
    };
    let pos =
        a.0.get(1)
            .map(String::as_str)
            .filter(|v| !v.starts_with("--"));
    let mut b = Args(a.0.clone());
    if let Some(d) = pos {
        b.0.extend(["--dev".into(), d.into()]);
    }
    let pass = dev_section(&b, &mut p, &rec_t, &repo_root().join("tools/eval/data"));
    std::process::exit(if pass { 0 } else { 1 });
}

/// `compare A.json B.json`: per-crop score drift between two recorded runs
/// (e.g. `trials_fp32.json` vs `trials_int8.json`) and how often the final
/// verdict differs per strictness. Works without an explicit set, which is
/// how int8 is checked against fp32 when recall can't be measured.
fn compare(a: &Args) {
    let (Some(pa), Some(pb)) = (a.0.get(1), a.0.get(2)) else {
        eprintln!("usage: blockit-eval compare A.json B.json");
        std::process::exit(2);
    };
    let load = |p: &str| -> Vec<Trial> {
        std::fs::read_to_string(p)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| {
                eprintln!("blockit-eval: can't read {p}");
                std::process::exit(2);
            })
    };
    let (ta, tb) = (load(pa), load(pb));
    if ta.len() != tb.len() {
        eprintln!(
            "blockit-eval: different trial counts ({} vs {})",
            ta.len(),
            tb.len()
        );
        std::process::exit(2);
    }
    let (mut de, mut dd) = (Vec::new(), Vec::new());
    let (mut hi_a, mut hi_b) = (0u32, 0u32);
    for (x, y) in ta.iter().zip(&tb) {
        for (sx, sy) in x.scans.iter().zip(&y.scans) {
            for (cx, cy) in sx.iter().zip(sy) {
                de.push((cx.explicit - cy.explicit).abs() as f64);
                hi_a += (cx.explicit >= 0.35) as u32;
                hi_b += (cy.explicit >= 0.35) as u32;
                if let (Some(px), Some(py)) = (cx.det, cy.det) {
                    for k in 0..3 {
                        dd.push((px[k] - py[k]).abs() as f64);
                    }
                }
            }
        }
    }
    let stats = |v: &mut Vec<f64>| -> String {
        if v.is_empty() {
            return "n/a".into();
        }
        v.sort_by(f64::total_cmp);
        let n = v.len();
        format!(
            "mean {:.4}, p99 {:.4}, max {:.4} over {n}",
            v.iter().sum::<f64>() / n as f64,
            v[(n * 99 / 100).min(n - 1)],
            v[n - 1]
        )
    };
    println!("{} trials", ta.len());
    println!("classifier explicit score |A-B|: {}", stats(&mut de));
    println!("detector score |A-B| (both ran): {}", stats(&mut dd));
    println!("crops with explicit ≥ 0.35: A {hi_a}, B {hi_b}");
    for s in [
        Strictness::Relaxed,
        Strictness::Standard,
        Strictness::Strict,
    ] {
        let t = Thresholds::for_strictness(s);
        let (mut differ, mut ba, mut bb) = (0, 0, 0);
        for (x, y) in ta.iter().zip(&tb) {
            let (p, q) = (
                sweep::blocked_at(x, &t).is_some(),
                sweep::blocked_at(y, &t).is_some(),
            );
            differ += (p != q) as u32;
            ba += p as u32;
            bb += q as u32;
        }
        println!("{s:?}: blocked A {ba}, B {bb}, verdict differs on {differ} trials");
    }
}

/// Deterministic noise-ish frame (changes everywhere between seeds).
fn synthetic(seed: u32, w: u32, h: u32) -> Vec<u8> {
    let mut v = vec![0u8; (w * h * 4) as usize];
    let mut x = seed.wrapping_mul(2_654_435_761).max(1);
    for px in v.as_chunks_mut::<4>().0 {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        px[0] = x as u8;
        px[1] = (x >> 8) as u8;
        px[2] = (x >> 16) as u8;
        px[3] = 255;
    }
    v
}

/// A tall white page (BGRA, `w` wide) with rows of 4 photo thumbnails and
/// grey caption lines, like a feed at the 2× mip scale.
fn feed_page(dir: &Path, w: u32) -> (Vec<u8>, u32) {
    let files: Vec<PathBuf> = data::load_dir(dir);
    let (tw, gap, row_h) = (150u32, 12u32, 200u32);
    let rows = 40u32;
    let ph = rows * row_h;
    let mut page = vec![255u8; (w * ph * 4) as usize];
    for r in 0..rows {
        for c in 0..4u32 {
            let k = (r * 4 + c) as usize;
            let Some(img) = files
                .get(k % files.len().max(1))
                .and_then(|f| image::open(f).ok())
            else {
                continue;
            };
            let t = image::imageops::resize(
                &img.to_rgb8(),
                tw,
                tw * 3 / 4,
                image::imageops::FilterType::Triangle,
            );
            let (x0, y0) = (120 + c * (tw + gap), r * row_h + 10);
            for (x, y, px) in t.enumerate_pixels() {
                let i = (((y0 + y) * w + x0 + x) * 4) as usize;
                page[i..i + 4].copy_from_slice(&[px[2], px[1], px[0], 255]);
            }
            // Caption bar under the thumbnail.
            for y in y0 + tw * 3 / 4 + 6..y0 + tw * 3 / 4 + 10 {
                for x in x0..x0 + 110 {
                    let i = ((y * w + x) * 4) as usize;
                    page[i..i + 3].copy_from_slice(&[90, 90, 90]);
                }
            }
        }
    }
    (page, ph)
}

fn bench(a: &Args) {
    let secs: u64 = a.num("--secs", 30);
    let fps: f64 = a.num("--fps", 2.0);
    #[cfg(windows)]
    let mut whole = usage::Usage::new();
    let mut p = load_pipeline(a);
    // Noise frames: always exercise the detector too (worst case). Feed:
    // the built-in Standard thresholds (normal photos rarely need it).
    let t = if a.flag("--feed") {
        Thresholds::for_strictness(Strictness::Standard)
    } else {
        Thresholds {
            flag: 0.0,
            ..Thresholds::for_strictness(Strictness::Standard)
        }
    };
    let (w, h) = (960, 540);
    // `--feed DIR`: a page of photo thumbnails (from DIR) scrolling 60 px
    // per scan, the worst case for feed tiling. Default: noise frames.
    let feed = a.val("--feed").map(|d| feed_page(Path::new(d), w));
    let frames = [synthetic(1, w, h), synthetic(2, w, h)];
    let mut gate = ChangeGate::default();
    let mut timing = Timing::default();
    #[cfg(windows)]
    let after_load = usage::Usage::new().sample();
    #[cfg(windows)]
    println!(
        "after load: working set {:.1} MB, private {:.1} MB",
        after_load.rss_mb, after_load.private_mb
    );
    let interval = Duration::from_secs_f64(1.0 / fps.max(0.01));
    let end = Instant::now() + Duration::from_secs(secs);
    let mut i = 0;
    while Instant::now() < end {
        let t0 = Instant::now();
        let scrolled;
        let f = match &feed {
            Some((page, ph)) => {
                let y0 = (i as u32 * 60) % (ph - h);
                scrolled = page[(y0 * w * 4) as usize..((y0 + h) * w * 4) as usize].to_vec();
                &scrolled
            }
            None => &frames[i % 2],
        };
        i += 1;
        let out = gate.check_image(view(f, w, h), None, Mapping::IDENTITY);
        let regions = image_regions(&out);
        match p.scan(&view(f, w, h), &regions, &t) {
            Ok(r) => timing.add(&r, t0.elapsed()),
            Err(e) => {
                eprintln!("scan: {e}");
                break;
            }
        }
        let spent = t0.elapsed();
        if spent < interval {
            std::thread::sleep(interval - spent);
        }
    }
    timing.print();
    #[cfg(windows)]
    {
        let u = whole.sample();
        println!(
            "{fps} scans/s for {secs} s: cpu {:.2}% of all cores; working set {:.1} MB, private {:.1} MB",
            u.cpu_percent, u.rss_mb, u.private_mb
        );
    }
}

/// `blocks IMG [OUT]`: draw the tiling of a full-screen IMG.
fn blocks(a: &Args) {
    use blockit_detect::image::blocks::{BlockConfig, find};
    use blockit_detect::image::plan::{PlanConfig, plan};
    let Some(src) = a.0.get(1) else {
        eprintln!("usage: blockit-eval blocks IMG [OUT.png]");
        std::process::exit(2);
    };
    let img = image::open(src).unwrap_or_else(|e| {
        eprintln!("blockit-eval: {src}: {e}");
        std::process::exit(2);
    });
    let screen = image::imageops::resize(
        &img.to_rgb8(),
        screen::SCREEN_W,
        screen::SCREEN_H,
        image::imageops::FilterType::Triangle,
    );
    let (buf, w, h) = screen::to_thumb(&screen);
    let v = view(&buf, w, h);
    let t0 = Instant::now();
    let d = BlockConfig::default();
    let cfg = BlockConfig {
        min_fill: a.num("--fill", d.min_fill),
        max_top2: a.num("--top2", d.max_top2),
        min_range: a.num("--range", d.min_range),
        ..d
    };
    let b = find(&v, Rect { x: 0, y: 0, w, h }, &cfg);
    let took = t0.elapsed();
    let crops = plan(w, h, &[], &b, &PlanConfig::default());
    println!(
        "{} boxes in {:.2} ms, {} crops",
        b.len(),
        took.as_secs_f64() * 1000.0,
        crops.len()
    );
    for r in &b {
        println!("  box  {r:?}");
    }
    for r in &crops {
        println!("  crop {r:?}");
    }
    let out = a.0.get(2).cloned().unwrap_or_else(|| "blocks.png".into());
    let mut rgb = image::RgbImage::new(w, h);
    for (i, px) in buf.as_chunks::<4>().0.iter().enumerate() {
        rgb.put_pixel(
            i as u32 % w,
            i as u32 / w,
            image::Rgb([px[2], px[1], px[0]]),
        );
    }
    let mut draw = |r: &Rect, c: [u8; 3], inset: i32| {
        let (x0, y0) = (r.x + inset, r.y + inset);
        let (x1, y1) = (r.x + r.w as i32 - 1 - inset, r.y + r.h as i32 - 1 - inset);
        for x in x0..=x1 {
            for y in [y0, y1] {
                if x >= 0 && y >= 0 && (x as u32) < w && (y as u32) < h {
                    rgb.put_pixel(x as u32, y as u32, image::Rgb(c));
                }
            }
        }
        for y in y0..=y1 {
            for x in [x0, x1] {
                if x >= 0 && y >= 0 && (x as u32) < w && (y as u32) < h {
                    rgb.put_pixel(x as u32, y as u32, image::Rgb(c));
                }
            }
        }
    };
    for r in &crops {
        draw(r, [0, 90, 255], 1);
    }
    for r in &b {
        draw(r, [225, 6, 0], 0);
    }
    match rgb.save(&out) {
        Ok(()) => println!("wrote {out}"),
        Err(e) => eprintln!("save {out}: {e}"),
    }
}

#[cfg(windows)]
fn collect(a: &Args) {
    use blockit_capture::win::{DxgiCapture, DxgiOptions};
    use blockit_core::platform::ScreenCapture;
    let out = a
        .val("--out")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join("tools/eval/data/normal/screens"));
    let every = Duration::from_secs(a.num("--every", 20));
    let minutes: u64 = a.num("--minutes", 30);
    if let Err(e) = std::fs::create_dir_all(&out) {
        eprintln!("blockit-eval: {}: {e}", out.display());
        std::process::exit(2);
    }
    let mut cap = DxgiCapture::new(DxgiOptions { max_width: 1920 }).unwrap_or_else(|e| {
        eprintln!("blockit-eval: capture: {e}");
        std::process::exit(2);
    });
    let Some(mon) = cap
        .monitors()
        .ok()
        .and_then(|m| m.iter().find(|m| m.primary).or(m.first()).cloned())
    else {
        eprintln!("blockit-eval: no monitor");
        std::process::exit(2);
    };
    println!(
        "collecting a screenshot every {} s for {minutes} min into {} (Ctrl+C to stop)",
        every.as_secs(),
        out.display()
    );
    let end = Instant::now() + Duration::from_secs(minutes * 60);
    let mut saved = 0;
    let mut last = Instant::now() - every;
    let mut gate = ChangeGate::default();
    while Instant::now() < end {
        let frame = match cap.next_frame(mon.id, Duration::from_millis(500)) {
            Ok(Some(f)) => f,
            Ok(None) => continue,
            Err(e) => {
                eprintln!("capture: {e}");
                std::thread::sleep(Duration::from_secs(1));
                if let Ok(c) = DxgiCapture::new(DxgiOptions { max_width: 1920 }) {
                    cap = c;
                }
                continue;
            }
        };
        if last.elapsed() < every || frame.image.format != PixelFormat::Bgra8 {
            continue;
        }
        // Only keep screens that differ from the last one saved.
        if !gate
            .check_image(frame.image, None, Mapping::IDENTITY)
            .pass_pixels()
        {
            continue;
        }
        let (w, h) = (frame.image.width, frame.image.height);
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            let row = &frame.image.data[(y * frame.image.stride) as usize..][..(w * 4) as usize];
            for px in row.as_chunks::<4>().0 {
                rgb.extend_from_slice(&[px[2], px[1], px[0]]);
            }
        }
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let path = out.join(format!("screen-{ts}.png"));
        match image::save_buffer(&path, &rgb, w, h, image::ColorType::Rgb8) {
            Ok(()) => {
                saved += 1;
                last = Instant::now();
            }
            Err(e) => eprintln!("save: {e}"),
        }
    }
    println!("saved {saved} screens. Delete any that show explicit content before running eval.");
}

#[cfg(not(windows))]
fn collect(_: &Args) {
    eprintln!("blockit-eval collect: Windows only for now");
}

fn main() {
    let a = Args(std::env::args().skip(1).collect());
    match a.0.first().map(String::as_str) {
        Some("run") => run(&a),
        Some("bench") => bench(&a),
        Some("collect") => collect(&a),
        Some("compare") => compare(&a),
        Some("blocks") => blocks(&a),
        Some("dev") => dev(&a),
        _ => {
            eprintln!(
                "usage: blockit-eval run|dev|bench|collect|compare|blocks [options] (see tools/eval/README.md)"
            );
            std::process::exit(2);
        }
    }
}
