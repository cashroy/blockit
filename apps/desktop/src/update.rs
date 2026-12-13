//! S17 update check: asks GitHub for the newest release of block it. and, if
//! it is newer than this build, the app shows a link to its page. Nothing is
//! downloaded or installed here: an update goes through the uninstall gate
//! ("Allow an update" + password), so the person runs the new MSI themself.
//!
//! Only runs when the app is opened (no background traffic). The request
//! carries no data about the person: a plain GET with the app's user agent.

use blockit_cloud::http::{Http, Method, Request};
use blockit_cloud::winhttp::WinHttp;
use serde::Serialize;

const LATEST: &str = "https://api.github.com/repos/cashroy/blockit/releases/latest";
const RELEASES: &str = "https://github.com/cashroy/blockit/releases/";

#[derive(Serialize)]
pub struct Update {
    version: String,
    url: String,
}

/// `Some` when a newer release exists; `None` when up to date, offline, or
/// the releases can't be read (the check is quiet on every failure).
#[tauri::command]
pub async fn update_check() -> Option<Update> {
    tauri::async_runtime::spawn_blocking(check)
        .await
        .ok()
        .flatten()
}

fn check() -> Option<Update> {
    let http = WinHttp::with_timeout(8_000).ok()?;
    let r = http
        .send(&Request {
            method: Method::Get,
            url: LATEST.into(),
            headers: vec![("Accept".into(), "application/vnd.github+json".into())],
            body: None,
        })
        .ok()?;
    if r.status != 200 {
        return None;
    }
    newer(&r.body, blockit_core::VERSION)
}

fn newer(body: &[u8], current: &str) -> Option<Update> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    if v["draft"].as_bool() == Some(true) || v["prerelease"].as_bool() == Some(true) {
        return None;
    }
    let tag = v["tag_name"].as_str()?;
    let url = v["html_url"].as_str()?;
    let version = tag.trim_start_matches('v');
    if !url.starts_with(RELEASES) || parse(version)? <= parse(current)? {
        return None;
    }
    Some(Update {
        version: version.into(),
        url: url.into(),
    })
}

fn parse(v: &str) -> Option<(u32, u32, u32)> {
    let mut it = v.split('.').map(|p| p.parse::<u32>().ok());
    let r = (it.next()??, it.next()??, it.next()??);
    it.next().is_none().then_some(r)
}

/// Opens the release page from [`update_check`] in the web browser.
#[tauri::command]
pub fn update_open(url: String) -> Result<(), String> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::HSTRING;
    // Only our own release pages are ever opened here.
    if !url.starts_with(RELEASES) || url.contains(['"', ' ', '\\']) {
        return Err("unexpected address".into());
    }
    let (verb, file) = (HSTRING::from("open"), HSTRING::from(url));
    // SAFETY: valid strings that outlive the call.
    let r = unsafe { ShellExecuteW(None, &verb, &file, None, None, SW_SHOWNORMAL) };
    if (r.0 as isize) <= 32 {
        return Err("Couldn't open the web browser.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(tag: &str) -> Vec<u8> {
        format!(r#"{{"tag_name":"{tag}","html_url":"{RELEASES}tag/{tag}","draft":false,"prerelease":false}}"#)
            .into_bytes()
    }

    #[test]
    fn only_newer_releases() {
        assert_eq!(newer(&rel("v0.1.8"), "0.1.7").unwrap().version, "0.1.8");
        assert_eq!(newer(&rel("0.2.0"), "0.1.7").unwrap().version, "0.2.0");
        assert!(newer(&rel("v0.1.7"), "0.1.7").is_none());
        assert!(newer(&rel("v0.1.6"), "0.1.7").is_none());
        assert!(newer(&rel("v0.1.10"), "0.1.9").is_some());
        assert!(newer(&rel("models-1"), "0.1.7").is_none());
        assert!(newer(b"not json", "0.1.7").is_none());
    }

    #[test]
    fn foreign_links_ignored() {
        let b = br#"{"tag_name":"v9.0.0","html_url":"https://evil.example/x"}"#;
        assert!(newer(b, "0.1.7").is_none());
    }
}
