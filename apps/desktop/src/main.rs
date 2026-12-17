//! block it. app: password-gated settings (S9), first-run setup with the
//! sign-in + pairing QR screen, stats and streaks, quotes and Bible
//! verses, and the "I'm struggling" support screen (S15).
//!
//! It's a plain window over `ui/` (HTML/CSS/JS in the house style). It has
//! no autostart and no background work: closing the window ends the
//! process (so no WebView stays in memory). The tray icon is its own small
//! process (`blockit-tray.exe`, S17), which opening the app starts if it
//! isn't running. Everything it shows or changes goes through the
//! service ([`link`]); the app itself stores nothing.
//!
//! macOS (S24): the same window and pages over the service's Unix socket.
//! The menu bar icon is the agent's (it opens this app); the first-run
//! setup also asks for Screen Recording and Accessibility.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(any(windows, target_os = "macos"))]
mod account;
#[cfg(any(windows, target_os = "macos"))]
mod content;
#[cfg(any(windows, target_os = "macos"))]
mod link;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(any(windows, target_os = "macos"))]
mod os;
#[cfg(any(windows, target_os = "macos"))]
mod storage;
#[cfg(any(windows, target_os = "macos"))]
mod update;

#[cfg(any(windows, target_os = "macos"))]
use blockit_core::ipc::{ServiceToUi, UiErrorCode, UiToService};

/// The UI's one command: a [`UiToService`] request as JSON in, the
/// service's [`ServiceToUi`] answer as JSON out. Runs off the main thread
/// (`async`): an unlock spends ~50 ms hashing in the service.
#[cfg(any(windows, target_os = "macos"))]
#[tauri::command(async)]
fn service(link: tauri::State<'_, link::Link>, req: serde_json::Value) -> serde_json::Value {
    let reply = match serde_json::from_value::<UiToService>(req) {
        // The app speaks its own hello on connect.
        Ok(UiToService::Hello { .. }) => ServiceToUi::Error {
            code: UiErrorCode::Internal,
            message: "not a request".into(),
        },
        Ok(r) => link.call(&r),
        Err(e) => ServiceToUi::Error {
            code: UiErrorCode::Internal,
            message: format!("bad request: {e}"),
        },
    };
    serde_json::to_value(reply).unwrap_or_default()
}

/// The MSI's product code, from `HKLM\SOFTWARE\blockit` (written by the
/// installer). `None` for a dev build that wasn't installed.
#[cfg(windows)]
fn installed_product_code() -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::HSTRING;
    let key = HSTRING::from(blockit_core::ipc::INSTALL_REG_KEY);
    let mut buf = [0u16; 64];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: buffer and length match; strings are nul-terminated.
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &key,
            &HSTRING::from("ProductCode"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    if r.is_err() {
        return None;
    }
    let code = String::from_utf16_lossy(&buf[..(len as usize / 2)])
        .trim_end_matches('\0')
        .to_string();
    // `{8-4-4-4-12}`: never pass anything else to msiexec.
    let ok = code.len() == 38
        && code.starts_with('{')
        && code.ends_with('}')
        && code[1..37]
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c == '-');
    ok.then_some(code)
}

/// Started by Windows' "Uninstall" (Settings > Apps): the installer points
/// the Apps entry at `blockit.exe --uninstall`, so people land on the
/// password form instead of a raw msiexec that would only refuse.
#[cfg(any(windows, target_os = "macos"))]
#[tauri::command]
fn launched_for_uninstall() -> bool {
    std::env::args().skip(1).any(|a| a == "--uninstall")
}

/// S15: started by a block card's "I'm struggling" button: open straight
/// on the support screen (no password).
#[cfg(any(windows, target_os = "macos"))]
#[tauri::command]
fn launched_for_struggling() -> bool {
    std::env::args().skip(1).any(|a| a == "--struggling")
}

/// S17: started by the tray's "Pause…": the unlock screen says why.
#[cfg(any(windows, target_os = "macos"))]
#[tauri::command]
fn launched_for_pause() -> bool {
    std::env::args().skip(1).any(|a| a == "--pause")
}

