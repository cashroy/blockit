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

#[cfg(windows)]
fn main() {
    let r = tauri::Builder::default()
        .manage(link::Link::default())
        .invoke_handler(tauri::generate_handler![service])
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
