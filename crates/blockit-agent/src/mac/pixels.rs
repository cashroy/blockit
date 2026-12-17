//! macOS scan thread, the twin of `crate::win::pixels`: ScreenCaptureKit
//! → change gate → tiling → classifier → detector (flagged crops only) →
//! one observation per window, sent to the agent loop
//! ([`crate::mac::watcher`]), where [`crate::agent::Agent::on_pixels`]
//! votes and decides. The same thread reads text in settled screen regions
//! with Vision ([`crate::agent::Agent::on_ocr`]).
//!
//! Same budget rules as Windows (see there for the reasoning):
//! - Poll every [`SCAN_EVERY`]; a frame is only classified when the gate
//!   saw an image-shaped change.
//! - **Motion**: while most of a screen keeps changing, the latest frame
//!   is classified once the motion pauses, or every [`MOTION_MAX_WAIT`].
//! - **Game mode**: the streams are stopped and one frame of the game's
//!   display is taken every [`crate::game::game_check_every`].
//! - **Battery mode** doubles the poll interval; **self-throttle** doubles
//!   it again (up to 4×) while this thread uses more than 0.6% of all cores.
//! - **OCR**: regions that changed and then stayed still for
//!   [`OCR_SETTLE`], ≤ 1 pass per [`OCR_EVERY`], ≤ [`OCR_MAX_REGIONS`],
//!   full-resolution pixels for those rects only, browsers skipped (URL and
//!   accessibility text cover them), Vision freed after [`OCR_IDLE`].
//! - The thread runs at background QoS: on Apple silicon that keeps it on
//!   the efficiency cores, away from a game or an encoder.
//!
//! Coordinates: screen rects are Quartz global points (top-left origin),
//! the same space as window bounds and [`blockit_capture::mac`] frames.

use crate::agent::{PixelObs, TextObs};
use crate::game::game_check_every;
use crate::mac::ocr::VisionOcr;
use blockit_capture::gate::Mapping;
use blockit_capture::mac::{FullCrop, SckCapture, SckOptions};
use blockit_capture::{GateConfig, Scanner};
use blockit_core::config::Strictness;
use blockit_core::platform::{
    ImageView, Ocr, PixelFormat, PlatformError, Rect, ScreenCapture, WindowId,
};
use blockit_detect::blur::{BlurList, TextDecision, decide};
use blockit_detect::context::is_browser;
use blockit_detect::image::{CropVerdict, Device, ModelPaths, Pipeline, ScanResult, Thresholds};
use blockit_detect::text::TermList;
use objc2::runtime::AnyObject;
use objc2_core_foundation::CFArray;
use objc2_core_graphics::{CGWindowListCopyWindowInfo, CGWindowListOption};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

pub const SCAN_EVERY: Duration = Duration::from_millis(500);
pub const RESCAN_EVERY: Duration = Duration::from_millis(1000);
/// Drop the detector from memory after this long unused.
const DETECTOR_IDLE: Duration = Duration::from_secs(60);
/// One heavy load at a time: before the detector or Vision loads, the
/// other is freed if unused this long.
const HEAVY_YIELD: Duration = Duration::from_secs(5);
const MOTION_FRACTION: f32 = 0.25;
const MOTION_STREAK: u32 = 2;
pub const MOTION_MAX_WAIT: Duration = Duration::from_millis(1000);
/// A weak (unconfirmed) verdict needs a second vote. A page that stops
/// moving makes no new frames, so look again this soon (once per weak
/// verdict: a clean second look ends it).
const WEAK_RECHECK: Duration = Duration::from_millis(400);
const WEAK_TRIES: u8 = 2;
const GAME_TICK: Duration = Duration::from_millis(250);
const GAME_FIRST_CHECK: Duration = Duration::from_secs(3);
pub const OCR_SETTLE: Duration = Duration::from_millis(1000);
pub const OCR_EVERY: Duration = Duration::from_millis(1000);
pub const OCR_MAX_REGIONS: usize = 3;
const OCR_RESCAN: Duration = Duration::from_millis(2000);
const OCR_IDLE: Duration = Duration::from_secs(20);
/// OCR tiles in points (1280×720 px on a 2× Retina display): a region is
/// read as overlapping tiles, one at a time, to keep the peak small.
const OCR_MAX_W: u32 = 1440;
const OCR_MAX_H: u32 = 900;
const OCR_TILE_W: u32 = 640;
const OCR_TILE_H: u32 = 360;
const OCR_OVERLAP: u32 = 16;
const OCR_MAX_TILES: usize = 6;
/// Largest full-resolution tile read back (pixels).
const OCR_READ_W: u32 = 1440;
const OCR_READ_H: u32 = 820;
const OCR_MIN_W: u32 = 40;
const OCR_MIN_H: u32 = 14;
const OCR_MAX_CANDIDATES: usize = 24;
const THROTTLE_HIGH: f64 = 0.006;
const THROTTLE_LOW: f64 = 0.003;
const THROTTLE_WINDOW: Duration = Duration::from_secs(20);
/// Poll interval while word boxes are up (see Windows S16b).
pub const BLUR_POLL: Duration = Duration::from_millis(120);
/// Capture width for the classifier (thumbnail, scaled on the GPU).
const THUMB_MAX_W: u32 = 1024;

/// Messages to the agent loop.
#[derive(Debug)]
pub enum ScanMsg {
    Pixels(Vec<PixelObs>),
    Text(Vec<TextObs>),
    /// The screen changed in these watched regions (screen points).
    Moved(Vec<Rect>),
}

/// Counters for `--verbose` (cumulative).
#[derive(Debug, Default)]
pub struct ScanStats {
    pub classified: AtomicU64,
    pub deferred: AtomicU64,
    pub game_checks: AtomicU64,
    pub ocr_passes: AtomicU64,
    pub ocr_regions: AtomicU64,
    pub throttle: AtomicU8,
}

