//! Scan thread: DXGI capture → change gate → tiling → classifier →
//! detector (flagged crops only) → one observation per window, posted to the
//! watcher thread ([`WM_APP_PIXELS`]), where [`crate::agent::Agent::on_pixels`]
//! votes and decides. The same thread reads text in settled screen regions
//! with Windows OCR ([`crate::agent::Agent::on_ocr`]).
//!
//! Runs next to the watcher thread so a slow inference never delays focus
//! events or the overlay. Polls every [`SCAN_EVERY`]; a frame is only
//! classified when the gate saw an image-shaped change. While a window is
//! covered because of pixels, the agent asks for a full rescan every
//! [`RESCAN_EVERY`] so it notices when the image is gone.
//!
//! Budget rules (S7):
//! - **Motion**: while most of a screen keeps changing (a scrolling feed, a
//!   video, a windowed game) frames are not classified one by one; the
//!   latest is classified once the motion pauses, or every
//!   [`MOTION_MAX_WAIT`] if it never does.
//! - **Game mode** ([`Shared::set_game`]): capture is released entirely
//!   (duplication can stop a fullscreen game from using independent flip)
//!   and only one frame of the game's monitor is taken every
//!   [`crate::game::game_check_every`].
//! - **Battery mode** doubles the poll interval; **self-throttle** doubles
//!   it again (up to 4×) while the thread's own CPU use is over budget.
//! - **OCR**: regions that changed and then stayed still for [`OCR_SETTLE`],
//!   ≤ 1 pass per [`OCR_EVERY`], ≤ [`OCR_MAX_REGIONS`] regions, full-res
//!   pixels read back for those rects only, browsers skipped (URL + UIA
//!   text cover them), engine loaded lazily and freed after [`OCR_IDLE`].

use crate::agent::{PixelObs, TextObs};
use crate::game::game_check_every;
use crate::win::context::exe_name_uncached;
use crate::win::ocr::WinOcr;
use blockit_capture::gate::Mapping;
use blockit_capture::win::{DxgiCapture, DxgiOptions, FullCrop};
use blockit_capture::{GateConfig, Scanner};
use blockit_core::config::Strictness;
use blockit_core::platform::{
    ImageView, PixelFormat, PlatformError, Rect, ScreenCapture, WindowId,
};
use blockit_detect::blur::{BlurList, TextDecision, decide};
use blockit_detect::context::is_browser;
use blockit_detect::image::{CropVerdict, Device, ModelPaths, Pipeline, ScanResult, Thresholds};
use blockit_detect::text::TermList;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThread, GetThreadTimes};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, PostThreadMessageW, WM_APP, WS_EX_TRANSPARENT,
};
use windows::core::BOOL;

