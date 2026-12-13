//! ScreenCaptureKit backend (macOS 14+), the macOS twin of [`crate::win`].
//!
//! - One `SCStream` per display. The stream's output size is the thumbnail
//!   size ([`quartz::thumb_size`]), so ScreenCaptureKit scales on the GPU and
//!   the CPU only copies a ≤1024-px-wide BGRA image, like the DXGI mip path.
//! - `minimumFrameInterval` caps the stream at 2 fps; ScreenCaptureKit sends
//!   `Complete` frames only when the screen changed (`Idle` otherwise), and
//!   the [`crate::ChangeGate`] does the real per-cell comparison.
//! - Frames arrive on a serial dispatch queue; the callback copies the pixels
//!   into a mutex slot and [`SckCapture::next_frame`] swaps them out.
//! - Our own windows are kept out by an `SCContentFilter` that excludes this
//!   process (see [`SckCapture::exclude_own_windows`]), on top of the
//!   overlay's `NSWindow.sharingType = none`.
//! - [`SckCapture::read_full`] grabs one full-resolution crop for OCR with
//!   `SCScreenshotManager` (macOS 14+).
//!
//! Coordinates: screen rects are Quartz global points (see [`crate::quartz`]).
//!
//! Not run on a real Mac yet (S18 was built on Windows and checked on CI).

use crate::quartz::{self, RectF, frame_status};
use block2::RcBlock;
use blockit_core::platform::{
    Frame, ImageView, MonitorId, MonitorInfo, PixelFormat, PlatformError, PlatformResult, Rect,
    ScreenCapture,
};
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_core_foundation::{CFArray, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGDisplayCopyDisplayMode, CGDisplayMode, CGMainDisplayID, CGPreflightScreenCaptureAccess,
    CGRequestScreenCaptureAccess,
};
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetHeight, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress, kCVPixelFormatType_32BGRA,
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSString};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCRunningApplication, SCScreenshotManager, SCShareableContent,
    SCStream, SCStreamConfiguration, SCStreamDelegate, SCStreamFrameInfoStatus, SCStreamOutput,
    SCStreamOutputType,
};
use std::fmt;
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// How long to wait for ScreenCaptureKit's completion handlers.
const HANDLER_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy)]
pub struct SckOptions {
    /// Downscale (by powers of two) until the image is at most this wide.
    pub max_width: u32,
    /// Fastest frame rate asked of ScreenCaptureKit (frames per second).
    pub max_fps: u32,
}

impl Default for SckOptions {
    fn default() -> Self {
        Self {
            max_width: 1024,
            max_fps: 2,
        }
    }
}

/// A full-resolution BGRA crop read by [`SckCapture::read_full`].
#[derive(Debug, Default)]
pub struct FullCrop {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Screen rect actually read (points, clamped to the display).
    pub screen: Rect,
}

/// Has the user allowed Screen Recording for this app? (No prompt.)
pub fn screen_access() -> bool {
    CGPreflightScreenCaptureAccess()
}

/// Ask for Screen Recording (shows the system prompt the first time only;
/// after that the user must use System Settings). Returns the current state.
pub fn request_screen_access() -> bool {
    CGRequestScreenCaptureAccess()
}

/// Move a value into a completion block that ScreenCaptureKit calls on its
/// own queue. The objc2 types are not marked `Send`, but these objects are
/// immutable snapshots that Apple documents as usable from any thread.
struct SendBox<T>(T);
// SAFETY: see above; only used to hand results from a completion handler to
// the thread waiting on it.
unsafe impl<T> Send for SendBox<T> {}

fn ns_err(e: &NSError) -> String {
    // Domain and code only: localized descriptions can name windows/apps.
    format!("{} {}", e.domain(), e.code())
}

fn no_access_or(msg: String) -> PlatformError {
    if screen_access() {
        PlatformError::Other(msg)
    } else {
        PlatformError::AccessDenied("Screen Recording permission not granted".into())
    }
}

