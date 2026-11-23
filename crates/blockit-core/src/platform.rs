//! OS abstraction traits.
//!
//! Detection and decision code only sees these traits, so a macOS backend
//! (ScreenCaptureKit, Vision OCR, NSWindow overlay, Keychain) is a new
//! implementation rather than a rewrite. Windows backends live in
//! `blockit-capture` (DXGI) and `blockit-agent` (UIA, overlay, OCR).
//!
//! All traits are synchronous and called from the agent's own scan thread; a
//! backend may use worker threads internally.

use std::time::Duration;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PlatformError {
    /// The OS resource went away (display mode change, desktop switch, secure
    /// desktop). Callers recreate the backend and carry on.
    #[error("resource lost, reinitialise: {0}")]
    Lost(String),
    #[error("not supported on this system: {0}")]
    Unsupported(String),
    #[error("access denied: {0}")]
    AccessDenied(String),
    #[error("{0}")]
    Other(String),
}

pub type PlatformResult<T> = Result<T, PlatformError>;

/// Pixel rectangle in virtual-desktop (multi-monitor) coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    pub fn area(&self) -> u64 {
        self.w as u64 * self.h as u64
    }
}

/// Opaque per-OS monitor id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MonitorId(pub u64);

#[derive(Debug, Clone, PartialEq)]
pub struct MonitorInfo {
    pub id: MonitorId,
    pub bounds: Rect,
    pub primary: bool,
}

/// Borrowed 8-bit image, tightly described by `stride` (bytes per row).
#[derive(Debug, Clone, Copy)]
pub struct ImageView<'a> {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: PixelFormat,
    pub data: &'a [u8],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Bgra8,
    Rgb8,
    Gray8,
}

/// One captured frame. `image` may already be downscaled by the backend
/// (`scale` = image px / screen px) to keep the CPU path cheap.
#[derive(Debug)]
pub struct Frame<'a> {
    pub monitor: MonitorId,
    pub image: ImageView<'a>,
    pub scale: f32,
    /// Regions changed since the previous frame, in screen coordinates.
    pub dirty: &'a [Rect],
}

/// Screen capture (DXGI Desktop Duplication / ScreenCaptureKit).
pub trait ScreenCapture {
    fn monitors(&self) -> PlatformResult<Vec<MonitorInfo>>;

    /// Wait up to `timeout` for a changed frame on `monitor`. `Ok(None)` means
    /// nothing changed: the cheapest and most common outcome.
    fn next_frame(
        &mut self,
        monitor: MonitorId,
        timeout: Duration,
    ) -> PlatformResult<Option<Frame<'_>>>;
}

/// What the overlay should draw over a region.
#[derive(Debug, Clone, PartialEq)]
pub enum Cover {
    /// Blur / pixelate just this area (e.g. one image in a feed).
    Blur(Rect),
    /// Full block card over a window or monitor.
    BlockCard {
        area: Rect,
        title: String,
        show_unblock_request: bool,
    },
}

/// Click-through, topmost overlay that is itself excluded from capture
/// (`WDA_EXCLUDEFROMCAPTURE` on Windows), so we never classify our own cover.
pub trait Overlay {
    fn show(&mut self, covers: &[Cover]) -> PlatformResult<()>;
    fn clear(&mut self) -> PlatformResult<()>;
}

#[derive(Debug, Clone, PartialEq)]
pub struct OcrLine {
    pub text: String,
    /// In the coordinates of the image passed to [`Ocr::recognize`].
    pub bounds: Rect,
}

/// On-device OCR (Windows.Media.Ocr / Vision). Never leaves the device.
pub trait Ocr {
    fn recognize(&mut self, image: ImageView<'_>) -> PlatformResult<Vec<OcrLine>>;
}

/// The foreground window, for the cheap first detection stages.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ForegroundInfo {
    pub pid: u32,
    /// Executable file name, e.g. `chrome.exe`.
    pub exe: String,
    pub title: String,
    pub bounds: Rect,
    /// Fullscreen or exclusive-mode app (feeds Game mode `Auto`).
    pub fullscreen: bool,
    /// Address-bar URL when the window is a known browser.
    pub url: Option<String>,
}

pub trait ContextSource {
    fn foreground(&mut self) -> PlatformResult<Option<ForegroundInfo>>;
    /// Visible text of the foreground window (UI Automation / AX API),
    /// capped at `max_chars`.
    fn visible_text(&mut self, max_chars: usize) -> PlatformResult<String>;
}

/// Machine-bound secret sealing (DPAPI LocalMachine / Keychain).
pub trait SecretStore {
    fn seal(&self, plaintext: &[u8]) -> PlatformResult<Vec<u8>>;
    fn unseal(&self, sealed: &[u8]) -> PlatformResult<Vec<u8>>;
}

/// Power and session facts used by the scan scheduler.
pub trait SystemState {
    fn on_battery(&self) -> bool;
    /// Secure desktop / lock screen: capture is impossible and unnecessary.
    fn session_locked(&self) -> bool;
}