/// Posted to the watcher thread when observations are waiting.
pub const WM_APP_PIXELS: u32 = WM_APP + 3;
pub const SCAN_EVERY: Duration = Duration::from_millis(500);
pub const RESCAN_EVERY: Duration = Duration::from_millis(1000);
/// Drop the detector from memory after this long unused.
const DETECTOR_IDLE: Duration = Duration::from_secs(60);
/// The detector and the OCR engine are the two big lazy loads. Before one
/// loads, the other is freed if unused this long (S8 measured 64-68 MB
/// peaks with both resident next to the classifier and a card).
const HEAVY_YIELD: Duration = Duration::from_secs(5);
/// A frame where at least this share of the gate cells changed is "moving".
const MOTION_FRACTION: f32 = 0.25;
/// Moving frames in a row before classification waits for a pause.
const MOTION_STREAK: u32 = 2;
/// Longest wait for a pause: constant motion is still classified this often.
pub const MOTION_MAX_WAIT: Duration = Duration::from_millis(2000);
/// Game mode: how often to look whether game mode is still on.
const GAME_TICK: Duration = Duration::from_millis(250);
/// Game mode: first one-frame check this long after the game came in front.
const GAME_FIRST_CHECK: Duration = Duration::from_secs(3);
/// A changed region is OCR'd once it has been still this long.
pub const OCR_SETTLE: Duration = Duration::from_millis(1000);
pub const OCR_EVERY: Duration = Duration::from_millis(1000);
pub const OCR_MAX_REGIONS: usize = 3;
/// Re-read OCR-blocked windows this often (to notice the text is gone).
const OCR_RESCAN: Duration = Duration::from_millis(2000);
/// Free the OCR engine after this long unused.
const OCR_IDLE: Duration = Duration::from_secs(20);
/// Biggest rect OCR reads per region (full-res screen px), in tiles of
/// at most `OCR_TILE_*` that overlap by `OCR_OVERLAP` (so a line cut by one
/// tile edge is whole in the next), at most `OCR_MAX_TILES` per pass.
const OCR_MAX_W: u32 = 1920;
const OCR_MAX_H: u32 = 1080;
const OCR_TILE_W: u32 = 960;
const OCR_TILE_H: u32 = 540;
const OCR_OVERLAP: u32 = 32;
const OCR_MAX_TILES: usize = 8;
/// OCR candidates smaller than this (screen px) hold no readable line.
const OCR_MIN_W: u32 = 40;
const OCR_MIN_H: u32 = 14;
const OCR_MAX_CANDIDATES: usize = 24;
/// Self-throttle: share of *all* cores the scan thread may use, measured
/// over [`THROTTLE_WINDOW`]. Over `HIGH` the interval doubles (up to 4×),
/// under `LOW` it halves again.
const THROTTLE_HIGH: f64 = 0.006;
const THROTTLE_LOW: f64 = 0.003;
const THROTTLE_WINDOW: Duration = Duration::from_secs(20);
/// S16b: poll interval while word boxes are up, so a scroll hides them
/// within ~one frame batch instead of half a second.
pub const BLUR_POLL: Duration = Duration::from_millis(120);
/// S16b: a region where boxes just went is OCR'd again once still this
/// long (not [`OCR_SETTLE`]), so words come back quickly after a scroll.
const BLUR_SETTLE: Duration = Duration::from_millis(350);
/// S16b: "hot" (boxes just went) for this long after a change.
const BLUR_HOT: Duration = Duration::from_secs(4);
/// S16b stream mode: box windows are visible to capture, so showing or
/// hiding one is itself a screen change. Changes inside boxes that were
/// toggled this recently are ours, not motion. Gate regions are whole
/// cells (32 screen px at the usual 1/2 downscale), so a box's own change
/// can stick out up to one cell past it on every side: grow by more than
/// that (24 px was too little and made boxes flash in stream mode: our own
/// box counted as motion, hid itself, came back, and so on).
const BLUR_SELF: Duration = Duration::from_millis(700);
const BLUR_SELF_GROW: i32 = 40;

/// Messages to the watcher thread.
#[derive(Debug)]
pub enum ScanMsg {
    Pixels(Vec<PixelObs>),
    Text(Vec<TextObs>),
    /// S16b: the screen changed in these regions (screen rects) under a word
    /// box or in the watched browser window.
    Moved(Vec<Rect>),
    /// S16d dev mode: a saved frame (plain, unsealed; the service seals it).
    DevFrame(Vec<u8>),
}

/// S16d dev mode: a frame to save after "This is wrong".
#[derive(Debug)]
pub struct DevGrab {
    /// When the user clicked (the scan thread waits [`DEV_GRAB_WAIT`]).
    pub at: Instant,
    /// The window, in screen px.
    pub window: Rect,
    /// Filled in by the watcher; size, window and crops by the scan thread.
    pub meta: blockit_core::dev::DevMeta,
}

/// Let the card go (and a new frame arrive) before taking the screen.
const DEV_GRAB_WAIT: Duration = Duration::from_millis(300);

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

fn dev_crop(c: &blockit_detect::image::model::CropResult) -> blockit_core::dev::DevCrop {
    let s = c.scores;
    blockit_core::dev::DevCrop {
        rect: [c.crop.x, c.crop.y, c.crop.w as i32, c.crop.h as i32],
        classes: [s.drawings, s.hentai, s.neutral, s.porn, s.sexy],
        det: c.det,
        check: c.check,
        verdict: match c.verdict {
            CropVerdict::Clean => 0,
            CropVerdict::Weak => 1,
            CropVerdict::Positive => 2,
        },
    }
}

/// State shared between the watcher (writer) and the scan thread (reader).
#[derive(Debug, Default)]
pub struct Shared {
    strictness: AtomicU8,
    /// Keep rescanning (something is covered because of pixels).
    pub rescan: AtomicBool,
    /// Scan the next frame in full (after a verdict change).
    pub reset: AtomicBool,
    /// Game window in front (game mode), 0 = none.
    game: AtomicU64,
    /// The watcher has worked out the modes (game/stream/battery) once.
    /// Until then the scan thread takes no frames: an agent started (or
    /// restarted by the service's watchdog) while a game is in front must
    /// not scan the game at full rate before game mode is known.
    modes_ready: AtomicBool,
    pub battery: AtomicBool,
    /// `--verbose`: log each game check (time + duration) for lining up
    /// with frame-time traces.
    pub verbose: AtomicBool,
    pub ocr: AtomicBool,
    /// Windows covered because of OCR text (re-read to see it go).
    pub ocr_windows: Mutex<Vec<u64>>,
    /// S16b: screen areas to report changes in ([`ScanMsg::Moved`]).
    pub blur_watch: Mutex<Vec<Rect>>,
    /// S16b: word boxes are up (poll every [`BLUR_POLL`]).
    pub blur_on: AtomicBool,
    /// S16b stream mode: box rects shown/hidden last, and when.
    pub blur_toggled: Mutex<(Option<Instant>, Vec<Rect>)>,
    /// Stream mode (our windows are visible to capture).
    pub stream: AtomicBool,
    /// S16d: one pending dev frame grab.
    pub dev_grab: Mutex<Option<DevGrab>>,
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
    pub gpu: bool,
    pub int8: bool,
    /// Load the detector now instead of on the first flagged crop (to
    /// measure peak RAM).
    pub eager_detector: bool,
    pub ocr: bool,
}