/// `SCShareableContent` right now (blocks until the handler runs).
fn shareable_content() -> PlatformResult<Retained<SCShareableContent>> {
    let (tx, rx) = mpsc::channel::<SendBox<Result<Retained<SCShareableContent>, String>>>();
    let block = RcBlock::new(move |content: *mut SCShareableContent, err: *mut NSError| {
        // SAFETY: the handler gets either a valid content or a valid error.
        let res = match unsafe { Retained::retain(content) } {
            Some(c) => Ok(c),
            None => Err(unsafe { err.as_ref() }
                .map(ns_err)
                .unwrap_or_else(|| "no shareable content".into())),
        };
        let _ = tx.send(SendBox(res));
    });
    // SAFETY: plain async call; the block lives until it has run.
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&block) };
    match rx.recv_timeout(HANDLER_TIMEOUT) {
        Ok(SendBox(Ok(c))) => Ok(c),
        Ok(SendBox(Err(e))) => Err(no_access_or(e)),
        Err(_) => Err(no_access_or("shareable content timed out".into())),
    }
}

/// Native pixels per point of a display (2 on Retina).
fn px_per_pt(id: u32, width_pt: f64) -> f64 {
    let mode = CGDisplayCopyDisplayMode(id);
    let px = CGDisplayMode::pixel_width(mode.as_deref()) as f64;
    if width_pt > 0.0 && px > 0.0 {
        px / width_pt
    } else {
        1.0
    }
}

fn cg(r: RectF) -> CGRect {
    CGRect::new(CGPoint::new(r.x, r.y), CGSize::new(r.w, r.h))
}

/// Pixels written by the stream callback, waiting for `next_frame`.
#[derive(Debug, Default)]
struct Slot {
    back: Vec<u8>,
    width: u32,
    height: u32,
    fresh: bool,
    /// The stream stopped (display gone, permission revoked, ...).
    stopped: Option<String>,
}

#[derive(Debug, Default)]
struct Shared {
    slot: Mutex<Slot>,
    ready: Condvar,
}

impl Shared {
    fn store(&self, pb: &CVPixelBuffer) {
        // SAFETY: lock/unlock pair around the reads of the base address.
        if unsafe { CVPixelBufferLockBaseAddress(pb, CVPixelBufferLockFlags::ReadOnly) } != 0 {
            return;
        }
        let (w, h) = (CVPixelBufferGetWidth(pb), CVPixelBufferGetHeight(pb));
        let bpr = CVPixelBufferGetBytesPerRow(pb);
        let base = CVPixelBufferGetBaseAddress(pb) as *const u8;
        if !base.is_null() && w > 0 && h > 0 && bpr >= w * 4 {
            // SAFETY: a locked BGRA buffer holds `bpr * h` readable bytes.
            let src = unsafe { std::slice::from_raw_parts(base, bpr * h) };
            if let Ok(mut s) = self.slot.lock() {
                quartz::copy_rows(src, bpr, w * 4, h, &mut s.back);
                s.width = w as u32;
                s.height = h as u32;
                s.fresh = true;
                self.ready.notify_all();
            }
        }
        // SAFETY: matches the lock above.
        unsafe { CVPixelBufferUnlockBaseAddress(pb, CVPixelBufferLockFlags::ReadOnly) };
    }

    fn stop(&self, why: String) {
        if let Ok(mut s) = self.slot.lock() {
            s.stopped = Some(why);
            self.ready.notify_all();
        }
    }
}

/// `SCFrameStatus` of a stream sample, from its attachments.
fn frame_status_of(sb: &CMSampleBuffer) -> Option<i64> {
    // SAFETY: plain getter; `false` = don't create an empty array.
    let arr = unsafe { sb.sample_attachments_array(false) }?;
    // SAFETY: CFArray/CFDictionary are toll-free bridged with NSArray/
    // NSDictionary; ScreenCaptureKit documents the element type.
    let arr: &NSArray<NSDictionary<NSString, AnyObject>> =
        unsafe { &*((&*arr) as *const CFArray).cast() };
    let info = arr.firstObject()?;
    // SAFETY: extern static provided by ScreenCaptureKit.
    let key = unsafe { SCStreamFrameInfoStatus };
    let v = info.objectForKey(key)?;
    let n = v.downcast::<NSNumber>().ok()?;
    Some(n.integerValue() as i64)
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSObject))]
    #[name = "BlockItStreamOutput"]
    #[ivars = Arc<Shared>]
    struct StreamOutput;

    unsafe impl NSObjectProtocol for StreamOutput {}

    unsafe impl SCStreamOutput for StreamOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, _stream: &SCStream, sb: &CMSampleBuffer, ty: SCStreamOutputType) {
            if ty != SCStreamOutputType::Screen {
                return;
            }
            if !frame_status_of(sb).is_some_and(frame_status::has_pixels) {
                return;
            }
            // SAFETY: plain getter on a valid sample buffer.
            if let Some(img) = unsafe { sb.image_buffer() } {
                self.ivars().store(&img);
            }
        }
    }

    unsafe impl SCStreamDelegate for StreamOutput {
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop(&self, _stream: &SCStream, err: &NSError) {
            self.ivars().stop(ns_err(err));
        }
    }
);