/// State shared between the agent loop (writer) and the scan thread.
#[derive(Debug, Default)]
pub struct Shared {
    strictness: AtomicU8,
    /// Keep rescanning (something is covered because of pixels).
    pub rescan: AtomicBool,
    /// Scan the next frame in full (after a verdict change).
    pub reset: AtomicBool,
    /// Game window in front (game mode), 0 = none.
    game: AtomicU64,
    /// Modes worked out once: no frames before (a game may be in front).
    modes_ready: AtomicBool,
    pub battery: AtomicBool,
    pub verbose: AtomicBool,
    pub ocr: AtomicBool,
    /// Our overlay shows something: keep our app out of the stream filter.
    pub covers_up: AtomicBool,
    /// Windows covered because of OCR text (re-read to see it go).
    pub ocr_windows: Mutex<Vec<u64>>,
    /// Screen areas to report changes in ([`ScanMsg::Moved`]).
    pub blur_watch: Mutex<Vec<Rect>>,
    pub blur_on: AtomicBool,
    pub stats: ScanStats,
}

impl Shared {
    pub fn set_strictness(&self, s: Strictness) {
        self.strictness.store(s as u8, Ordering::Relaxed);
    }
    fn strictness(&self) -> Strictness {
        match self.strictness.load(Ordering::Relaxed) {
            x if x == Strictness::Relaxed as u8 => Strictness::Relaxed,
            x if x == Strictness::Strict as u8 => Strictness::Strict,
            _ => Strictness::Standard,
        }
    }
    pub fn set_game(&self, window: Option<WindowId>) {
        self.game
            .store(window.map_or(0, |w| w.0), Ordering::Relaxed);
        self.modes_ready.store(true, Ordering::Release);
    }
    pub fn game(&self) -> Option<WindowId> {
        match self.game.load(Ordering::Relaxed) {
            0 => None,
            w => Some(WindowId(w)),
        }
    }
}

#[derive(Debug)]
pub struct PixelThread {
    pub rx: Receiver<ScanMsg>,
    pub shared: Arc<Shared>,
}

#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub int8: bool,
    pub eager_detector: bool,
    pub ocr: bool,
}

// QoS for the scan thread (pthread/qos.h).
const QOS_CLASS_BACKGROUND: u32 = 0x09;
// CLOCK_THREAD_CPUTIME_ID on macOS (time.h).
const CLOCK_THREAD_CPUTIME_ID: i32 = 16;

#[repr(C)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

unsafe extern "C" {
    fn pthread_set_qos_class_self_np(qos: u32, relative_priority: i32) -> i32;
    fn clock_gettime(clock: i32, tp: *mut Timespec) -> i32;
    fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
}

/// Give freed malloc memory back to the system (the Mac twin of the
/// Windows working-set trim): after a model load, or once something big
/// was freed. Measured: 12.7 MB of a 30.7 MB zone was free but resident
/// after the classifier loaded.
pub fn trim_memory() {
    // SAFETY: null zone = all zones; goal 0 = as much as possible.
    unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
}

/// CPU time of the calling thread.
fn thread_cpu() -> Duration {
    let mut t = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: out-pointer to a local.
    if unsafe { clock_gettime(CLOCK_THREAD_CPUTIME_ID, &mut t) } != 0 {
        return Duration::ZERO;
    }
    Duration::new(
        t.tv_sec.max(0) as u64,
        t.tv_nsec.clamp(0, 999_999_999) as u32,
    )
}

/// Load the models and start scanning. Errors (no models, no runtime) come
/// back before the thread starts, so the caller can log and carry on with
/// context checks only.
pub fn start(opts: Options, strictness: Strictness) -> Result<PixelThread, String> {
    let paths =
        ModelPaths::find(&ModelPaths::default_dirs(), opts.int8).map_err(|e| e.to_string())?;
    let shared = Arc::new(Shared::default());
    shared.set_strictness(strictness);
    shared.ocr.store(opts.ocr, Ordering::Relaxed);
    let (tx, rx) = channel();
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let sh = shared.clone();
    std::thread::Builder::new()
        .name("pixels".into())
        .spawn(move || {
            // SAFETY: sets this thread's own QoS class.
            unsafe { pthread_set_qos_class_self_np(QOS_CLASS_BACKGROUND, 0) };
            let dev = Device {
                gpu: false,
                threads: 1,
                low_memory: true,
            };
            let pipeline = match Pipeline::load(&paths, dev, true, opts.eager_detector) {
                Ok(p) => p,
                Err(e) => {
                    let _ = ready_tx.send(Err(e.to_string()));
                    return;
                }
            };
            let scanner = match new_scanner() {
                Ok(s) => Some(s),
                Err(e) => {
                    eprintln!("blockit-agent: capture: {e}; retrying");
                    None
                }
            };
            let _ = ready_tx.send(Ok(()));
            trim_memory(); // drop the model load's temporary buffers
            Scan::new(pipeline, &sh, tx).run(scanner);
        })
        .map_err(|e| e.to_string())?;
    match ready_rx.recv() {
        Ok(Ok(())) => {
            eprintln!(
                "blockit-agent: pixel scan on (CPU, {})",
                if opts.int8 { "int8 if present" } else { "fp32" }
            );
            Ok(PixelThread { rx, shared })
        }
        Ok(Err(e)) => Err(e),
        Err(_) => Err("scan thread died".into()),
    }
}

