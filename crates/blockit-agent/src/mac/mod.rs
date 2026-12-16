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
pub mod ocr;
pub mod overlay;
pub mod pixels;
pub mod tools;
pub mod usage;
pub mod watcher;
