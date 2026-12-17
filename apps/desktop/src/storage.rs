//! S16d Storage page, the part kept under this user account (the service
//! sizes its own stores): the screen checker's log and the app window's
//! browser data. Worked out only while the page is open.
//!
//! macOS (S24): the agent logs to launchd (no file of ours), so the log
//! row reads 0; the window's data is WKWebView's folders.

use blockit_core::storage::{self, AGENT_LOG_CAP, StoreId, StoreItem};
use std::path::PathBuf;

/// `%LOCALAPPDATA%\blockit` (agent logs) on Windows.
fn agent_dir() -> Option<PathBuf> {
    crate::os::user_dir()
}

/// Marker: clear the WebView data the next time the app opens (it's in
/// use while the window is open).
fn clear_marker() -> Option<PathBuf> {
    agent_dir().map(|d| d.join("clear-app-cache"))
}

/// Called first thing in `main`, before the window (and WebView) start.
pub fn clear_pending() {
    if let Some(m) = clear_marker()
        && m.exists()
    {
        for w in crate::os::webview_dirs() {
            // Windows: WebView2's folder; macOS: WKWebView's whole folders.
            if cfg!(windows) {
                let _ = std::fs::remove_dir_all(w.join("EBWebView"));
            } else {
                let _ = std::fs::remove_dir_all(w);
            }
        }
        let _ = std::fs::remove_file(m);
    }
}

#[derive(serde::Serialize)]
pub struct LocalItem {
    #[serde(flatten)]
    item: StoreItem,
    /// The cache is cleared the next time the app opens.
    pending: bool,
}

#[tauri::command(async)]
pub fn local_storage() -> Vec<LocalItem> {
    let logs: Vec<PathBuf> = agent_dir()
        .map(|d| vec![d.join("agent.log"), d.join("agent.old.log")])
        .unwrap_or_default();
    let (b, n) = storage::files_usage(&logs);
    let cache = crate::os::webview_dirs()
        .iter()
        .map(|d| storage::dir_usage(d))
        .fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    let pending = clear_marker().is_some_and(|m| m.exists());
    vec![
        LocalItem {
            item: StoreItem {
                id: StoreId::AgentLog,
                bytes: b,
                files: n,
                cap_bytes: Some(AGENT_LOG_CAP),
                cap_days: None,
                needed: false,
            },
            pending: false,
        },
        LocalItem {
            item: StoreItem {
                id: StoreId::AppCache,
                bytes: cache.0,
                files: cache.1,
                cap_bytes: None,
                cap_days: None,
                needed: false,
            },
            pending,
        },
    ]
}

#[tauri::command(async)]
pub fn clear_local_store(store: StoreId) -> Result<(), String> {
    match store {
        StoreId::AgentLog => {
            let d = agent_dir().ok_or("no profile folder")?;
            // The running checker holds agent.log open (append mode): empty it.
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .open(d.join("agent.log"))
                .and_then(|f| f.set_len(0));
            storage::delete_files(&[d.join("agent.old.log")]);
            Ok(())
        }
        StoreId::AppCache => {
            let m = clear_marker().ok_or("no profile folder")?;
            if let Some(p) = m.parent() {
                std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
            }
            std::fs::write(m, b"").map_err(|e| e.to_string())
        }
        _ => Err("not kept by the app".into()),
    }
}