/// Set once this run has shown the Screen Recording prompt.
static ASKED_ACCESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A capture stream, only once Screen Recording is allowed. Without it,
/// every ScreenCaptureKit call shows the system prompt again, and the
/// 2 s retry turned that into a flood (installed agent, a new ad-hoc
/// signature after each update). So: ask once per run, then check
/// quietly (`CGPreflightScreenCaptureAccess` never prompts).
fn new_scanner() -> Result<Scanner<SckCapture>, PlatformError> {
    if !blockit_capture::mac::screen_access() {
        if !ASKED_ACCESS.swap(true, Ordering::Relaxed) {
            blockit_capture::mac::request_screen_access();
        }
        return Err(PlatformError::AccessDenied(
            "Screen Recording permission not granted".into(),
        ));
    }
    Scanner::new(
        SckCapture::new(SckOptions {
            max_width: THUMB_MAX_W,
            ..Default::default()
        })?,
        GateConfig::default(),
    )
}

/// A visible normal window (z-order snapshot, front first).
#[derive(Debug, Clone, Copy)]
pub struct Win {
    pub id: WindowId,
    pub rect: Rect,
    pub pid: i32,
}

/// On-screen normal windows of other apps, front to back.
pub fn windows_z() -> Vec<Win> {
    let own = std::process::id() as i64;
    // A raised full-screen window counts only for the app in front (a
    // game). The Dock keeps an invisible full-screen window at layer 20
    // on top of everything: counted, every picture hit was its window,
    // and the card covered the whole screen above the Dock.
    let front = objc2_app_kit::NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .map(|a| a.processIdentifier() as i64);
    let Some(arr) = CGWindowListCopyWindowInfo(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        0,
    ) else {
        return Vec::new();
    };
    // SAFETY: CFArray of CFDictionary, toll-free bridged.
    let arr: &NSArray<NSDictionary<NSString, AnyObject>> =
        unsafe { &*((&*arr) as *const CFArray).cast() };
    let num = |d: &NSDictionary<NSString, AnyObject>, k: &str| -> Option<f64> {
        d.objectForKey(&NSString::from_str(k))?
            .downcast::<NSNumber>()
            .ok()
            .map(|n| n.doubleValue())
    };
    let mut out = Vec::new();
    for d in arr.iter() {
        let (Some(pid), Some(layer), Some(id)) = (
            num(&d, "kCGWindowOwnerPID"),
            num(&d, "kCGWindowLayer"),
            num(&d, "kCGWindowNumber"),
        ) else {
            continue;
        };
        if pid as i64 == own || num(&d, "kCGWindowAlpha").unwrap_or(1.0) <= 0.0 {
            continue;
        }
        let Some(b) = d
            .objectForKey(&NSString::from_str("kCGWindowBounds"))
            .and_then(|b| b.downcast::<NSDictionary>().ok())
        else {
            continue;
        };
        // SAFETY: the bounds dictionary maps NSString keys to NSNumbers.
        let b: &NSDictionary<NSString, AnyObject> =
            unsafe { &*((&*b) as *const NSDictionary).cast() };
        let (Some(x), Some(y), Some(w), Some(h)) =
            (num(b, "X"), num(b, "Y"), num(b, "Width"), num(b, "Height"))
        else {
            continue;
        };
        if w < 1.0 || h < 1.0 {
            continue;
        }
        let rect = Rect {
            x: x.round() as i32,
            y: y.round() as i32,
            w: w.round() as u32,
            h: h.round() as u32,
        };
        if !crate::mac::context::is_app_window(layer, rect)
            || (layer != 0.0 && front != Some(pid as i64))
        {
            continue;
        }
        out.push(Win {
            id: WindowId(id as u64),
            rect,
            pid: pid as i32,
        });
    }
    out
}

fn window_at(wins: &[Win], x: i32, y: i32) -> Option<&Win> {
    wins.iter().find(|w| {
        x >= w.rect.x
            && x < w.rect.x + w.rect.w as i32
            && y >= w.rect.y
            && y < w.rect.y + w.rect.h as i32
    })
}

fn centre(r: Rect) -> (i32, i32) {
    (r.x + r.w as i32 / 2, r.y + r.h as i32 / 2)
}

fn intersects(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.w as i32
        && b.x < a.x + a.w as i32
        && a.y < b.y + b.h as i32
        && b.y < a.y + a.h as i32
}

fn union(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = (a.x + a.w as i32).max(b.x + b.w as i32);
    let y1 = (a.y + a.h as i32).max(b.y + b.h as i32);
    Rect {
        x: x0,
        y: y0,
        w: (x1 - x0) as u32,
        h: (y1 - y0) as u32,
    }
}

/// Cut an OCR region (capped at `OCR_MAX_*`) into overlapping tiles.
fn ocr_tiles(r: Rect) -> Vec<Rect> {
    let (w, h) = (r.w.min(OCR_MAX_W), r.h.min(OCR_MAX_H));
    let step = |len: u32, tile: u32| -> Vec<(u32, u32)> {
        let n = len.div_ceil(tile).max(1);
        (0..n)
            .map(|i| {
                let a = (i * len / n).saturating_sub(if i > 0 { OCR_OVERLAP / 2 } else { 0 });
                let b = ((i + 1) * len / n + if i + 1 < n { OCR_OVERLAP / 2 } else { 0 }).min(len);
                (a, b - a)
            })
            .collect()
    };
    let mut out = Vec::new();
    for (y, th) in step(h, OCR_TILE_H) {
        for (x, tw) in step(w, OCR_TILE_W) {
            out.push(Rect {
                x: r.x + x as i32,
                y: r.y + y as i32,
                w: tw,
                h: th,
            });
        }
    }
    out
}

/// A moving frame waiting for the motion to pause.
struct Deferred {
    data: Vec<u8>,
    width: u32,
    height: u32,
    map: Mapping,
}

