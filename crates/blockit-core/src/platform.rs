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
    /// The monitor's area in screen coordinates (what `image` shows).
    pub bounds: Rect,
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

/// Opaque per-OS top-level window id (an `HWND` on Windows). `0` = unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, PartialOrd, Ord)]
pub struct WindowId(pub u64);

/// Words on a block card. Chosen by OS-independent code so every backend
/// says the same thing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardText {
    pub heading: String,
    pub body: String,
    /// Primary button: "Get me out" (closes the tab, or minimises the
    /// window). Always shown, never asks for a password.
    pub close_label: String,
    /// S16b: the "This is wrong" button (false block) and its label, e.g.
    /// "Request sent" once a parent has been asked. `None` hides it (a
    /// blocklisted site).
    pub wrong_label: Option<String>,
    /// S16b: a small line under the buttons (the always-works shortcut).
    pub hint: Option<String>,
    /// S15: a quote under the text (`"text" — attribution`).
    pub quote: Option<crate::quotes::CardQuote>,
    /// S15: an "I'm struggling" button (opens the support screen).
    pub show_struggling: bool,
}

/// What the overlay should draw.
#[derive(Debug, Clone, PartialEq)]
pub enum Cover {
    /// Opaquely cover just this area (e.g. one image in a feed), in screen
    /// coordinates. Named "blur" in the UI, but it never shows the pixels
    /// underneath: even a heavy blur leaks the outline of explicit content.
    Blur(Rect),
    /// Cover a whole window with a veil plus a block card. The backend follows
    /// the window as it moves and only covers the part of it that is visible.
    BlockCard {
        window: WindowId,
        /// The close button closes a tab (browser) or hides the window.
        browser: bool,
        text: CardText,
    },
}

/// Something the user (or the OS) did to the overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayEvent {
    /// The card's close button was pressed and the close was sent.
    Closed(WindowId),
    /// S16b: "This is wrong" was pressed (a false block).
    Wrong(WindowId),
    /// S15: "I'm struggling" was pressed.
    Struggling(WindowId),
    /// A covered window no longer exists; its cover was removed.
    WindowGone(WindowId),
}

/// Click-through, topmost overlay that is itself excluded from capture
/// (`WDA_EXCLUDEFROMCAPTURE` on Windows), so we never classify our own cover.
/// Only the card's buttons take clicks, and they never take focus.
pub trait Overlay {
    /// Replace everything drawn with `covers`.
    fn show(&mut self, covers: &[Cover]) -> PlatformResult<()>;
    fn clear(&mut self) -> PlatformResult<()> {
        self.show(&[])
    }
    /// Re-read window positions / z-order and follow them.
    fn refresh(&mut self) -> PlatformResult<()>;
    /// Close the covered content: the tab for a browser (only if `window` is
    /// still in front), otherwise minimise the window.
    fn close(&mut self, window: WindowId, browser: bool) -> PlatformResult<()>;
    /// Events since the last call.
    fn take_events(&mut self) -> Vec<OverlayEvent>;
}

#[derive(Debug, Clone, PartialEq)]
pub struct OcrLine {
    pub text: String,
    /// In the coordinates of the image passed to [`Ocr::recognize`].
    pub bounds: Rect,
    /// The line's words with their boxes (same coordinates; S16b word blur).
    pub words: Vec<OcrWord>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OcrWord {
    pub text: String,
    pub bounds: Rect,
}

/// On-device OCR (Windows.Media.Ocr / Vision). Never leaves the device.
pub trait Ocr {
    fn recognize(&mut self, image: ImageView<'_>) -> PlatformResult<Vec<OcrLine>>;
}

/// The foreground window, for the cheap first detection stages.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ForegroundInfo {
    pub window: WindowId,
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
    /// S16b word blur: read `window`'s on-screen text through its text
    /// pattern (browsers), pass it to `pick`, and return the screen rects of
    /// the words `pick` names (whole words only, at most `max`). `None` = no
    /// text pattern, or `window` is no longer in front (nothing to locate).
    fn visible_words(
        &mut self,
        _window: WindowId,
        _pick: &mut dyn FnMut(&str) -> Vec<String>,
        _max: usize,
    ) -> PlatformResult<Option<Vec<Rect>>> {
        Ok(None)
    }
}

/// Secret sealing bound to this machine and account (DPAPI for the
/// service's account / Keychain).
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
