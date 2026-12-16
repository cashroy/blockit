//! macOS backends (S18), the twins of `crate::win`: Vision OCR, the AppKit
//! overlay (kept out of screen capture) and the dev tools (`--capture-bench`,
//! `--ocr-file`, `--ocr-bench`, `--capture-check`, `--demo`). The capture
//! backend is `blockit_capture::mac::SckCapture`.
//!
//! Built and unit-tested on CI (macOS runner); not yet run on a real Mac.
//! S19: the agent loop ([`watcher`]), the Accessibility context source
//! ([`context`]) and the service link over a Unix socket ([`link`]).
//! Pixel scanning (SCK + classifier + Vision OCR): [`pixels`].

pub mod context;
pub mod link;
pub mod menubar;
pub mod ocr;
pub mod overlay;
pub mod pixels;
pub mod tools;
pub mod usage;
pub mod watcher;

/// An autorelease pool for one turn of a long-running loop. AppKit hands
/// back autoreleased objects (`frontmostApplication`,
/// `runningApplicationWithProcessIdentifier`, events); our loops are not
/// AppKit's, so nothing drained them and they piled up (2,300 live
/// `NSRunningApplication`s after 6 minutes, footprint 49 → 69 MB). Drop
/// pops the pool, so `continue` and early returns drain it too.
pub struct LoopPool(*mut std::ffi::c_void);

unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> *mut std::ffi::c_void;
    fn objc_autoreleasePoolPop(pool: *mut std::ffi::c_void);
}

impl LoopPool {
    pub fn push() -> Self {
        // SAFETY: pushes a pool on this thread; popped in Drop on the same
        // thread (the raw pointer keeps the guard !Send).
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}

impl Drop for LoopPool {
    fn drop(&mut self) {
        // SAFETY: the pool pushed in `push`, popped once, on its thread;
        // pools nested inside the turn were popped before this one.
        unsafe { objc_autoreleasePoolPop(self.0) }
    }
}
