//! The tray icon's process (`blockit-tray.exe`, S17), seen from the agent
//! and the app.
//!
//! The service runs in session 0 and can't own a tray icon, so the **agent**
//! (one per signed-in user, started by the service) starts the tray when it
//! starts and closes it when the service tells it to exit (uninstall or
//! update), so the installer never finds the tray's exe in use.
//!
//! "Quit" in the tray's menu sets a flag in a **volatile** registry key
//! (gone at sign-out), so a restarted agent doesn't bring the tray back
//! until the next sign-in. Opening the app clears it and starts the tray.

use crate::pipe::wide;
use std::path::Path;
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, LPARAM, WPARAM};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_VOLATILE, RegCloseKey,
    RegCreateKeyExW, RegDeleteKeyW, RegOpenKeyExW,
};
use windows::Win32::System::Threading::{CreateMutexW, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, WM_CLOSE};
use windows::core::PCWSTR;

/// Held by the running tray (one per session).
pub const MUTEX: &str = r"Local\blockit-tray";
/// The tray's hidden window class (the agent posts `WM_CLOSE` to it).
pub const WINDOW_CLASS: &str = "blockit.tray";
/// Volatile key under HKCU: present = the user chose Quit this sign-in.
pub const QUIT_KEY: &str = r"Software\blockit-tray-quit";
pub const EXE: &str = "blockit-tray.exe";

/// The tray holds this for its lifetime. `None` if another tray runs.
pub fn claim() -> Option<impl Drop> {
    struct Held(windows::Win32::Foundation::HANDLE);
    impl Drop for Held {
        fn drop(&mut self) {
            // SAFETY: we own the handle.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    let name = wide(MUTEX);
    // SAFETY: nul-terminated name; the handle is owned by `Held`.
    let h = unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }.ok()?;
    // SAFETY: no arguments; right after CreateMutexW.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        // SAFETY: we own it.
        unsafe {
            let _ = CloseHandle(h);
        }
        return None;
    }
    Some(Held(h))
}

pub fn running() -> bool {
    let name = wide(MUTEX);
    // SAFETY: nul-terminated name; closed at once.
    match unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())) } {
        Ok(h) => {
            // SAFETY: we own it.
            unsafe {
                let _ = CloseHandle(h);
            }
            true
        }
        Err(_) => false,
    }
}

pub fn quit_chosen() -> bool {
    let key = wide(QUIT_KEY);
    let mut h = HKEY::default();
    // SAFETY: out-param; closed below.
    let ok = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            None,
            KEY_READ,
            &mut h,
        )
    }
    .is_ok();
    if ok {
        // SAFETY: opened above.
        unsafe {
            let _ = RegCloseKey(h);
        }
    }
    ok
}

/// Remember (or forget) "Quit" until sign-out.
pub fn set_quit(on: bool) {
    let key = wide(QUIT_KEY);
    // SAFETY: nul-terminated name; the created key is closed at once.
    unsafe {
        if on {
            let mut h = HKEY::default();
            if RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(key.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_VOLATILE,
                KEY_WRITE,
                None,
                &mut h,
                None,
            )
            .is_ok()
            {
                let _ = RegCloseKey(h);
            }
        } else {
            let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()));
        }
    }
}

/// Start `blockit-tray.exe` from `dir` unless one runs (or, when
/// `respect_quit`, the user chose Quit this sign-in).
pub fn ensure(dir: &Path, respect_quit: bool) {
    if running() || (respect_quit && quit_chosen()) {
        return;
    }
    let exe = dir.join(EXE);
    if exe.is_file()
        && let Err(e) = std::process::Command::new(&exe)
            .current_dir(dir)
            // Not the agent's log file: the tray outlives agents.
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
    {
        eprintln!("blockit: couldn't start the tray: {e}");
    }
}

/// Ask a running tray to exit (not a "Quit": it comes back at the next
/// agent start).
pub fn close() {
    let class = wide(WINDOW_CLASS);
    // SAFETY: nul-terminated class name.
    if let Ok(h) = unsafe { FindWindowW(PCWSTR(class.as_ptr()), PCWSTR::null()) } {
        // SAFETY: plain post to a window.
        unsafe {
            let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}
