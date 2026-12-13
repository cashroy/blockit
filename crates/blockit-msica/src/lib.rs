//! MSI custom actions for the block it. installer (S11). msiexec loads
//! this DLL from the package's Binary table; `installer/blockit.wxs`
//! schedules the two entry points:
//!
//! - [`BlockitGate`] (deferred, as SYSTEM, right after `InstallInitialize`
//!   on any removal): runs `blockit-service.exe msi-gate [--upgrade]` from
//!   the install folder before anything is stopped or removed. Exit 10 =
//!   not approved in the app: show why and cancel (the uninstall rolls back,
//!   nothing changes). The gate itself stops the service and its agents and
//!   removes the hosts block, browser policies and family DNS.
//! - [`BlockitPurge`] (commit, as SYSTEM, full uninstall only): deletes the
//!   data folder (`%ProgramData%\blockit`), each user's
//!   `%LOCALAPPDATA%\blockit` (agent logs) and the app window's WebView
//!   data (`%LOCALAPPDATA%\app.blockit.settings`) once the uninstall can no
//!   longer roll back. `KEEPSTATS=1` (the app's "Keep my stats" tick, S16d)
//!   keeps `stats.json` and `recall.json` in the data folder.
//!
//! The logic lives in the service exe so it shares the service's code;
//! this DLL only exists to show a message and return the right code.

#![cfg(windows)]

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use windows::Win32::System::ApplicationInstallationAndServicing::{
    INSTALLMESSAGE, INSTALLMESSAGE_ERROR, INSTALLMESSAGE_INFO, MSIHANDLE, MsiCloseHandle,
    MsiCreateRecord, MsiGetPropertyW, MsiProcessMessage, MsiRecordSetStringW,
};
use windows::core::{HSTRING, PWSTR};

const ERROR_SUCCESS: u32 = 0;
const ERROR_INSTALL_USEREXIT: u32 = 1602;
const ERROR_INSTALL_FAILURE: u32 = 1603;
const ERROR_MORE_DATA: u32 = 234;
/// `blockit-service msi-gate` exit code for "not approved" (`gate::EXIT_REFUSED`).
const EXIT_REFUSED: i32 = 10;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MB_OK: i32 = 0x0;
const MB_ICONWARNING: i32 = 0x30;

const REFUSED_TEXT: &str = "block it. can't be removed or updated without your password.\r\n\r\n\
Open block it., go to Password and choose Uninstall (or Allow an update), then try again \
within 10 minutes.\r\n\r\nForgot the password? Ask your partner for an uninstall token and \
enter it on the block it. lock screen.";

