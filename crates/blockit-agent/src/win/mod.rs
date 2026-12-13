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

/// The open agent log (append mode), for [`cap_log`].
static LOG: std::sync::OnceLock<std::fs::File> = std::sync::OnceLock::new();

/// S16d: keep `agent.log` under [`blockit_core::storage::AGENT_LOG_MAX`]
/// (emptied when it gets there; one size check, called every few minutes).
pub fn cap_log() {
    if let Some(f) = LOG.get()
        && f.metadata().is_ok_and(|m| m.len() >= blockit_core::storage::AGENT_LOG_MAX)
        && f.set_len(0).is_ok()
    {
        eprintln!("[{}] log emptied at its 1 MB cap", crate::now_ms());
    }
}

/// Agents the service starts have no console, so their stderr went nowhere.
/// Send it to `%LOCALAPPDATA%\blockit\agent.log` (started fresh each run,
/// the previous run kept as `agent.old.log`, capped by [`cap_log`]). Same content as the console:
/// never titles, URLs or screen text. Returns `true` when an `agent.verbose`
/// file sits next to it (turns on `--verbose` without a new command line).
pub fn log_to_file() -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Console::{STD_ERROR_HANDLE, SetStdHandle};
    let Some(dir) =
        std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("blockit"))
    else {
        return false;
    };
    let _ = std::fs::create_dir_all(&dir);
    let log = dir.join("agent.log");
    let _ = std::fs::rename(&log, dir.join("agent.old.log"));
    // Append mode: every write goes to the end, so emptying the file (cap,
    // or the app's Storage page) never leaves a gap.
    let opened = std::fs::File::create(&log)
        .and_then(|_| std::fs::OpenOptions::new().append(true).open(&log));
    if let Ok(f) = opened {
        // Rust's stderr looks the handle up on every write, so this
        // redirects `eprintln!` too. The file stays open for the process
        // (kept in `LOG`, never closed).
        let f = LOG.get_or_init(|| f);
        // SAFETY: valid handle that is never closed.
        unsafe {
            let _ = SetStdHandle(STD_ERROR_HANDLE, HANDLE(f.as_raw_handle()));
        }
    }
    dir.join("agent.verbose").exists()
}

/// Hand pages back to the OS once, after loading, after the detector loads
/// and after it is freed. Loading ONNX Runtime and parsing models touches ~10-20 MB that a
/// steady scan never uses again (kernel registration, protobuf, start-up
/// code); without this they stay in the working set for good. Pages the
/// scan does use come back on the next scans (soft faults, once). Never
/// call this per scan: that would fault the models back in every time.
pub fn trim_working_set() {
    use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
    use windows::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: pseudo handle for our own process.
    unsafe {
        let _ = EmptyWorkingSet(GetCurrentProcess());
    }
}

/// Current foreground window as a raw id.
pub fn foreground_window() -> u64 {
    // SAFETY: no arguments.
    unsafe { GetForegroundWindow().0 as usize as u64 }
}
