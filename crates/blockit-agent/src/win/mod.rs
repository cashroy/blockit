//! Windows backends for the agent.

pub mod context;
pub mod game;
pub mod ipc;
pub mod ocr;
pub mod overlay;
pub mod pixels;
pub mod scan;
pub mod usage;
pub mod watcher;

use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

/// Per-monitor DPI awareness v2: all coordinates are physical pixels. Call
/// before creating any window.
pub fn dpi_aware() {
    // SAFETY: process-wide setting, called once at start-up.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Create this thread's message queue (so `PostThreadMessage` to it works
/// before the first window or `GetMessage`).
pub fn ensure_message_queue() {
    use windows::Win32::UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PeekMessageW};
    let mut msg = MSG::default();
    // SAFETY: out-pointer to a local; removes nothing.
    unsafe {
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
    }
}

/// Current foreground window as a raw id.
pub fn foreground_window() -> u64 {
    // SAFETY: no arguments.
    unsafe { GetForegroundWindow().0 as usize as u64 }
}