fn property(h: MSIHANDLE, name: &str) -> String {
    let name = HSTRING::from(name);
    let mut len = 0u32;
    let mut empty = [0u16; 1];
    // SAFETY: valid handle; a 0-length buffer asks for the size.
    let r = unsafe { MsiGetPropertyW(h, &name, Some(PWSTR(empty.as_mut_ptr())), Some(&mut len)) };
    if r != ERROR_MORE_DATA && r != ERROR_SUCCESS {
        return String::new();
    }
    let mut buf = vec![0u16; len as usize + 1];
    let mut len = buf.len() as u32;
    // SAFETY: buffer sized as passed.
    let r = unsafe { MsiGetPropertyW(h, &name, Some(PWSTR(buf.as_mut_ptr())), Some(&mut len)) };
    if r != ERROR_SUCCESS {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

/// Send a message to the installer: a line in its log (`INFO`) or a box
/// the user sees (`ERROR`, with basic or full UI).
fn message(h: MSIHANDLE, kind: INSTALLMESSAGE, text: &str) -> i32 {
    // SAFETY: plain record calls on a record we own.
    unsafe {
        let rec = MsiCreateRecord(1);
        MsiRecordSetStringW(rec, 0, &HSTRING::from(text));
        let r = MsiProcessMessage(h, kind, rec);
        MsiCloseHandle(rec);
        r
    }
}

fn log(h: MSIHANDLE, text: &str) {
    message(h, INSTALLMESSAGE_INFO, &format!("block it.: {text}"));
}

fn error_box(h: MSIHANDLE, text: &str) {
    message(
        h,
        INSTALLMESSAGE(INSTALLMESSAGE_ERROR.0 | MB_OK | MB_ICONWARNING),
        text,
    );
}

/// `CustomActionData` = `<install folder>|<UPGRADINGPRODUCTCODE>`.
///
/// # Safety
/// Called by msiexec with a valid install handle.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn BlockitGate(h: MSIHANDLE) -> u32 {
    let data = property(h, "CustomActionData");
    let (dir, upgrading) = data.split_once('|').unwrap_or((&data, ""));
    let upgrade = !upgrading.trim().is_empty();
    let exe = Path::new(dir.trim()).join("blockit-service.exe");
    if !exe.is_file() {
        // Nothing of ours to stop (files already gone): let it finish.
        log(h, &format!("{} not found; gate skipped", exe.display()));
        return ERROR_SUCCESS;
    }
    let mut cmd = std::process::Command::new(&exe);
    cmd.arg("msi-gate").creation_flags(CREATE_NO_WINDOW);
    if upgrade {
        cmd.arg("--upgrade");
    }
    let out = match cmd.output() {
        Ok(o) => o,
        Err(e) => {
            log(h, &format!("couldn't run the gate: {e}"));
            error_box(h, &format!("block it. couldn't check the uninstall: {e}"));
            return ERROR_INSTALL_FAILURE;
        }
    };
    for line in String::from_utf8_lossy(&out.stderr).lines() {
        log(h, line);
    }
    match out.status.code() {
        Some(0) => ERROR_SUCCESS,
        Some(EXIT_REFUSED) => {
            error_box(h, REFUSED_TEXT);
            ERROR_INSTALL_USEREXIT
        }
        code => {
            log(h, &format!("gate failed ({code:?})"));
            error_box(
                h,
                "block it. couldn't stop its service for the uninstall. Restart the PC and try again.",
            );
            ERROR_INSTALL_FAILURE
        }
    }
}

/// Files "Keep my stats" leaves in the data folder.
const STATS_FILES: [&str; 2] = ["stats.json", "recall.json"];

/// Every local profile's `AppData\Local\blockit` and the app's WebView data.
fn user_dirs() -> Vec<PathBuf> {
    let Some(users) = std::env::var_os("PUBLIC")
        .map(PathBuf::from)
        .and_then(|p| p.parent().map(Path::to_path_buf))
    else {
        return Vec::new();
    };
    std::fs::read_dir(users)
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|e| {
            let local = e.path().join(r"AppData\Local");
            [local.join("blockit"), local.join("app.blockit.settings")]
        })
        .filter(|p| p.is_dir())
        .collect()
}

/// Delete `dir`, or with `keep`, everything in it but those files.
fn purge(dir: &Path, keep: &[&str]) -> std::io::Result<()> {
    if keep.is_empty() {
        return std::fs::remove_dir_all(dir);
    }
    for e in std::fs::read_dir(dir)?.flatten() {
        let name = e.file_name();
        if keep.iter().any(|k| name.eq_ignore_ascii_case(k)) {
            continue;
        }
        let p = e.path();
        if e.file_type()?.is_dir() {
            std::fs::remove_dir_all(&p)?;
        } else {
            std::fs::remove_file(&p)?;
        }
    }
    Ok(())
}

/// `CustomActionData` = `<data folder>|<KEEPSTATS>`. Never fails the
/// uninstall.
///
/// # Safety
/// Called by msiexec with a valid install handle.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn BlockitPurge(h: MSIHANDLE) -> u32 {
    let raw = property(h, "CustomActionData");
    let (data, keep_stats) = raw.split_once('|').unwrap_or((&raw, ""));
    let data = PathBuf::from(data.trim());
    let keep: &[&str] = if keep_stats.trim() == "1" { &STATS_FILES } else { &[] };
    // Only ever a folder named blockit (a bad property must not wipe
    // anything else).
    let mut dirs: Vec<(PathBuf, &[&str])> = Vec::new();
    if data
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("blockit"))
    {
        dirs.push((data, keep));
    }
    dirs.extend(user_dirs().into_iter().map(|d| (d, &[][..])));
    for (d, keep) in dirs {
        match purge(&d, keep) {
            Ok(()) => log(h, &format!("removed {}", d.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log(h, &format!("couldn't remove {}: {e}", d.display())),
        }
    }
    ERROR_SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_stats_leaves_only_the_stats() {
        let d = std::env::temp_dir().join(format!("blockit-purge-{}", std::process::id())).join("blockit");
        std::fs::create_dir_all(d.join("dev")).unwrap();
        for f in ["stats.json", "recall.json", "config.dat", "events.jsonl", "dev/a.bdev"] {
            std::fs::write(d.join(f), b"x").unwrap();
        }
        purge(&d, &STATS_FILES).unwrap();
        let mut left: Vec<String> = std::fs::read_dir(&d)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["recall.json", "stats.json"]);
        purge(&d, &[]).unwrap();
        assert!(!d.exists());
        let _ = std::fs::remove_dir_all(d.parent().unwrap());
    }
}