impl StreamOutput {
    fn new(shared: Arc<Shared>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(shared);
        // SAFETY: NSObject's init.
        unsafe { msg_send![super(this), init] }
    }
}

struct Display {
    info: MonitorInfo,
    display: Retained<SCDisplay>,
    px_per_pt: f64,
    thumb: (u32, u32),
    shared: Arc<Shared>,
    output: Retained<StreamOutput>,
    stream: Option<Retained<SCStream>>,
    front: Vec<u8>,
    width: u32,
    height: u32,
    dirty: [Rect; 1],
}

impl fmt::Debug for Display {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Display")
            .field("info", &self.info)
            .field("px_per_pt", &self.px_per_pt)
            .field("thumb", &self.thumb)
            .field("running", &self.stream.is_some())
            .finish()
    }
}

/// ScreenCaptureKit capture of every display.
pub struct SckCapture {
    opts: SckOptions,
    displays: Vec<Display>,
    queue: DispatchRetained<DispatchQueue>,
    exclude_self: bool,
    /// This process as ScreenCaptureKit knows it (only once it has a window).
    me: Option<Retained<SCRunningApplication>>,
}

impl fmt::Debug for SckCapture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SckCapture")
            .field("opts", &self.opts)
            .field("displays", &self.displays)
            .field("exclude_self", &self.exclude_self)
            .finish()
    }
}

impl SckCapture {
    pub fn new(opts: SckOptions) -> PlatformResult<Self> {
        let content = shareable_content()?;
        // SAFETY: plain getters on a valid content snapshot.
        let list = unsafe { content.displays() };
        let main = CGMainDisplayID();
        let mut displays = Vec::new();
        for d in list.iter() {
            // SAFETY: plain getters.
            let (id, frame) = unsafe { (d.displayID(), d.frame()) };
            let b = RectF {
                x: frame.origin.x,
                y: frame.origin.y,
                w: frame.size.width,
                h: frame.size.height,
            };
            let ppp = px_per_pt(id, b.w);
            let shared = Arc::new(Shared::default());
            displays.push(Display {
                info: MonitorInfo {
                    id: MonitorId(id as u64),
                    bounds: b.outer(),
                    primary: id == main,
                },
                thumb: quartz::thumb_size(b.w, b.h, ppp, opts.max_width),
                px_per_pt: ppp,
                output: StreamOutput::new(shared.clone()),
                shared,
                display: d,
                stream: None,
                front: Vec::new(),
                width: 0,
                height: 0,
                dirty: [b.outer()],
            });
        }
        if displays.is_empty() {
            return Err(no_access_or("no displays".into()));
        }
        Ok(Self {
            opts,
            displays,
            queue: DispatchQueue::new("blockit.capture", None),
            exclude_self: true,
            me: None,
        })
    }

    /// Keep this process's windows (the overlay) out of every capture, or
    /// let them in (`false`, for the capture check's control run). Call it
    /// again after the overlay first shows a window: ScreenCaptureKit only
    /// lists apps that have one.
    pub fn exclude_own_windows(&mut self, on: bool) -> PlatformResult<()> {
        self.exclude_self = on;
        self.me = None;
        if on {
            let content = shareable_content()?;
            let pid = std::process::id() as i32;
            // SAFETY: plain getters.
            self.me = unsafe { content.applications() }
                .iter()
                .find(|a| unsafe { a.processID() } == pid);
        }
        for i in 0..self.displays.len() {
            if let Some(stream) = &self.displays[i].stream {
                let filter = self.filter(&self.displays[i].display);
                // SAFETY: async update; no completion handler needed.
                unsafe { stream.updateContentFilter_completionHandler(&filter, None) };
            }
        }
        Ok(())
    }