/// One OCR pass, per window: exe, text, word boxes to blur, rects read.
type WindowText = (WindowId, String, String, Vec<Rect>, Vec<Rect>);

#[derive(Debug, Clone, Copy)]
struct Candidate {
    screen: Rect,
    changed: Instant,
}

/// Add `r` to the OCR candidates (merging overlapping ones).
fn add_candidate(cands: &mut Vec<Candidate>, r: Rect, now: Instant) {
    if r.w < OCR_MIN_W || r.h < OCR_MIN_H {
        return;
    }
    let mut merged = Candidate {
        screen: r,
        changed: now,
    };
    cands.retain(|c| {
        if intersects(c.screen, merged.screen) {
            merged.screen = union(c.screen, merged.screen);
            false
        } else {
            true
        }
    });
    cands.push(merged);
    if cands.len() > OCR_MAX_CANDIDATES {
        cands.remove(0);
    }
}

/// The app's executable name (what app rules and `is_browser` match).
fn exe_name_uncached(pid: i32) -> Option<String> {
    let app = objc2_app_kit::NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?;
    Some(crate::mac::context::exe_name(&app))
}

struct Scan<'a> {
    pipeline: Pipeline,
    shared: &'a Shared,
    tx: Sender<ScanMsg>,
    exe_cache: HashMap<i32, String>,
    pending_map: Option<Mapping>,
    streak: u32,
    last_classify: Instant,
    deferred: Option<Deferred>,
    ocr: Option<VisionOcr>,
    ocr_failed: bool,
    ocr_used: Instant,
    last_ocr: Instant,
    last_ocr_rescan: Instant,
    candidates: Vec<Candidate>,
    crop: FullCrop,
    terms: TermList,
    blur: BlurList,
    /// Our app is in the capture filter's exclude list.
    excluded: bool,
    throttle: u32,
    /// When to rescan after a weak verdict ([`WEAK_RECHECK`]).
    weak_recheck: Option<Instant>,
    /// Rechecks in a row; capped so a lasting borderline picture costs
    /// at most [`WEAK_TRIES`] extra scans.
    weak_tries: u8,
    cpu_at: (Instant, Duration),
    cores: f64,
}

impl<'a> Scan<'a> {
    fn new(pipeline: Pipeline, shared: &'a Shared, tx: Sender<ScanMsg>) -> Self {
        let now = Instant::now();
        Self {
            pipeline,
            shared,
            tx,
            exe_cache: HashMap::new(),
            pending_map: None,
            streak: 0,
            last_classify: now,
            deferred: None,
            ocr: None,
            ocr_failed: false,
            ocr_used: now,
            last_ocr: now,
            last_ocr_rescan: now,
            candidates: Vec::new(),
            crop: FullCrop::default(),
            terms: TermList::builtin(),
            blur: BlurList::builtin(),
            excluded: false,
            throttle: 0,
            weak_recheck: None,
            weak_tries: 0,
            cpu_at: (now, thread_cpu()),
            cores: std::thread::available_parallelism().map_or(4, |n| n.get()) as f64,
        }
    }

    /// `false` = the agent loop is gone.
    fn send(&self, m: ScanMsg) -> bool {
        self.tx.send(m).is_ok()
    }

    fn exe(&mut self, pid: i32) -> String {
        self.exe_cache
            .entry(pid)
            .or_insert_with(|| exe_name_uncached(pid).unwrap_or_default())
            .clone()
    }

    fn interval(&self) -> Duration {
        let battery = self.shared.battery.load(Ordering::Relaxed) as u32;
        let every = SCAN_EVERY * (1 << (battery + self.throttle));
        if self.shared.blur_on.load(Ordering::Relaxed) {
            every.min(BLUR_POLL * (1 << self.throttle))
        } else {
            every
        }
    }