/// Load the models and start scanning. Errors (no models, no runtime) come
/// back before the thread starts, so the caller can log and carry on without
/// pixels (context checks still work).
pub fn start(main_tid: u32, opts: Options, strictness: Strictness) -> Result<PixelThread, String> {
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
            // Below normal: model loads and scans never compete with a game
            // or the encoder for a core (Windows still boosts a starved
            // thread, so scanning never stops for good).
            // SAFETY: pseudo handle for this thread.
            unsafe {
                use windows::Win32::System::Threading::{
                    SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
                };
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
            let dev = Device {
                gpu: opts.gpu,
                threads: 1,
                low_memory: !opts.gpu,
            };
            let pipeline = match Pipeline::load(&paths, dev, true, opts.eager_detector) {
                Ok(p) => p,
                Err(e) => {
                    let _ = ready_tx.send(Err(e.to_string()));
                    return;
                }
            };
            // Capture can be refused for a while (access denied at logon,
            // while the secure desktop is up): start anyway, `run` retries.
            let scanner = match new_scanner() {
                Ok(s) => Some(s),
                Err(e) => {
                    eprintln!("blockit-agent: capture: {e}; retrying");
                    None
                }
            };
            let _ = ready_tx.send(Ok(pipeline.classifier.on_gpu));
            super::trim_working_set();
            Scan::new(pipeline, &sh, tx, main_tid).run(scanner);
        })
        .map_err(|e| e.to_string())?;
    match ready_rx.recv() {
        Ok(Ok(gpu)) => {
            eprintln!(
                "blockit-agent: pixel scan on ({}, {})",
                if gpu { "DirectML" } else { "CPU" },
                if opts.int8 { "int8 if present" } else { "fp32" }
            );
            Ok(PixelThread { rx, shared })
        }
        Ok(Err(e)) => Err(e),
        Err(_) => Err("scan thread died".into()),
    }
}

fn new_scanner() -> Result<Scanner<DxgiCapture>, PlatformError> {
    Scanner::new(
        DxgiCapture::new(DxgiOptions::default())?,
        GateConfig::default(),
    )
}

/// A visible top-level window (z-order snapshot).
struct Win {
    hwnd: HWND,
    rect: RECT,
    pid: u32,
}

unsafe extern "system" fn enum_cb(hwnd: HWND, lp: LPARAM) -> BOOL {
    // SAFETY: lp is the &mut Vec<Win> passed by `windows_z` for this call.
    let (out, own) = unsafe { &mut *(lp.0 as *mut (Vec<Win>, u32)) };
    // SAFETY: plain queries on a window handle from EnumWindows.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return true.into();
        }
        if GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT.0 != 0 {
            return true.into(); // click-through overlays (ours, game overlays)
        }
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
            return true.into();
        }
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == *own {
            return true.into();
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_ok()
            && rect.right > rect.left
            && rect.bottom > rect.top
        {
            out.push(Win { hwnd, rect, pid });
        }
    }
    true.into()
}

/// Visible top-level windows, topmost first.
fn windows_z() -> Vec<Win> {
    // SAFETY: no arguments.
    let own = unsafe { GetCurrentProcessId() };
    let mut st: (Vec<Win>, u32) = (Vec::new(), own);
    // SAFETY: the callback only runs during this call; st outlives it.
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut st as *mut _ as isize));
    }
    st.0
}

fn window_at(wins: &[Win], x: i32, y: i32) -> Option<&Win> {
    wins.iter()
        .find(|w| x >= w.rect.left && x < w.rect.right && y >= w.rect.top && y < w.rect.bottom)
}

fn centre(r: Rect) -> (i32, i32) {
    (r.x + r.w as i32 / 2, r.y + r.h as i32 / 2)
}

