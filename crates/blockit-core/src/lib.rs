//! Shared building blocks for every block it process.
//!
//! - [`config`]: the on-disk configuration schema (serde), with defaults per mode.
//! - [`ipc`]: messages exchanged over the named pipe between service, agent and UI.
//! - [`crypto`]: Argon2id password hashing (DPAPI sealing arrives in S9).
//! - [`event`]: detection categories and block events (what may leave the device).
//! - `pipe` (Windows): the named-pipe transport for [`ipc`] (overlapped I/O,
//!   ACL, peer process checks).
//! - [`platform`]: OS-specific traits (capture, overlay, OCR, secret storage).
//!   Windows implements them first; macOS plugs in a second backend later.

pub mod config;
pub mod crypto;
pub mod event;
pub mod ipc;
#[cfg(windows)]
pub mod pipe;
pub mod platform;
pub mod stats;

/// Version of this build, shared by all crates in the workspace.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