    fn run(mut self, mut scanner: Option<Scanner<SckCapture>>) {
        let mut last_rescan = Instant::now();
        let mut last_house = Instant::now();
        let mut next_game_check: Option<Instant> = None;
        let mut capture_failing = scanner.is_none();
        loop {
            let _pool = crate::mac::LoopPool::push();
            if !self.shared.modes_ready.load(Ordering::Acquire) {
                std::thread::sleep(GAME_TICK);
                continue;
            }
            let t0 = Instant::now();
            let t = Thresholds::for_screen(self.shared.strictness());
            if let Some(game) = self.shared.game() {
                // Game mode: no streams between checks.
                if next_game_check.is_none() {
                    if let Some(sc) = scanner.as_mut() {
                        sc.capture().release();
                    }
                    self.deferred = None;
                    self.candidates.clear();
                    self.pending_map = None;
                }
                let due = *next_game_check.get_or_insert(t0 + GAME_FIRST_CHECK);
                if t0 >= due
                    && let Some(sc) = scanner.as_mut()
                {
                    let covered = self
                        .shared
                        .ocr_windows
                        .lock()
                        .is_ok_and(|v| v.contains(&game.0));
                    next_game_check = Some(
                        t0 + if covered {
                            OCR_RESCAN
                        } else {
                            game_check_every(self.shared.strictness())
                        },
                    );
                    self.shared
                        .stats
                        .game_checks
                        .fetch_add(1, Ordering::Relaxed);
                    let tc = Instant::now();
                    let r = self.game_check(sc.capture(), game, &t);
                    sc.capture().release();
                    if self.shared.verbose.load(Ordering::Relaxed) {
                        eprintln!(
                            "[{}] game check {:.1} ms",
                            crate::now_ms(),
                            tc.elapsed().as_secs_f64() * 1000.0
                        );
                    }
                    match r {
                        Ok((obs, text)) => {
                            if !obs.is_empty() && !self.send(ScanMsg::Pixels(obs)) {
                                return;
                            }
                            if !text.is_empty() && !self.send(ScanMsg::Text(text)) {
                                return;
                            }
                        }
                        Err(e) => eprintln!("blockit-agent: game check: {e}"),
                    }
                }
                self.housekeeping(&mut last_house, scanner.as_mut());
                std::thread::sleep(GAME_TICK);
                continue;
            }
            if next_game_check.take().is_some()
                && let Some(sc) = scanner.as_mut()
            {
                sc.reset(None);
            }
            let Some(sc) = scanner.as_mut() else {
                match new_scanner() {
                    Ok(s) => {
                        scanner = Some(s);
                        self.excluded = false;
                        self.shared.reset.store(false, Ordering::Relaxed);
                        if std::mem::take(&mut capture_failing) {
                            eprintln!("[{}] capture back", crate::now_ms());
                        }
                    }
                    Err(e) => {
                        if !std::mem::replace(&mut capture_failing, true) {
                            eprintln!("blockit-agent: capture: {e}; retrying");
                        }
                        // Waiting for the user to allow it: check slowly.
                        let wait = if matches!(e, PlatformError::AccessDenied(_)) {
                            10
                        } else {
                            2
                        };
                        std::thread::sleep(Duration::from_secs(wait));
                    }
                }
                continue;
            };
            let weak_due = self.weak_recheck.is_some_and(|t| t0 >= t);
            if weak_due {
                self.weak_recheck = None;
            }
            if self.shared.reset.swap(false, Ordering::Relaxed)
                || weak_due
                || (self.shared.rescan.load(Ordering::Relaxed)
                    && last_rescan.elapsed() >= RESCAN_EVERY)
            {
                sc.reset(None);
                last_rescan = Instant::now();
            }
            match self.tick(sc, &t) {
                Ok(true) => {}
                Ok(false) => return,
                Err(e) => {
                    eprintln!("blockit-agent: capture: {e}");
                    std::thread::sleep(Duration::from_secs(1));
                    if matches!(e, PlatformError::Lost(_) | PlatformError::AccessDenied(_)) {
                        scanner = None;
                        capture_failing = true;
                    }
                    continue;
                }
            }
            self.housekeeping(&mut last_house, scanner.as_mut());
            let spent = t0.elapsed();
            let every = self.interval();
            if spent < every {
                std::thread::sleep(every - spent);
            }
        }
    }

