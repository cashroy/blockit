//! Supabase client for the device (S13): anonymous sign-in, device
//! registration with an Ed25519 key, heartbeats (`device_checkin`),
//! pairing codes, remote commands (Realtime wake-up + poll, seq/expiry/
//! signature checks, acks) and count-only event reports. Nothing here may
//! ever send screenshots or screen text.
//!
//! I/O goes through [`http::Http`] / [`http::WsConnect`] so the logic is
//! testable and OS-independent; Windows uses [`winhttp::WinHttp`].

pub mod client;
pub mod command;
pub mod http;
pub mod keys;
pub mod realtime;
pub mod report;
#[cfg(windows)]
pub mod winhttp;

pub use blockit_core::event::BlockEvent;
pub use client::{Client, Project};

/// The block it. Supabase project. Public values (they also ship in the
/// website); RLS guards the data. Never put the service-role key or the
/// database password here.
pub fn project() -> Project {
    Project {
        url: PROJECT_URL.to_string(),
        key: PROJECT_KEY.to_string(),
    }
}

pub const PROJECT_URL: &str = "https://REPLACE.supabase.co";
pub const PROJECT_KEY: &str = "REPLACE";
