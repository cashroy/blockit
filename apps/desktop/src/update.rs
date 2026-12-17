//! Update check (S17) and Update button (S21).
//!
//! When the app opens it asks GitHub for the newest release of block it.
//! (`blockit_cloud::update`: one plain GET, nothing about the person is
//! sent). If it is newer, Home shows an "Update available" banner.
//!
//! **Update** downloads that release's MSI into
//! `%LOCALAPPDATA%\blockit\update\` (only from
//! `github.com/cashroy/blockit/releases/download/…`, redirected only to
//! GitHub's hosts, size and SHA-256 as GitHub's API states), then the page
//! asks for the password and approves the update through the service (the
//! uninstall gate), and [`update_install`] checks the file again and starts
//! it with `msiexec` (Windows asks for an administrator's OK). Nothing is
//! installed without the password. The folder is emptied at the next start.
//!
//! macOS (S24): the newest `vX.Y.Z-mac` release's `blockit-X.Y.Z.pkg`, kept
//! in `~/Library/Application Support/blockit/update/`, checked the same
//! way and opened in Installer (which asks for an administrator; the
//! package's preinstall asks the service's gate, so it stops without the
//! approval). Nothing installs silently.

use blockit_cloud::update::{self, Platform, Release};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Serialize)]
pub struct Update {
    version: String,
    /// This build's version.
    current: &'static str,
    url: String,
    /// The release has an installer we can check (else: the page only).
    can_install: bool,
}

/// The release from the last check (the page never chooses what to fetch)
/// and the checked file, once downloaded.
static FOUND: Mutex<Option<(Release, Option<PathBuf>)>> = Mutex::new(None);
static DONE: AtomicU64 = AtomicU64::new(0);
static TOTAL: AtomicU64 = AtomicU64::new(0);

const PLATFORM: Platform = if cfg!(target_os = "macos") {
    Platform::Mac
} else {
    Platform::Windows
};

fn dir() -> Option<PathBuf> {
    crate::os::user_dir().map(|d| d.join("update"))
}

/// At start: delete an installer left from an earlier update (in use only
/// while msiexec runs it, then the delete fails quietly).
pub fn clear_leftovers() {
    if let Some(d) = dir() {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// `Some` when a newer release exists; `None` when up to date, offline, or
/// the releases can't be read (the check is quiet on every failure).
#[tauri::command]
pub async fn update_check() -> Option<Update> {
    tauri::async_runtime::spawn_blocking(|| {
        let http = crate::os::http_with_timeout(8_000).ok()?;
        let rel = update::check(&http, blockit_core::VERSION, PLATFORM).ok()??;
        let out = Update {
            version: rel.version.clone(),
            current: blockit_core::VERSION,
            url: rel.page.clone(),
            can_install: rel.installer.is_some(),
        };
        *FOUND.lock().unwrap_or_else(|p| p.into_inner()) = Some((rel, None));
        Some(out)
    })
    .await
    .ok()
    .flatten()
}

/// Downloads and checks the installer found by [`update_check`].
#[tauri::command]
pub async fn update_download() -> Result<(), String> {
    let rel = FOUND
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .map(|(r, _)| r.clone())
        .ok_or("No update found yet.")?;
    let dir = dir().ok_or("No folder to save the update in.")?;
    DONE.store(0, Ordering::Relaxed);
    TOTAL.store(
        rel.installer.as_ref().map_or(0, |a| a.size),
        Ordering::Relaxed,
    );
    let path = tauri::async_runtime::spawn_blocking(move || {
        update::download(&rel, &dir, &|done, total| {
            DONE.store(done, Ordering::Relaxed);
            TOTAL.store(total, Ordering::Relaxed);
        })
    })
    .await
    .map_err(|e| e.to_string())??;
    if let Some((_, p)) = FOUND.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
        *p = Some(path);
    }
    Ok(())
}

/// Bytes so far and in all, while [`update_download`] runs.
#[tauri::command]
pub fn update_progress() -> (u64, u64) {
    (DONE.load(Ordering::Relaxed), TOTAL.load(Ordering::Relaxed))
}

/// Starts the downloaded installer (the update was approved a moment ago)
/// and closes the app, so its files aren't in use. `/passive`: a progress
/// bar and no Files in Use stop (see `run_uninstaller`).
#[tauri::command]
pub fn update_install(app: tauri::AppHandle) -> Result<(), String> {
    let path = checked_download()?;
    start_installer(&path)?;
    app.exit(0);
    Ok(())
}

/// The downloaded installer, checked again right before it runs.
fn checked_download() -> Result<PathBuf, String> {
    let (rel, path) = FOUND
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .ok_or("No update found yet.")?;
    let (Some(asset), Some(path)) = (rel.installer, path) else {
        return Err("Download the update first.".into());
    };
    // Again, right before it runs: the file must still be the release's.
    if !update::verify_file(&path, &asset) {
        let _ = std::fs::remove_file(&path);
        return Err("The downloaded file changed, so it was deleted. Press Update again.".into());
    }
    Ok(path)
}

/// macOS: open the .pkg in Installer (it asks for an administrator).
#[cfg(target_os = "macos")]
fn start_installer(path: &std::path::Path) -> Result<(), String> {
    let ok = std::process::Command::new("/usr/bin/open")
        .arg("-b")
        .arg("com.apple.installer")
        .arg(path)
        .stdin(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        Ok(())
    } else {
        Err("Couldn't open Installer.".into())
    }
}

#[cfg(windows)]
fn start_installer(path: &std::path::Path) -> Result<(), String> {
    use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED};
    use windows::Win32::UI::Shell::{
        SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, PCWSTR};

    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let system32 = std::path::Path::new(&root).join("System32");
    let msiexec = HSTRING::from(system32.join("msiexec.exe").as_os_str());
    let dir = HSTRING::from(system32.as_os_str());
    let params = HSTRING::from(format!("/i \"{}\" /passive /norestart", path.display()));
    let verb = HSTRING::from("runas");
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(msiexec.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        lpDirectory: PCWSTR(dir.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` is filled in and its strings outlive the call.
    if let Err(e) = unsafe { ShellExecuteExW(&mut info) } {
        return Err(if e.code() == ERROR_CANCELLED.to_hresult() {
            "Windows didn't get an administrator's OK, so nothing changed. \
             The approval lasts 10 minutes: press Install again."
                .into()
        } else {
            format!("Couldn't start the installer: {e}")
        });
    }
    if !info.hProcess.is_invalid() {
        // SAFETY: the handle came from ShellExecuteExW and is closed once.
        let _ = unsafe { CloseHandle(info.hProcess) };
    }
    Ok(())
}

/// Opens the release page from [`update_check`] in the web browser.
#[tauri::command]
pub fn update_open(url: String) -> Result<(), String> {
    // Only our own release pages are ever opened here.
    if !url.starts_with(update::RELEASES_PAGE) || url.contains(['"', ' ', '\\']) {
        return Err("unexpected address".into());
    }
    crate::os::open_url(&url)
}