/// Start the installer's uninstall (the service approved it a moment ago)
/// and close, so the app's own files aren't in use.
///
/// Elevated (`runas`: Windows asks for an administrator's OK here, so a
/// "No" is reported in the app) and `/passive`: a progress bar, no modal
/// dialogs. With a full UI, Windows Installer's files-in-use check lists the
/// agents and stops for Retry/Ignore before the gate (which stops them
/// itself) has run.
#[cfg(windows)]
#[tauri::command]
fn run_uninstaller(app: tauri::AppHandle, keep_stats: Option<bool>) -> Result<(), String> {
    use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED};
    use windows::Win32::UI::Shell::{
        SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, PCWSTR};

    let code = installed_product_code().ok_or(
        "Approved for 10 minutes, but this copy wasn't installed with the block it. installer. \
         Run `blockit-service uninstall` as an administrator instead.",
    )?;
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let system32 = std::path::Path::new(&root).join("System32");
    let msiexec = HSTRING::from(system32.join("msiexec.exe").as_os_str());
    // Not the app's own working folder (the Start menu entry starts it in
    // the install folder): msiexec holding it open left it behind, empty.
    let dir = HSTRING::from(system32.as_os_str());
    // S16d: "Keep my stats" keeps stats.json and recall.json (msica).
    let keep = if keep_stats == Some(true) {
        " KEEPSTATS=1"
    } else {
        ""
    };
    let params = HSTRING::from(format!("/x {code} /passive /norestart{keep}"));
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
            "Windows didn't get an administrator's OK, so nothing was removed. \
             The approval lasts 10 minutes: try again."
                .into()
        } else {
            format!("Couldn't start the uninstaller: {e}")
        });
    }
    if !info.hProcess.is_invalid() {
        // SAFETY: the handle came from ShellExecuteExW and is closed once.
        let _ = unsafe { CloseHandle(info.hProcess) };
    }
    app.exit(0);
    Ok(())
}

#[cfg(any(windows, target_os = "macos"))]
fn main() {
    // S16d: the Storage page asked to clear the window's cache (in use
    // while the window was open).
    storage::clear_pending();
    // S21: an installer downloaded by an earlier Update.
    update::clear_leftovers();
    // S17: opening the app undoes the tray's "Quit" and brings it back
    // (Windows; on macOS the menu bar icon is the agent's, always there).
    #[cfg(windows)]
    if !launched_for_uninstall()
        && let Some(dir) = std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(std::path::PathBuf::from))
    {
        blockit_core::tray::set_quit(false);
        blockit_core::tray::ensure(&dir, false);
    }
    let r = tauri::Builder::default()
        .manage(link::Link::default())
        .invoke_handler(tauri::generate_handler![
            service,
            run_uninstaller,
            launched_for_uninstall,
            launched_for_struggling,
            launched_for_pause,
            os::platform,
            open_permission,
            account::account_pair,
            account::account_pair_finish,
            account::account_pair_cancel,
            account::account_sign_up,
            account::google_pair,
            account::computer_name,
            content::bible_books,
            content::bible_chapter,
            content::suggested_verses,
            content::quote_pack,
            content::verse_text,
            storage::local_storage,
            storage::clear_local_store,
            update::update_check,
            update::update_download,
            update::update_progress,
            update::update_install,
            update::update_open
        ])
        .run(tauri::generate_context!());
    if let Err(e) = r {
        eprintln!("blockit: {e}");
        std::process::exit(1);
    }
}

/// macOS: run the uninstaller as an administrator (macOS asks for an
/// administrator's password; the service approved it a moment ago).
#[cfg(target_os = "macos")]
#[tauri::command(async)]
fn run_uninstaller(app: tauri::AppHandle, keep_stats: Option<bool>) -> Result<(), String> {
    mac::uninstall(keep_stats == Some(true))?;
    app.exit(0);
    Ok(())
}

/// S24: open the System Settings page for one permission.
#[cfg(target_os = "macos")]
#[tauri::command]
fn open_permission(which: String) -> Result<(), String> {
    mac::open_permission(&which)
}

#[cfg(windows)]
#[tauri::command]
fn open_permission(_which: String) -> Result<(), String> {
    Err("Windows doesn't need this.".into())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn main() {
    eprintln!("blockit: only Windows and macOS are supported so far");
}
