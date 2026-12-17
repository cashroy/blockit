//! The few things the app asks of the OS (S24: Windows and macOS): the
//! HTTPS client, random bytes, opening a web page, this computer's name and
//! where the app keeps its per-user files. Everything else is shared.

use std::path::PathBuf;

#[cfg(windows)]
pub type Net = blockit_cloud::winhttp::WinHttp;
#[cfg(target_os = "macos")]
pub type Net = blockit_cloud::machttp::MacHttp;

/// The HTTPS client (20 s per request).
pub fn http() -> Result<Net, String> {
    Net::new().map_err(|e| format!("Couldn't start a connection: {e}"))
}

/// The HTTPS client with its own timeout.
pub fn http_with_timeout(ms: i32) -> Result<Net, String> {
    Net::with_timeout(ms).map_err(|e| format!("Couldn't start a connection: {e}"))
}

/// `"windows"` or `"macos"`, for the page's wording.
#[tauri::command]
pub fn platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else {
        "windows"
    }
}

#[cfg(windows)]
pub fn random_bytes<const N: usize>() -> Result<zeroize::Zeroizing<[u8; N]>, String> {
    use windows::Win32::Security::Cryptography::{
        BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
    };
    let mut b = zeroize::Zeroizing::new([0u8; N]);
    // SAFETY: writes exactly the slice we pass.
    unsafe { BCryptGenRandom(None, &mut b[..], BCRYPT_USE_SYSTEM_PREFERRED_RNG) }
        .ok()
        .map_err(|e| e.to_string())?;
    Ok(b)
}

#[cfg(target_os = "macos")]
pub fn random_bytes<const N: usize>() -> Result<zeroize::Zeroizing<[u8; N]>, String> {
    use std::io::Read;
    let mut b = zeroize::Zeroizing::new([0u8; N]);
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b[..]))
        .map_err(|e| e.to_string())?;
    Ok(b)
}

/// Opens `url` in the default web browser. Callers check the address.
#[cfg(windows)]
pub fn open_url(url: &str) -> Result<(), String> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::HSTRING;
    let (verb, file) = (HSTRING::from("open"), HSTRING::from(url));
    // SAFETY: valid strings that outlive the call.
    let r = unsafe { ShellExecuteW(None, &verb, &file, None, None, SW_SHOWNORMAL) };
    if (r.0 as isize) <= 32 {
        return Err("Couldn't open the web browser.".into());
    }
    Ok(())
}

/// Opens `url` (or a file) with `/usr/bin/open`. Callers check the address.
#[cfg(target_os = "macos")]
pub fn open_url(url: &str) -> Result<(), String> {
    let ok = std::process::Command::new("/usr/bin/open")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        Ok(())
    } else {
        Err("Couldn't open the web browser.".into())
    }
}

/// This computer's name (the default name partners see).
#[cfg(windows)]
pub fn computer_name() -> Option<String> {
    std::env::var("COMPUTERNAME").ok()
}

#[cfg(target_os = "macos")]
pub fn computer_name() -> Option<String> {
    let out = std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// What to call this computer when it has no name.
pub const COMPUTER: &str = if cfg!(target_os = "macos") {
    "Mac"
} else {
    "Windows PC"
};

/// The app's own per-user folder: `%LOCALAPPDATA%\blockit` on Windows (the
/// agent's log is there too), `~/Library/Application Support/blockit` on
/// macOS.
#[cfg(windows)]
pub fn user_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("blockit"))
}

#[cfg(target_os = "macos")]
pub fn user_dir() -> Option<PathBuf> {
    home().map(|h| h.join("Library/Application Support/blockit"))
}

#[cfg(target_os = "macos")]
fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
}

/// The window's browser data (Tauri's identifier folders). On macOS
/// WKWebView keeps it under `~/Library/WebKit` and `~/Library/Caches`.
#[cfg(windows)]
pub fn webview_dirs() -> Vec<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|d| vec![PathBuf::from(d).join("app.blockit.settings")])
        .unwrap_or_default()
}

#[cfg(target_os = "macos")]
pub fn webview_dirs() -> Vec<PathBuf> {
    home()
        .map(|h| {
            vec![
                h.join("Library/WebKit/app.blockit.settings"),
                h.join("Library/Caches/app.blockit.settings"),
            ]
        })
        .unwrap_or_default()
}