    /// One poll of every display. `Ok(false)` = the agent loop is gone.
    fn tick(
        &mut self,
        sc: &mut Scanner<SckCapture>,
        t: &Thresholds,
    ) -> Result<bool, PlatformError> {
        let now = Instant::now();
        let ocr_on = self.shared.ocr.load(Ordering::Relaxed) && !self.ocr_failed;
        let mut obs: Vec<PixelObs> = Vec::new();
        let mut failed = None;
        let mut saw_pixels = false;
        let mut classified = false;
        let had_detector = self.pipeline.detector_loaded().is_some();
        let Self {
            pipeline,
            candidates,
            streak,
            last_classify,
            deferred,
            pending_map,
            shared,
            ..
        } = self;
        let mut scans: Vec<(ScanResult, Mapping)> = Vec::new();
        let watch = shared
            .blur_watch
            .lock()
            .map(|v| v.clone())
            .unwrap_or_default();
        let fast = shared.blur_on.load(Ordering::Relaxed);
        let mut moved: Vec<Rect> = Vec::new();
        sc.poll(Duration::ZERO, |frame, out| {
            if ocr_on {
                for r in &out.regions {
                    add_candidate(candidates, r.screen, now);
                }
            }
            for r in &out.regions {
                if watch.iter().any(|w| intersects(*w, r.screen)) {
                    moved.push(r.screen);
                }
            }
            if !out.pass_pixels() {
                return;
            }
            saw_pixels = true;
            let map = Mapping {
                origin_x: frame.bounds.x,
                origin_y: frame.bounds.y,
                scale: frame.scale,
            };
            let moving = out.changed_fraction() >= MOTION_FRACTION;
            *streak = if moving { *streak + 1 } else { 0 };
            let early = fast && last_classify.elapsed() < SCAN_EVERY;
            if early
                || moving && *streak >= MOTION_STREAK && last_classify.elapsed() < MOTION_MAX_WAIT
            {
                let d = deferred.get_or_insert_with(|| Deferred {
                    data: Vec::new(),
                    width: 0,
                    height: 0,
                    map,
                });
                d.data.clear();
                d.data.extend_from_slice(frame.image.data);
                d.width = frame.image.width;
                d.height = frame.image.height;
                d.map = map;
                shared.stats.deferred.fetch_add(1, Ordering::Relaxed);
                return;
            }
            let mut regions: Vec<Rect> = if deferred.take().is_some() {
                Vec::new()
            } else {
                out.image_regions().map(|r| r.thumb).collect()
            };
            regions.sort_by_key(|r| std::cmp::Reverse(r.area()));
            match pipeline.scan(&frame.image, &regions, t) {
                Ok(s) => {
                    if pipeline.has_pending() {
                        *pending_map = Some(map);
                    }
                    classified = true;
                    scans.push((s, map));
                }
                Err(e) => failed = Some(e.to_string()),
            }
        })?;
        if classified {
            self.last_classify = now;
        }
        if !saw_pixels && let Some(d) = self.deferred.take() {
            self.streak = 0;
            let view = ImageView {
                width: d.width,
                height: d.height,
                stride: d.width * 4,
                format: PixelFormat::Bgra8,
                data: &d.data,
            };
            match self.pipeline.scan(&view, &[], t) {
                Ok(s) => {
                    if self.pipeline.has_pending() {
                        self.pending_map = Some(d.map);
                    }
                    self.last_classify = now;
                    classified = true;
                    scans.push((s, d.map));
                }
                Err(e) => failed = Some(e.to_string()),
            }
        } else if !saw_pixels && let Some(map) = self.pending_map {
            match self.pipeline.scan_pending(t) {
                Ok(Some(s)) => scans.push((s, map)),
                Ok(None) => {}
                Err(e) => failed = Some(e.to_string()),
            }
            if !self.pipeline.has_pending() {
                self.pending_map = None;
            }
        }
        if classified {
            self.shared.stats.classified.fetch_add(1, Ordering::Relaxed);
        }
        if !scans.is_empty() {
            if scans.iter().any(|(s, _)| s.verdict() == CropVerdict::Weak) {
                if self.weak_tries < WEAK_TRIES && self.weak_recheck.is_none() {
                    self.weak_tries += 1;
                    self.weak_recheck = Some(now + WEAK_RECHECK);
                }
            } else {
                self.weak_tries = 0;
            }
        }
        for (s, map) in &scans {
            self.observe(s, *map, t, &mut obs);
        }
        if !had_detector && self.pipeline.detector_loaded().is_some() {
            // One heavy model at a time: an idle Vision engine goes when
            // the detector comes in; then drop the load's buffers.
            if self.ocr.is_some() && self.ocr_used.elapsed() >= HEAVY_YIELD {
                self.ocr = None;
            }
            trim_memory();
        }
        if let Some(e) = failed {
            eprintln!("blockit-agent: scan: {e}");
        }
        if !obs.is_empty() && !self.send(ScanMsg::Pixels(obs)) {
            return Ok(false);
        }
        if !moved.is_empty() && !self.send(ScanMsg::Moved(moved)) {
            return Ok(false);
        }
        if ocr_on {
            let text = self.ocr_tick(sc.capture(), now);
            if !text.is_empty() && !self.send(ScanMsg::Text(text)) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Fold a scan's crops into one observation per window under them.
    fn observe(
        &mut self,
        scan: &ScanResult,
        map: Mapping,
        t: &Thresholds,
        obs: &mut Vec<PixelObs>,
    ) {
        if scan.crops.is_empty() {
            return;
        }
        let wins = windows_z();
        for c in &scan.crops {
            let at = c.boxes.first().copied().unwrap_or(c.crop);
            let (x, y) = centre(map.to_screen(at));
            let Some(w) = window_at(&wins, x, y).copied() else {
                continue;
            };
            let score = t.score(&c.scores);
            let confirmed = c.verdict == CropVerdict::Positive && c.det.is_some();
            let i = match obs.iter().position(|o| o.window == w.id) {
                Some(i) => i,
                None => {
                    obs.push(PixelObs {
                        window: w.id,
                        exe: self.exe(w.pid),
                        verdict: CropVerdict::Clean,
                        score: 0.0,
                        confirmed: false,
                        bounds: w.rect,
                        flags: Vec::new(),
                        clean: Vec::new(),
                    });
                    obs.len() - 1
                }
            };
            let o = &mut obs[i];
            o.verdict = o.verdict.max(c.verdict);
            o.score = o.score.max(score);
            o.confirmed |= confirmed;
            let src = map.to_screen(c.source);
            let pic = crate::images::clip(src, o.bounds).unwrap_or(src);
            if c.verdict == CropVerdict::Clean {
                o.clean.push(pic);
            } else {
                let det = c.det.map(|d| d[t.tier]);
                o.flags.push(crate::images::Flag {
                    rect: pic,
                    verdict: c.verdict,
                    strong: crate::images::is_strong(score, det, c.check),
                    boxes: c.boxes.iter().map(|b| map.to_screen(*b)).collect(),
                });
            }
        }
    }

    /// Game mode: one frame of the game's display, classified whole. The
    /// caller stops the stream right after.
    fn game_check(
        &mut self,
        cap: &mut SckCapture,
        game: WindowId,
        t: &Thresholds,
    ) -> Result<(Vec<PixelObs>, Vec<TextObs>), String> {
        let Some(w) = windows_z().into_iter().find(|w| w.id == game) else {
            return Ok(Default::default());
        };
        let (x, y) = centre(w.rect);
        let Some(id) = cap.monitor_at(x, y) else {
            return Ok(Default::default());
        };
        let mut result = None;
        // A stream takes a moment to start: wait up to ~1 s for a frame.
        for _ in 0..5 {
            if let Some(frame) = cap
                .next_frame(id, Duration::from_millis(200))
                .map_err(|e| e.to_string())?
            {
                let map = Mapping {
                    origin_x: frame.bounds.x,
                    origin_y: frame.bounds.y,
                    scale: frame.scale,
                };
                let s = self
                    .pipeline
                    .scan(&frame.image, &[], t)
                    .map_err(|e| e.to_string())?;
                result = Some((s, map));
                break;
            }
        }
        while self.pipeline.has_pending() {
            if self
                .pipeline
                .scan_pending(t)
                .map_err(|e| e.to_string())?
                .is_none()
            {
                break;
            }
        }
        let mut obs = Vec::new();
        let mut text = Vec::new();
        if let Some((s, map)) = result {
            self.observe(&s, map, t, &mut obs);
            // The model alone never blocks a game: a flagged frame (or a
            // game covered because of text) is read and the text decides.
            let flagged = obs.iter().any(|o| o.verdict != CropVerdict::Clean);
            let covered = self
                .shared
                .ocr_windows
                .lock()
                .is_ok_and(|v| v.contains(&game.0));
            if (flagged || covered) && !self.ocr_failed {
                text = self.ocr_read(cap, vec![(game, w.pid, w.rect)], Instant::now());
            }
        }
        Ok((obs, text))
    }

    /// OCR settled regions (≤ 1 pass per [`OCR_EVERY`]) and re-read
    /// OCR-blocked windows.
    fn ocr_tick(&mut self, cap: &mut SckCapture, now: Instant) -> Vec<TextObs> {
        let every = OCR_EVERY * (1 + self.shared.battery.load(Ordering::Relaxed) as u32);
        let rescan: Vec<u64> = if now.duration_since(self.last_ocr_rescan) >= OCR_RESCAN {
            self.shared
                .ocr_windows
                .lock()
                .map(|v| v.clone())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let settled = now.duration_since(self.last_ocr) >= every
            && self
                .candidates
                .iter()
                .any(|c| now.duration_since(c.changed) >= OCR_SETTLE);
        if !settled && rescan.is_empty() {
            return Vec::new();
        }
        let wins = windows_z();
        let mut jobs: Vec<(WindowId, i32, Rect)> = Vec::new();
        if !rescan.is_empty() {
            self.last_ocr_rescan = now;
            for w in rescan.iter().take(OCR_MAX_REGIONS) {
                if let Some(x) = wins.iter().find(|x| x.id.0 == *w) {
                    jobs.push((x.id, x.pid, x.rect));
                }
            }
        }
        if settled {
            self.last_ocr = now;
            let mut ready: Vec<Candidate> = Vec::new();
            self.candidates.retain(|c| {
                if now.duration_since(c.changed) >= OCR_SETTLE {
                    ready.push(*c);
                    false
                } else {
                    true
                }
            });
            ready.sort_by_key(|c| std::cmp::Reverse(c.screen.area()));
            for c in ready {
                if jobs.len() >= OCR_MAX_REGIONS * 2 {
                    break;
                }
                let (x, y) = centre(c.screen);
                let Some(w) = window_at(&wins, x, y) else {
                    continue;
                };
                if jobs.iter().any(|j| j.0 == w.id && rescan.contains(&w.id.0)) {
                    continue;
                }
                // Only the part of the region inside its window.
                let Some(r) = crate::images::clip(c.screen, w.rect) else {
                    continue;
                };
                jobs.push((w.id, w.pid, r));
            }
        }
        jobs.truncate(OCR_MAX_REGIONS + rescan.len().min(OCR_MAX_REGIONS));
        self.ocr_read(cap, jobs, now)
    }

    /// OCR these (window, pid, screen rect) regions and score the text per
    /// window.
    fn ocr_read(
        &mut self,
        cap: &mut SckCapture,
        jobs: Vec<(WindowId, i32, Rect)>,
        now: Instant,
    ) -> Vec<TextObs> {
        let mut out = Vec::new();
        let mut texts: Vec<WindowText> = Vec::new();
        let mut regions = 0;
        let mut tiles_left = OCR_MAX_TILES;
        // The engine just loaded: drop its load-time buffers after the pass.
        let mut fresh = false;
        let jobs: Vec<(WindowId, i32, Rect)> = jobs
            .into_iter()
            .flat_map(|(id, pid, r)| ocr_tiles(r).into_iter().map(move |t| (id, pid, t)))
            .collect();
        let mut counted: Vec<Rect> = Vec::new();
        for (id, pid, rect) in jobs {
            if tiles_left == 0 {
                break;
            }
            let exe = self.exe(pid);
            if is_browser(&exe) {
                continue; // URL + accessibility text cover browsers
            }
            match cap.read_full(rect, OCR_READ_W, OCR_READ_H, &mut self.crop) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(e) => {
                    eprintln!("blockit-agent: ocr readback: {e}");
                    continue;
                }
            }
            if self.crop.width == 0 || self.crop.height == 0 {
                continue;
            }
            if self.ocr.is_none() {
                self.pipeline.trim(HEAVY_YIELD);
                match VisionOcr::new(true) {
                    Ok(o) => {
                        self.ocr = Some(o);
                        fresh = true;
                    }
                    Err(e) => {
                        eprintln!("blockit-agent: OCR off: {e}");
                        self.ocr_failed = true;
                        return out;
                    }
                }
            }
            let Some(ocr) = self.ocr.as_mut() else {
                return out;
            };
            self.ocr_used = now;
            tiles_left -= 1;
            if !counted.iter().any(|c| intersects(*c, rect)) {
                regions += 1;
            }
            counted.push(rect);
            let view = ImageView {
                width: self.crop.width,
                height: self.crop.height,
                stride: self.crop.width * 4,
                format: PixelFormat::Bgra8,
                data: &self.crop.data,
            };
            let lines = match ocr.recognize(view) {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("blockit-agent: ocr: {e}");
                    continue;
                }
            };
            let entry = match texts.iter_mut().position(|t| t.0 == id) {
                Some(i) => &mut texts[i],
                None => {
                    texts.push((id, exe, String::new(), Vec::new(), Vec::new()));
                    texts.last_mut().expect("just pushed")
                }
            };
            // Crop pixels → screen points.
            let origin = self.crop.screen;
            let sx = origin.w as f64 / self.crop.width as f64;
            let sy = origin.h as f64 / self.crop.height as f64;
            entry.4.push(origin);
            for l in lines {
                entry.2.push_str(&l.text);
                entry.2.push('\n');
                for w in l.words.iter().filter(|w| self.blur.is_blurred(&w.text)) {
                    entry.3.push(Rect {
                        x: origin.x + (w.bounds.x as f64 * sx).floor() as i32,
                        y: origin.y + (w.bounds.y as f64 * sy).floor() as i32,
                        w: (w.bounds.w as f64 * sx).ceil() as u32,
                        h: (w.bounds.h as f64 * sy).ceil() as u32,
                    });
                }
            }
        }
        if regions > 0 {
            self.shared.stats.ocr_passes.fetch_add(1, Ordering::Relaxed);
            self.shared
                .stats
                .ocr_regions
                .fetch_add(regions as u64, Ordering::Relaxed);
        }
        let strictness = self.shared.strictness();
        for (window, exe, text, words, read) in texts {
            let s = self.terms.score(&text);
            let d = decide(&self.terms, &self.blur, &text, strictness);
            out.push(TextObs {
                window,
                exe,
                explicit: matches!(d, TextDecision::Block(_)),
                score: s.explicit_score().max(s.suggestive_score()),
                blur: if d == TextDecision::Blur {
                    words
                } else {
                    Vec::new()
                },
                read,
            });
        }
        // No pixels kept between passes.
        self.crop.data = Vec::new();
        if fresh {
            trim_memory();
        }
        out
    }

    /// Every ~10 s: free idle models, self-throttle, caches, and keep our
    /// own windows out of the capture once the overlay shows one.
    fn housekeeping(&mut self, last: &mut Instant, scanner: Option<&mut Scanner<SckCapture>>) {
        if last.elapsed() < Duration::from_secs(10) {
            return;
        }
        *last = Instant::now();
        let mut trim = self.pipeline.trim(DETECTOR_IDLE);
        if self.ocr.is_some() && self.ocr_used.elapsed() >= OCR_IDLE {
            self.ocr = None;
            trim = true;
        }
        if trim {
            trim_memory();
        }
        if self.exe_cache.len() > 256 {
            self.exe_cache.clear();
        }
        // ScreenCaptureKit only lists apps that have a window, so our app
        // can be put in the filter only once a cover is up (sharingType =
        // none keeps it out meanwhile).
        let up = self.shared.covers_up.load(Ordering::Relaxed);
        if up
            && !self.excluded
            && let Some(sc) = scanner
        {
            match sc.capture().exclude_own_windows(true) {
                Ok(()) => self.excluded = true,
                Err(e) => eprintln!("blockit-agent: capture filter: {e}"),
            }
        }
        let (at, cpu0) = self.cpu_at;
        if at.elapsed() >= THROTTLE_WINDOW {
            let cpu = thread_cpu();
            let share = (cpu - cpu0).as_secs_f64() / at.elapsed().as_secs_f64() / self.cores;
            if share > THROTTLE_HIGH && self.throttle < 2 {
                self.throttle += 1;
            } else if share < THROTTLE_LOW && self.throttle > 0 {
                self.throttle -= 1;
            }
            self.shared
                .stats
                .throttle
                .store(self.throttle as u8, Ordering::Relaxed);
            self.cpu_at = (Instant::now(), cpu);
        }
    }
}

// IOKit power sources: are we running on battery?
#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPSCopyPowerSourcesInfo() -> *const std::ffi::c_void;
    fn IOPSGetProvidingPowerSourceType(blob: *const std::ffi::c_void) -> *const std::ffi::c_void;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const std::ffi::c_void);
}

