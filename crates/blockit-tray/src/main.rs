//! block it. tray icon (S17, owner request 2026-12-04).
//!
//! A tiny plain-Win32 process in the user's session: a red dot in the
//! notification area that shows the state (protecting / paused / not
//! running) and a menu with the app's own words: **Open block it.**,
//! **Pause…** (Resume… while paused), **I'm struggling**, **Quit**. No
//! WebView: the menu items start or bring up `blockit.exe`, which asks for
//! the password where one is needed. Quitting the tray never stops
//! protection (that's the service and the agent).
//!
//! Started by the agent (see `blockit_core::tray`); a worker thread keeps
//! one settings connection to the service and asks for the status every
//! 15 s (and when the menu opens). Nothing here is secret: `GetStatus`
//! works while locked.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
mod win;

#[cfg(windows)]
fn main() {
    win::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("blockit-tray: only Windows is supported so far");
}