    /// Stop every stream (game mode, sleep). The next `next_frame` restarts.
    pub fn release(&mut self) {
        for d in &mut self.displays {
            if let Some(s) = d.stream.take() {
                // SAFETY: async stop; no completion handler needed.
                unsafe { s.stopCaptureWithCompletionHandler(None) };
            }
        }
    }

    /// The display containing a screen point.
    pub fn monitor_at(&self, x: i32, y: i32) -> Option<MonitorId> {
        self.display_at(x, y).map(|d| d.info.id)
    }

    fn display_at(&self, x: i32, y: i32) -> Option<&Display> {
        self.displays.iter().find(|d| {
            let b = d.info.bounds;
            x >= b.x && x < b.x + b.w as i32 && y >= b.y && y < b.y + b.h as i32
        })
    }

    fn filter(&self, display: &SCDisplay) -> Retained<SCContentFilter> {
        let apps: Retained<NSArray<SCRunningApplication>> = match &self.me {
            Some(me) if self.exclude_self => NSArray::from_retained_slice(std::slice::from_ref(me)),
            _ => NSArray::new(),
        };
        // SAFETY: valid display and arrays.
        unsafe {
            SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(
                SCContentFilter::alloc(),
                display,
                &apps,
                &NSArray::new(),
            )
        }
    }

    fn start(&mut self, i: usize) -> PlatformResult<()> {
        let filter = self.filter(&self.displays[i].display);
        let d = &mut self.displays[i];
        // SAFETY: setters on a fresh configuration; CMTime::new is pure.
        let config = unsafe {
            let c = SCStreamConfiguration::new();
            c.setWidth(d.thumb.0 as usize);
            c.setHeight(d.thumb.1 as usize);
            c.setPixelFormat(kCVPixelFormatType_32BGRA);
            c.setMinimumFrameInterval(CMTime::new(1, self.opts.max_fps.max(1) as i32));
            c.setShowsCursor(false);
            c.setQueueDepth(3);
            c
        };
        // SAFETY: valid filter/config; the delegate is kept alive in `d`.
        let stream = unsafe {
            SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &config,
                Some(ProtocolObject::from_ref(&*d.output)),
            )
        };
        // SAFETY: output and queue outlive the stream (both owned by self).
        unsafe {
            stream.addStreamOutput_type_sampleHandlerQueue_error(
                ProtocolObject::from_ref(&*d.output),
                SCStreamOutputType::Screen,
                Some(&self.queue),
            )
        }
        .map_err(|e| PlatformError::Other(ns_err(&e)))?;
        if let Ok(mut s) = d.shared.slot.lock() {
            *s = Slot::default();
        }
        let (tx, rx) = mpsc::channel::<Option<String>>();
        let done = RcBlock::new(move |err: *mut NSError| {
            // SAFETY: null or a valid error.
            let _ = tx.send(unsafe { err.as_ref() }.map(ns_err));
        });
        // SAFETY: async start; the block lives until it has run.
        unsafe { stream.startCaptureWithCompletionHandler(Some(&done)) };
        match rx.recv_timeout(HANDLER_TIMEOUT) {
            Ok(None) => {
                d.stream = Some(stream);
                Ok(())
            }
            Ok(Some(e)) => Err(no_access_or(e)),
            Err(_) => Err(no_access_or("stream start timed out".into())),
        }
    }

    /// Read `screen` (points, clamped to its display, capped at
    /// `max_w`×`max_h` pixels) at full resolution, for OCR. One
    /// `SCScreenshotManager` capture of just that rectangle.
    pub fn read_full(
        &mut self,
        screen: Rect,
        max_w: u32,
        max_h: u32,
        out: &mut FullCrop,
    ) -> PlatformResult<bool> {
        let (cx, cy) = (
            screen.x + screen.w as i32 / 2,
            screen.y + screen.h as i32 / 2,
        );
        let Some(d) = self.display_at(cx, cy) else {
            return Ok(false);
        };
        let Some(mut r) = quartz::clip(screen, d.info.bounds) else {
            return Ok(false);
        };
        let ppp = d.px_per_pt.max(1.0);
        // Cap the pixel size by cropping (like the DXGI path), never scaling.
        r.w = r.w.min((max_w as f64 / ppp).floor().max(1.0) as u32);
        r.h = r.h.min((max_h as f64 / ppp).floor().max(1.0) as u32);
        let (pw, ph) = (
            (r.w as f64 * ppp).round() as usize,
            (r.h as f64 * ppp).round() as usize,
        );
        let local = RectF {
            x: (r.x - d.info.bounds.x) as f64,
            y: (r.y - d.info.bounds.y) as f64,
            w: r.w as f64,
            h: r.h as f64,
        };
        let filter = self.filter(&d.display);
        // SAFETY: setters on a fresh configuration.
        let config = unsafe {
            let c = SCStreamConfiguration::new();
            c.setSourceRect(cg(local));
            c.setWidth(pw);
            c.setHeight(ph);
            c.setPixelFormat(kCVPixelFormatType_32BGRA);
            c.setShowsCursor(false);
            c
        };
        let shared = Arc::new(Shared::default());
        let (tx, rx) = mpsc::channel::<Option<String>>();
        let sink = shared.clone();
        let block = RcBlock::new(move |sb: *mut CMSampleBuffer, err: *mut NSError| {
            // SAFETY: null or valid objects for the duration of the call.
            let res = match unsafe { sb.as_ref() } {
                Some(sb) => match unsafe { sb.image_buffer() } {
                    Some(img) => {
                        sink.store(&img);
                        None
                    }
                    None => Some("no image buffer".to_string()),
                },
                None => Some(
                    unsafe { err.as_ref() }
                        .map(ns_err)
                        .unwrap_or_else(|| "no sample".into()),
                ),
            };
            let _ = tx.send(res);
        });
        // SAFETY: async capture; the block lives until it has run.
        unsafe {
            SCScreenshotManager::captureSampleBufferWithFilter_configuration_completionHandler(
                &filter,
                &config,
                Some(&block),
            )
        };
        match rx.recv_timeout(HANDLER_TIMEOUT) {
            Ok(None) => {}
            Ok(Some(e)) => return Err(no_access_or(e)),
            Err(_) => return Err(no_access_or("screenshot timed out".into())),
        }
        let mut s = shared
            .slot
            .lock()
            .map_err(|_| PlatformError::Other("poisoned".into()))?;
        if !s.fresh {
            return Ok(false);
        }
        std::mem::swap(&mut out.data, &mut s.back);
        out.width = s.width;
        out.height = s.height;
        out.screen = r;
        Ok(true)
    }
}