/// Running on battery power (a laptop unplugged).
pub fn on_battery() -> bool {
    // SAFETY: Copy → we release it; Get → borrowed CFString valid while
    // the blob lives, read as NSString (toll-free bridged).
    unsafe {
        let blob = IOPSCopyPowerSourcesInfo();
        if blob.is_null() {
            return false;
        }
        let ty = IOPSGetProvidingPowerSourceType(blob);
        let battery = !ty.is_null() && (*ty.cast::<NSString>()).to_string() == "Battery Power";
        CFRelease(blob);
        battery
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, w: u32, h: u32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn ocr_tiles_cover_with_overlap() {
        assert_eq!(ocr_tiles(r(5, 5, 400, 100)), vec![r(5, 5, 400, 100)]);
        let t = ocr_tiles(r(0, 0, 1280, 720));
        assert_eq!(t.len(), 4, "2 across × 2 down");
        let right = t.iter().map(|x| x.x + x.w as i32).max().unwrap();
        let bottom = t.iter().map(|x| x.y + x.h as i32).max().unwrap();
        assert_eq!((right, bottom), (1280, 720));
        assert_eq!(t[1].x, 640 - OCR_OVERLAP as i32 / 2);
        // Capped: a huge region reads its first OCR_MAX_W × OCR_MAX_H only.
        let big = ocr_tiles(r(0, 0, 5000, 3000));
        assert!(big.iter().all(|x| x.x + x.w as i32 <= OCR_MAX_W as i32));
        // Every tile fits the read-back cap on a 2× display.
        assert!(
            big.iter()
                .all(|x| x.w * 2 <= OCR_READ_W && x.h * 2 <= OCR_READ_H)
        );
    }

    #[test]
    fn ocr_candidates_merge_and_skip_tiny() {
        let t0 = Instant::now();
        let mut c = Vec::new();
        add_candidate(&mut c, r(0, 0, 10, 10), t0);
        assert!(c.is_empty());
        add_candidate(&mut c, r(0, 0, 100, 20), t0);
        add_candidate(&mut c, r(500, 500, 100, 20), t0);
        let t1 = t0 + Duration::from_millis(300);
        add_candidate(&mut c, r(50, 10, 100, 40), t1);
        assert_eq!(c.len(), 2);
        let m = c.iter().find(|x| x.screen.x == 0).unwrap();
        assert_eq!((m.screen.w, m.screen.h), (150, 50));
        assert_eq!(m.changed, t1);
    }

    #[test]
    fn thread_cpu_moves() {
        let a = thread_cpu();
        let mut x = 0u64;
        for i in 0..5_000_000u64 {
            x = x.wrapping_mul(31).wrapping_add(i);
        }
        std::hint::black_box(x);
        assert!(thread_cpu() > a);
    }
}
