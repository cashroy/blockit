//! block it. app: password-gated settings (S9). Later: stats, streaks,
//! account (S12–S15).
//!
//! It's a plain window over `ui/` (HTML/CSS/JS in the house style). It has
//! no tray icon, no autostart and no background work: closing the window
//! ends the process. Everything it shows or changes goes through the
//! service ([`link`]); the app itself stores nothing.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
mod link;

#[cfg(windows)]
use blockit_core::ipc::{ServiceToUi, UiErrorCode, UiToService};

/// The UI's one command: a [`UiToService`] request as JSON in, the
/// service's [`ServiceToUi`] answer as JSON out. Runs off the main thread
/// (`async`): an unlock spends ~50 ms hashing in the service.
#[cfg(windows)]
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

/// Start the installer's uninstall (the service approved it a moment ago)
/// and close, so the app's own files aren't in use. msiexec asks for an
/// administrator's OK itself.
#[cfg(windows)]
#[tauri::command]
fn run_uninstaller(app: tauri::AppHandle) -> Result<(), String> {
    let code = installed_product_code().ok_or(
        "Approved for 10 minutes, but this copy wasn't installed with the block it. installer. \
         Run `blockit-service uninstall` as an administrator instead.",
    )?;
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let msiexec = std::path::Path::new(&root).join(r"System32\msiexec.exe");
    std::process::Command::new(msiexec)
        .args(["/x", &code])
        .spawn()
        .map_err(|e| format!("Couldn't start the uninstaller: {e}"))?;
    app.exit(0);
    Ok(())
}

#[cfg(windows)]
fn main() {
    let r = tauri::Builder::default()
        .manage(link::Link::default())
        .invoke_handler(tauri::generate_handler![service, run_uninstaller])
        .run(tauri::generate_context!());
    if let Err(e) = r {
        eprintln!("blockit: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("blockit: only Windows is supported so far");
}
