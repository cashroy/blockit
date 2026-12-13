//! Shared building blocks for every block it process.
//!
//! - [`config`]: the on-disk configuration schema (serde), with defaults per mode.
//! - [`ipc`]: messages exchanged over the named pipe between service, agent and UI.
//! - [`crypto`]: Argon2id password hashing.
//! - `dpapi` (Windows): DPAPI sealing of the service's config file.
//! - [`bible`] / [`quotes`]: the WEB pack reader and the card's quote picker (S15).
//! - [`event`]: detection categories and block events (what may leave the device).
//! - `pipe` (Windows): the named-pipe transport for [`ipc`] (overlapped I/O,
//!   ACL, peer process checks).
//! - `tray` (Windows): starting/closing the tray process (S17).
//! - [`platform`]: OS-specific traits (capture, overlay, OCR, secret storage).
//!   Windows implements them first; macOS plugs in a second backend later.

pub mod bible;
#[cfg(unix)]
pub mod clock;
pub mod config;
pub mod crypto;
pub mod dev;
#[cfg(windows)]
pub mod dpapi;
pub mod event;
pub mod ipc;
#[cfg(windows)]
pub mod pipe;
pub mod platform;
pub mod quotes;
#[cfg(unix)]
pub mod sock;
pub mod stats;
pub mod storage;
#[cfg(windows)]
pub mod tray;

/// Version of this build, shared by all crates in the workspace.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