fn window_rect(hwnd: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    // SAFETY: out-pointer to a local.
    unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
    (r.right > r.left && r.bottom > r.top).then(|| Rect {
        x: r.left,
        y: r.top,
        w: (r.right - r.left) as u32,
        h: (r.bottom - r.top) as u32,
    })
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

/// `a` lies wholly inside `b`.
fn inside(a: Rect, b: Rect) -> bool {
    a.x >= b.x
        && a.y >= b.y
        && a.x + a.w as i32 <= b.x + b.w as i32
        && a.y + a.h as i32 <= b.y + b.h as i32
}

fn grow(r: Rect, by: i32) -> Rect {
    Rect {
        x: r.x - by,
        y: r.y - by,
        w: r.w + 2 * by as u32,
        h: r.h + 2 * by as u32,
    }
}

/// Cut an OCR region (capped at `OCR_MAX_*`) into overlapping tiles.
fn ocr_tiles(r: Rect) -> Vec<Rect> {
    let (w, h) = (r.w.min(OCR_MAX_W), r.h.min(OCR_MAX_H));
    // Even split into ceil(len / tile) parts, each grown by half the
    // overlap at inner edges.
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

/// CPU time of the calling thread (kernel + user).
fn thread_cpu() -> Duration {
    let (mut c, mut e, mut k, mut u) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: pseudo handle for this thread; out-pointers to locals.
    if unsafe { GetThreadTimes(GetCurrentThread(), &mut c, &mut e, &mut k, &mut u) }.is_err() {
        return Duration::ZERO;
    }
    let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    Duration::from_nanos((t(k) + t(u)) * 100)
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

/// A changed screen region waiting to be still long enough for OCR.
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

struct Scan<'a> {
    pipeline: Pipeline,
    shared: &'a Shared,
    tx: Sender<ScanMsg>,
    main_tid: u32,
    exe_cache: HashMap<u32, String>,
    pending_map: Option<Mapping>,
    // Motion.
    streak: u32,
    last_classify: Instant,
    deferred: Option<Deferred>,
    // OCR.
    ocr: Option<WinOcr>,
    ocr_failed: bool,
    ocr_used: Instant,
    last_ocr: Instant,
    last_ocr_rescan: Instant,
    candidates: Vec<Candidate>,
    crop: FullCrop,
    terms: TermList,
    blur: BlurList,
    /// S16b: regions where boxes were just hidden by a change (re-read fast).
    hot: Vec<(Rect, Instant)>,
    // Budget.
    throttle: u32,
    cpu_at: (Instant, Duration),
    cores: f64,
}

impl<'a> Scan<'a> {
    fn new(pipeline: Pipeline, shared: &'a Shared, tx: Sender<ScanMsg>, main_tid: u32) -> Self {
        let now = Instant::now();
        Self {
            pipeline,
            shared,
            tx,
            main_tid,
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
            hot: Vec::new(),
            throttle: 0,
            cpu_at: (now, thread_cpu()),
            cores: std::thread::available_parallelism().map_or(4, |n| n.get()) as f64,
        }
    }

    fn send(&self, m: ScanMsg) -> bool {
        if self.tx.send(m).is_err() {
            return false; // watcher gone
        }
        // SAFETY: posting a plain message to the watcher thread's queue.
        unsafe {
            let _ = PostThreadMessageW(self.main_tid, WM_APP_PIXELS, WPARAM(0), LPARAM(0));
        }
        true
    }

    fn exe(&mut self, pid: u32) -> String {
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

    fn run(mut self, mut scanner: Option<Scanner<DxgiCapture>>) {
        let mut last_rescan = Instant::now();
        let mut last_trim = Instant::now();
        let mut next_game_check: Option<Instant> = None;
        // Log a capture failure once per run of failures, not every second.
        let mut capture_failing = scanner.is_none();
        loop {
            if !self.shared.modes_ready.load(Ordering::Acquire) {
                std::thread::sleep(GAME_TICK);
                continue;
            }
            let t0 = Instant::now();
            let t = Thresholds::for_screen(self.shared.strictness());
            if let Some(game) = self.shared.game() {
                if self.take_dev_grab(false).is_some() {
                    eprintln!("[{}] dev frame skipped: game mode", crate::now_ms());
                }
                // Game mode: no duplication at all between checks (the
                // device and textures stay, so a check costs no new RAM).
                if next_game_check.is_none() {
                    if let Some(sc) = scanner.as_mut() {
                        sc.capture().release();
                    }
                    self.deferred = None;
                    self.candidates.clear();
                    self.pending_map = None;
                    super::trim_working_set();
                }
                let due = *next_game_check.get_or_insert(t0 + GAME_FIRST_CHECK);
                if t0 >= due
                    && let Some(sc) = scanner.as_mut()
                {
                    // Covered because of text: re-read soon, so the card
                    // goes once the text is gone (not 2 × 20 s later).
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
                    let had_heavy = heavy_loaded(&self.pipeline);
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
                    if heavy_loaded(&self.pipeline) > had_heavy {
                        super::trim_working_set();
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
                self.housekeeping(&mut last_trim);
                std::thread::sleep(GAME_TICK);
                continue;
            }
            if next_game_check.take().is_some()
                && let Some(sc) = scanner.as_mut()
            {
                sc.reset(None); // back from a game: look at everything
            }
            let Some(sc) = scanner.as_mut() else {
                match new_scanner() {
                    Ok(s) => {
                        scanner = Some(s);
                        self.shared.reset.store(false, Ordering::Relaxed);
                        if std::mem::take(&mut capture_failing) {
                            eprintln!("[{}] capture back", crate::now_ms());
                        }
                    }
                    Err(e) => {
                        if !std::mem::replace(&mut capture_failing, true) {
                            eprintln!("blockit-agent: capture: {e}; retrying");
                        }
                        std::thread::sleep(Duration::from_secs(1));
                    }
                }
                continue;
            };
            if self.shared.reset.swap(false, Ordering::Relaxed)
                || (self.shared.rescan.load(Ordering::Relaxed)
                    && last_rescan.elapsed() >= RESCAN_EVERY)
            {
                sc.reset(None);
                last_rescan = Instant::now();
            }
            if let Some(g) = self.take_dev_grab(true)
                && let Some(plain) = self.dev_frame(sc.capture(), g, &t)
                && !self.send(ScanMsg::DevFrame(plain))
            {
                return;
            }
            match self.tick(sc, &t) {
                Ok(true) => {}
                Ok(false) => return,
                Err(e) => {
                    eprintln!("blockit-agent: capture: {e}");
                    std::thread::sleep(Duration::from_secs(1));
                    if matches!(e, PlatformError::Lost(_) | PlatformError::AccessDenied(_)) {
                        scanner = new_scanner().ok();
                    }
                    continue;
                }
            }
            self.housekeeping(&mut last_trim);
            let spent = t0.elapsed();
            let every = self.interval();
            if spent < every {
                std::thread::sleep(every - spent);
            }
        }
    }

    /// S16d: the pending grab (only once it has waited, if `ready`).
    fn take_dev_grab(&self, ready: bool) -> Option<DevGrab> {
        let mut g = self.shared.dev_grab.lock().ok()?;
        if ready && g.as_ref()?.at.elapsed() < DEV_GRAB_WAIT {
            return None;
        }
        g.take()
    }

    /// S16d: the last frame of the monitor most under the window, scanned
    /// again for its scores, packed for the service. Only ever after the
    /// user said a block was wrong.
    fn dev_frame(&mut self, cap: &DxgiCapture, g: DevGrab, t: &Thresholds) -> Option<Vec<u8>> {
        let overlap = |b: Rect| {
            let x0 = b.x.max(g.window.x);
            let y0 = b.y.max(g.window.y);
            let x1 = (b.x + b.w as i32).min(g.window.x + g.window.w as i32);
            let y1 = (b.y + b.h as i32).min(g.window.y + g.window.h as i32);
            i64::from((x1 - x0).max(0)) * i64::from((y1 - y0).max(0))
        };
        let (mon, _) = cap.monitor_bounds().into_iter().max_by_key(|(_, b)| overlap(*b))?;
        let Some((w, h, data, map)) = cap.last_thumb(mon) else {
            eprintln!("[{}] dev frame skipped: no frame yet", crate::now_ms());
            return None;
        };
        let view = ImageView {
            width: w,
            height: h,
            stride: w * 4,
            format: PixelFormat::Bgra8,
            data: &data,
        };
        let crops = match self.pipeline.scan(&view, &[], t) {
            Ok(s) => {
                if self.pipeline.has_pending() {
                    self.pending_map = Some(map);
                }
                s.crops.iter().map(dev_crop).collect()
            }
            Err(e) => {
                eprintln!("blockit-agent: dev scan: {e}");
                Vec::new()
            }
        };
        let sx = |v: i32, o: i32| ((v - o) as f32 * map.scale).round() as i32;
        let (x0, y0) = (
            sx(g.window.x, map.origin_x).clamp(0, w as i32),
            sx(g.window.y, map.origin_y).clamp(0, h as i32),
        );
        let (x1, y1) = (
            sx(g.window.x + g.window.w as i32, map.origin_x).clamp(0, w as i32),
            sx(g.window.y + g.window.h as i32, map.origin_y).clamp(0, h as i32),
        );
        let meta = blockit_core::dev::DevMeta {
            width: w,
            height: h,
            window: Some([x0, y0, x1 - x0, y1 - y0]),
            crops,
            ..g.meta
        };
        // S16d safety rule: a strong block keeps its numbers, never pixels.
        let levels = blockit_core::dev::StrongLevels {
            sure: t.sure,
            detector: t.detector,
            tier: t.tier,
        };
        let meta = if blockit_core::dev::is_strong(&meta, &levels) {
            eprintln!("[{}] dev frame: strong block, numbers only", crate::now_ms());
            blockit_core::dev::numbers_only(meta)
        } else {
            meta
        };
        match blockit_core::dev::encode_plain(&meta, &data, w as usize * 4) {
            Ok(p) => Some(p),
            Err(e) => {
                eprintln!("blockit-agent: dev frame: {e}");
                None
            }
        }
    }

    /// One poll of every monitor. `Ok(false)` = the watcher is gone.
    fn tick(
        &mut self,
        sc: &mut Scanner<DxgiCapture>,
        t: &Thresholds,
    ) -> Result<bool, PlatformError> {
        let now = Instant::now();
        let ocr_on = self.shared.ocr.load(Ordering::Relaxed) && !self.ocr_failed;
        let mut obs: Vec<PixelObs> = Vec::new();
        let mut failed = None;
        let had_heavy = heavy_loaded(&self.pipeline);
        let mut saw_pixels = false;
        let mut classified = false;
        // Split borrows for the poll callback.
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
        let own = if shared.stream.load(Ordering::Relaxed) {
            shared
                .blur_toggled
                .lock()
                .ok()
                .filter(|t| t.0.is_some_and(|at| at.elapsed() < BLUR_SELF))
                .map(|t| t.1.clone())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut moved: Vec<Rect> = Vec::new();
        sc.poll(Duration::ZERO, |frame, out| {
            if ocr_on {
                for r in &out.regions {
                    add_candidate(candidates, r.screen, now);
                }
            }
            for r in &out.regions {
                let ours = own
                    .iter()
                    .any(|b| inside(r.screen, grow(*b, BLUR_SELF_GROW)));
                if !ours && watch.iter().any(|w| intersects(*w, r.screen)) {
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
            // Fast polling for word boxes must not classify faster than
            // usual: a change within SCAN_EVERY of the last classification
            // waits like motion does (its frame is classified whole later).
            let early = fast && last_classify.elapsed() < SCAN_EVERY;
            if early
                || moving && *streak >= MOTION_STREAK && last_classify.elapsed() < MOTION_MAX_WAIT
            {
                // Keep the latest moving frame; classify it when motion pauses.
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
            // After deferred motion, look at the whole (now still) frame.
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
        // Motion paused (nothing image-shaped changed this poll): classify
        // the last moving frame in full.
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
            // Nothing new on screen: classify crops the last scan had no
            // room for (a still feed page with many thumbnails).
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
        for (s, map) in &scans {
            self.observe(s, *map, t, &mut obs);
        }
        if heavy_loaded(&self.pipeline) > had_heavy {
            // One heavy model at a time (see `HEAVY_YIELD`): an idle OCR
            // engine goes when the detector comes in; it reloads lazily.
            if self.ocr.is_some() && self.ocr_used.elapsed() >= HEAVY_YIELD {
                self.ocr = None;
            }
            super::trim_working_set(); // drop the detector's load-time pages
        }
        if let Some(e) = failed {
            eprintln!("blockit-agent: scan: {e}");
        }
        if !obs.is_empty() && !self.send(ScanMsg::Pixels(obs)) {
            return Ok(false);
        }
        if !moved.is_empty() {
            for r in &moved {
                self.hot.retain(|(h, _)| !intersects(*h, *r));
                self.hot.push((*r, now));
            }
            if !self.send(ScanMsg::Moved(moved)) {
                return Ok(false);
            }
        }
        self.hot
            .retain(|(_, at)| now.duration_since(*at) < BLUR_HOT);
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
            // Where the explicit part is, if the detector found it.
            let at = c.boxes.first().copied().unwrap_or(c.crop);
            let (x, y) = centre(map.to_screen(at));
            let Some(w) = window_at(&wins, x, y) else {
                continue;
            };
            let id = WindowId(w.hwnd.0 as usize as u64);
            let score = t.score(&c.scores);
            let confirmed = c.verdict == CropVerdict::Positive && c.det.is_some();
            let i = match obs.iter().position(|o| o.window == id) {
                Some(i) => i,
                None => {
                    obs.push(PixelObs {
                        window: id,
                        exe: self.exe(w.pid),
                        verdict: CropVerdict::Clean,
                        score: 0.0,
                        confirmed: false,
                        bounds: window_rect(w.hwnd).unwrap_or(Rect {
                            x: 0,
                            y: 0,
                            w: 0,
                            h: 0,
                        }),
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
            // S16e: the picture this crop came from, on screen, in its
            // window (a zero-size window makes `decide` block whole).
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

    /// Game mode: duplicate the game's monitor only, take one frame and
    /// classify it whole. The caller releases the duplication right after.
    fn game_check(
        &mut self,
        cap: &mut DxgiCapture,
        game: WindowId,
        t: &Thresholds,
    ) -> Result<(Vec<PixelObs>, Vec<TextObs>), String> {
        let hwnd = HWND(game.0 as usize as *mut _);
        let Some(r) = window_rect(hwnd) else {
            return Ok(Default::default());
        };
        let (x, y) = centre(r);
        let Some(id) = cap.monitor_at(x, y) else {
            return Ok(Default::default());
        };
        let mut result = None;
        for _ in 0..6 {
            if let Some(frame) = cap
                .next_frame(id, Duration::from_millis(50))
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
        // Leftover crops would need this frame later: not in a game.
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
            // The model alone never blocks a game (the agent ignores its
            // verdicts there): a flagged frame, or a game already covered
            // because of text, is read by OCR and the text decides.
            let flagged = obs.iter().any(|o| o.verdict != CropVerdict::Clean);
            let covered = self
                .shared
                .ocr_windows
                .lock()
                .is_ok_and(|v| v.contains(&game.0));
            if (flagged || covered) && !self.ocr_failed {
                let pid = windows_z()
                    .iter()
                    .find(|x| x.hwnd == hwnd)
                    .map_or(0, |x| x.pid);
                text = self.ocr_read(cap, vec![(game, pid, r)], Instant::now());
                if self.shared.verbose.load(Ordering::Relaxed) {
                    eprintln!(
                        "[{}] game check OCR (flagged {flagged}, covered {covered}): {}",
                        crate::now_ms(),
                        if text.iter().any(|t| t.explicit) {
                            "explicit"
                        } else {
                            "clean"
                        }
                    );
                }
            }
        }
        Ok((obs, text))
    }

    /// OCR settled regions (≤ 1 pass per [`OCR_EVERY`]) and re-read
    /// OCR-blocked windows.
    fn ocr_tick(&mut self, cap: &mut DxgiCapture, now: Instant) -> Vec<TextObs> {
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
        let hot = &self.hot;
        let settle = |c: &Candidate| {
            if hot.iter().any(|(h, _)| intersects(*h, c.screen)) {
                BLUR_SETTLE
            } else {
                OCR_SETTLE
            }
        };
        let hot_ready = self
            .candidates
            .iter()
            .any(|c| settle(c) == BLUR_SETTLE && now.duration_since(c.changed) >= BLUR_SETTLE);
        let settled = (now.duration_since(self.last_ocr) >= every
            || hot_ready && now.duration_since(self.last_ocr) >= BLUR_SETTLE)
            && self
                .candidates
                .iter()
                .any(|c| now.duration_since(c.changed) >= settle(c));
        if !settled && rescan.is_empty() {
            return Vec::new();
        }
        let wins = windows_z();
        // (window, exe, rect) jobs.
        let mut jobs: Vec<(WindowId, u32, Rect)> = Vec::new();
        if !rescan.is_empty() {
            self.last_ocr_rescan = now;
            for w in rescan.iter().take(OCR_MAX_REGIONS) {
                let hwnd = HWND(*w as usize as *mut _);
                let Some(r) = window_rect(hwnd) else { continue };
                let pid = wins.iter().find(|x| x.hwnd == hwnd).map_or(0, |x| x.pid);
                jobs.push((WindowId(*w), pid, r));
            }
        }
        if settled {
            self.last_ocr = now;
            let mut ready: Vec<Candidate> = Vec::new();
            self.candidates.retain(|c| {
                if now.duration_since(c.changed) >= settle(c) {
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
                let id = WindowId(w.hwnd.0 as usize as u64);
                // A window already being re-read covers this one.
                if jobs.iter().any(|j| j.0 == id && rescan.contains(&id.0)) {
                    continue;
                }
                jobs.push((id, w.pid, c.screen));
            }
        }
        jobs.truncate(OCR_MAX_REGIONS + rescan.len().min(OCR_MAX_REGIONS));
        self.ocr_read(cap, jobs, now)
    }

    /// OCR these (window, pid, screen rect) regions of the current frame
    /// and score the text per window.
    fn ocr_read(
        &mut self,
        cap: &mut DxgiCapture,
        jobs: Vec<(WindowId, u32, Rect)>,
        now: Instant,
    ) -> Vec<TextObs> {
        let mut out = Vec::new();
        let mut texts: Vec<WindowText> = Vec::new();
        let mut regions = 0;
        let mut tiles_left = OCR_MAX_TILES;
        // The engine just loaded: drop its load-time pages after this pass.
        let mut fresh = false;
        // Big regions are read as tiles, one at a time: a whole 1080p crop
        // goes through ~4 copies on its way into the engine (~30 MB peak).
        let jobs: Vec<(WindowId, u32, Rect)> = jobs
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
                continue; // URL + UIA text cover browsers
            }
            match cap.read_full(
                rect,
                OCR_TILE_W + OCR_OVERLAP,
                OCR_TILE_H + OCR_OVERLAP,
                &mut self.crop,
            ) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(e) => {
                    eprintln!("blockit-agent: ocr readback: {e}");
                    continue;
                }
            }
            if self.ocr.is_none() {
                // One heavy model at a time: the detector (kept 60 s after
                // a hit) + OCR engine + classifier + card went past 60 MB.
                // (The working set is trimmed after the load below.)
                self.pipeline.trim(HEAVY_YIELD);
                match WinOcr::new() {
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
            let all = Rect {
                x: 0,
                y: 0,
                w: view.width,
                h: view.height,
            };
            let lines = match ocr.recognize_rect(&view, all) {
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
            let origin = self.crop.screen;
            entry.4.push(origin);
            for l in lines {
                entry.2.push_str(&l.text);
                entry.2.push('\n');
                for w in l.words.iter().filter(|w| self.blur.is_blurred(&w.text)) {
                    entry.3.push(Rect {
                        x: origin.x + w.bounds.x,
                        y: origin.y + w.bounds.y,
                        ..w.bounds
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
        // No buffers kept between passes.
        self.crop.data = Vec::new();
        if let Some(o) = self.ocr.as_mut() {
            o.release_buffers();
        }
        if fresh {
            super::trim_working_set();
        }
        out
    }

    /// Every ~10 s: free idle models/engines, self-throttle, caches.
    fn housekeeping(&mut self, last_trim: &mut Instant) {
        if last_trim.elapsed() < Duration::from_secs(10) {
            return;
        }
        *last_trim = Instant::now();
        let mut trim = self.pipeline.trim(DETECTOR_IDLE);
        if self.ocr.is_some() && self.ocr_used.elapsed() >= OCR_IDLE {
            self.ocr = None;
            trim = true;
        }
        if trim {
            super::trim_working_set();
        }
        if self.exe_cache.len() > 256 {
            self.exe_cache.clear();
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

/// How many lazily loaded models (detector, S16 checker) are in memory; a
/// rise means one just loaded and its load-time pages can be trimmed.
fn heavy_loaded(p: &Pipeline) -> u8 {
    p.detector_loaded().is_some() as u8 + p.checker_loaded().is_some() as u8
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
        let t = ocr_tiles(r(0, 0, 1920, 1080));
        assert_eq!(t.len(), 4, "2 across × 2 down");
        let (mw, mh) = (OCR_TILE_W + OCR_OVERLAP / 2, OCR_TILE_H + OCR_OVERLAP / 2);
        assert!(t.iter().all(|x| x.w <= mw && x.h <= mh));
        let right = t.iter().map(|x| x.x + x.w as i32).max().unwrap();
        let bottom = t.iter().map(|x| x.y + x.h as i32).max().unwrap();
        assert_eq!((right, bottom), (1920, 1080));
        // Neighbours overlap, so a line on a seam is whole in one of them.
        assert_eq!(t[1].x, 960 - OCR_OVERLAP as i32 / 2);
        // Capped: a 4K region reads its first 1920×1080 only.
        assert_eq!(ocr_tiles(r(0, 0, 3840, 2160)).len(), 4);
    }

    #[test]
    fn ocr_candidates_merge_and_skip_tiny() {
        let t0 = Instant::now();
        let mut c = Vec::new();
        add_candidate(&mut c, r(0, 0, 10, 10), t0); // too small
        assert!(c.is_empty());
        add_candidate(&mut c, r(0, 0, 100, 20), t0);
        add_candidate(&mut c, r(500, 500, 100, 20), t0);
        let t1 = t0 + Duration::from_millis(300);
        add_candidate(&mut c, r(50, 10, 100, 40), t1); // overlaps the first
        assert_eq!(c.len(), 2);
        let m = c.iter().find(|x| x.screen.x == 0).unwrap();
        assert_eq!((m.screen.w, m.screen.h), (150, 50));
        assert_eq!(m.changed, t1, "a merge restarts the settle clock");
    }
}
