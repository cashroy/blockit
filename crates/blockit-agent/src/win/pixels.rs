//! Pixel scan thread: DXGI capture → change gate → tiling → classifier →
//! detector (flagged crops only) → one observation per window, posted to the
//! watcher thread ([`WM_APP_PIXELS`]), where [`crate::agent::Agent::on_pixels`]
//! votes and decides.
//!
//! Runs next to the watcher thread so a slow inference never delays focus
//! events or the overlay. Polls every [`SCAN_EVERY`]; a frame is only
//! classified when the gate saw an image-shaped change. While a window is
//! covered because of pixels, the agent asks for a full rescan every
//! [`RESCAN_EVERY`] so it notices when the image is gone.

use crate::agent::PixelObs;
use crate::win::context::exe_name_uncached;
use blockit_capture::gate::Mapping;
use blockit_capture::win::{DxgiCapture, DxgiOptions};
use blockit_capture::{GateConfig, Scanner};
use blockit_core::config::Strictness;
use blockit_core::platform::{PlatformError, Rect, WindowId};
use blockit_detect::image::{CropVerdict, Device, ModelPaths, Pipeline, ScanResult, Thresholds};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Threading::GetCurrentProcessId;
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

/// State shared between the watcher (writer) and the scan thread (reader).
#[derive(Debug, Default)]
pub struct Shared {
    strictness: AtomicU8,
    /// Keep rescanning (something is covered because of pixels).
    pub rescan: AtomicBool,
    /// Scan the next frame in full (after a verdict change).
    pub reset: AtomicBool,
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
}

#[derive(Debug)]
pub struct PixelThread {
    pub rx: Receiver<Vec<PixelObs>>,
    pub shared: Arc<Shared>,
}

#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub gpu: bool,
    pub int8: bool,
    /// Load the detector now instead of on the first flagged crop (to
    /// measure peak RAM).
    pub eager_detector: bool,
}