impl Drop for SckCapture {
    fn drop(&mut self) {
        self.release();
    }
}

impl ScreenCapture for SckCapture {
    fn monitors(&self) -> PlatformResult<Vec<MonitorInfo>> {
        Ok(self.displays.iter().map(|d| d.info.clone()).collect())
    }

    fn next_frame(
        &mut self,
        monitor: MonitorId,
        timeout: Duration,
    ) -> PlatformResult<Option<Frame<'_>>> {
        let i = self
            .displays
            .iter()
            .position(|d| d.info.id == monitor)
            .ok_or_else(|| PlatformError::Other("unknown monitor".into()))?;
        if self.displays[i].stream.is_none() {
            self.start(i)?;
        }
        let d = &mut self.displays[i];
        {
            let guard = d
                .shared
                .slot
                .lock()
                .map_err(|_| PlatformError::Other("poisoned".into()))?;
            let (mut s, _) = d
                .shared
                .ready
                .wait_timeout_while(guard, timeout, |s| !s.fresh && s.stopped.is_none())
                .map_err(|_| PlatformError::Other("poisoned".into()))?;
            if let Some(why) = s.stopped.take() {
                drop(s);
                d.stream = None;
                return Err(PlatformError::Lost(why));
            }
            if !s.fresh {
                return Ok(None);
            }
            s.fresh = false;
            std::mem::swap(&mut d.front, &mut s.back);
            d.width = s.width;
            d.height = s.height;
        }
        Ok(Some(Frame {
            monitor,
            bounds: d.info.bounds,
            image: ImageView {
                width: d.width,
                height: d.height,
                stride: d.width * 4,
                format: PixelFormat::Bgra8,
                data: &d.front,
            },
            scale: d.width as f32 / d.info.bounds.w.max(1) as f32,
            // ScreenCaptureKit only sends a frame when something changed;
            // the gate compares the whole monitor. (Using
            // SCStreamFrameInfoDirtyRects is a later optimisation.)
            dirty: &d.dirty,
        }))
    }
}