/// Load the models and start scanning. Errors (no models, no runtime) come
/// back before the thread starts, so the caller can log and carry on without
/// pixels (context checks still work).
pub fn start(main_tid: u32, opts: Options, strictness: Strictness) -> Result<PixelThread, String> {
    let paths = ModelPaths::find(&ModelPaths::default_dirs(), opts.int8).map_err(|e| e.to_string())?;
    let shared = Arc::new(Shared::default());
    shared.set_strictness(strictness);
    let (tx, rx) = channel();
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let sh = shared.clone();
    std::thread::Builder::new()
        .name("pixels".into())
        .spawn(move || {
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
            let scanner = match new_scanner() {
                Ok(s) => s,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("capture: {e}")));
                    return;
                }
            };
            let _ = ready_tx.send(Ok(pipeline.classifier.on_gpu));
            trim_working_set();
            run(pipeline, scanner, &sh, &tx, main_tid);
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
    Scanner::new(DxgiCapture::new(DxgiOptions::default())?, GateConfig::default())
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
        if GetWindowRect(hwnd, &mut rect).is_ok() && rect.right > rect.left && rect.bottom > rect.top {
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

fn run(
    mut pipeline: Pipeline,
    mut scanner: Scanner<DxgiCapture>,
    shared: &Shared,
    tx: &Sender<Vec<PixelObs>>,
    main_tid: u32,
) {
    let mut exe_cache: HashMap<u32, String> = HashMap::new();
    let mut last_rescan = Instant::now();
    let mut last_trim = Instant::now();
    let mut pending_map: Option<Mapping> = None;
    loop {
        let t0 = Instant::now();
        if shared.reset.swap(false, Ordering::Relaxed)
            || (shared.rescan.load(Ordering::Relaxed) && last_rescan.elapsed() >= RESCAN_EVERY)
        {
            scanner.reset(None);
            last_rescan = Instant::now();
        }
        let t = Thresholds::for_strictness(shared.strictness());
        let mut obs: Vec<PixelObs> = Vec::new();
        let mut failed = None;
        let had_detector = pipeline.detector_loaded().is_some();
        let mut scanned = false;
        let r = scanner.poll(Duration::ZERO, |frame, out| {
            if !out.pass_pixels() {
                return;
            }
            scanned = true;
            let mut regions: Vec<Rect> = out.image_regions().map(|r| r.thumb).collect();
            regions.sort_by_key(|r| std::cmp::Reverse(r.area()));
            let scan = match pipeline.scan(&frame.image, &regions, &t) {
                Ok(s) => s,
                Err(e) => {
                    failed = Some(e.to_string());
                    return;
                }
            };
            let map = Mapping {
                origin_x: frame.bounds.x,
                origin_y: frame.bounds.y,
                scale: frame.scale,
            };
            if pipeline.has_pending() {
                pending_map = Some(map);
            }
            observe(&scan, map, &t, &mut exe_cache, &mut obs);
        });
        // Nothing new on screen: classify crops the last scan had no room
        // for (a still feed page with many thumbnails).
        if !scanned && let Some(map) = pending_map {
            match pipeline.scan_pending(&t) {
                Ok(Some(scan)) => observe(&scan, map, &t, &mut exe_cache, &mut obs),
                Ok(None) => {}
                Err(e) => failed = Some(e.to_string()),
            }
            if !pipeline.has_pending() {
                pending_map = None;
            }
        }
        if !had_detector && pipeline.detector_loaded().is_some() {
            trim_working_set(); // drop the detector's load-time pages
        }
        if let Some(e) = failed {
            eprintln!("blockit-agent: scan: {e}");
        }
        match r {
            Ok(_) => {}
            Err(e) => {
                eprintln!("blockit-agent: capture: {e}");
                std::thread::sleep(Duration::from_secs(1));
                if matches!(e, PlatformError::Lost(_) | PlatformError::AccessDenied(_))
                    && let Ok(s) = new_scanner()
                {
                    scanner = s;
                }
                continue;
            }
        }
        if !obs.is_empty() {
            if tx.send(obs).is_err() {
                return; // watcher gone
            }
            // SAFETY: posting a plain message to the watcher thread's queue.
            unsafe {
                let _ = PostThreadMessageW(main_tid, WM_APP_PIXELS, WPARAM(0), LPARAM(0));
            }
        }
        if last_trim.elapsed() >= Duration::from_secs(10) {
            last_trim = Instant::now();
            if pipeline.trim(DETECTOR_IDLE) {
                trim_working_set();
            }
            if exe_cache.len() > 256 {
                exe_cache.clear();
            }
        }
        let spent = t0.elapsed();
        if spent < SCAN_EVERY {
            std::thread::sleep(SCAN_EVERY - spent);
        }
    }
}

/// Fold a scan's crops into one observation per window under them.
fn observe(
    scan: &ScanResult,
    map: Mapping,
    t: &Thresholds,
    exe_cache: &mut HashMap<u32, String>,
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
        let exe = exe_cache
            .entry(w.pid)
            .or_insert_with(|| exe_name_uncached(w.pid).unwrap_or_default())
            .clone();
        let score = t.score(&c.scores);
        let confirmed = c.verdict == CropVerdict::Positive && c.det.is_some();
        match obs.iter_mut().find(|o| o.window == id) {
            Some(o) => {
                o.verdict = o.verdict.max(c.verdict);
                o.score = o.score.max(score);
                o.confirmed |= confirmed;
            }
            None => obs.push(PixelObs {
                window: id,
                exe,
                verdict: c.verdict,
                score,
                confirmed,
            }),
        }
    }
}

/// Hand pages back to the OS once, after loading, after the detector loads
/// and after it is freed. Loading ONNX Runtime and parsing models touches ~10-20 MB that a
/// steady scan never uses again (kernel registration, protobuf, start-up
/// code); without this they stay in the working set for good. Pages the
/// scan does use come back on the next scans (soft faults, once). Never
/// call this per scan: that would fault the models back in every time.
fn trim_working_set() {
    use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
    use windows::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: pseudo handle for our own process.
    unsafe {
        let _ = EmptyWorkingSet(GetCurrentProcess());
    }
}
