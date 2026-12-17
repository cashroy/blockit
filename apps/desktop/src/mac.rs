//! S24, macOS only: removing block it. and the permission pages.

use std::process::{Command, Stdio};

/// Where the package puts the uninstaller (root-owned).
const UNINSTALL: &str = "/Library/Application Support/blockit/uninstall.sh";

/// Run the uninstaller as an administrator: macOS shows its own password
/// prompt. The service approved the removal a moment ago (its gate).
pub fn uninstall(keep_stats: bool) -> Result<(), String> {
    if !std::path::Path::new(UNINSTALL).exists() {
        return Err(
            "Approved for 10 minutes, but this copy wasn't installed with the \
                    block it. package. Remove it by hand instead."
                .into(),
        );
    }
    let arg = if keep_stats { " --keep-stats" } else { "" };
    // Fixed text only: no user input reaches the shell.
    let script = format!(
        "do shell script (quoted form of \"{UNINSTALL}\") & \"{arg}\" with administrator privileges"
    );
    let out = Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .stdin(Stdio::null())
        .output()
        .map_err(|_| "Couldn't start the uninstaller.".to_string())?;
    if out.status.success() {
        return Ok(());
    }
    // osascript: -128 is "User canceled."
    let err = String::from_utf8_lossy(&out.stderr);
    Err(if err.contains("-128") {
        "macOS didn't get an administrator's OK, so nothing was removed. \
         The approval lasts 10 minutes: try again."
            .into()
    } else {
        "The uninstaller stopped before it finished. Try again.".into()
    })
}

/// Open System Settings at one privacy page: `screen` (Screen Recording)
/// or `accessibility`.
pub fn open_permission(which: &str) -> Result<(), String> {
    let pane = match which {
        "screen" => "Privacy_ScreenCapture",
        "accessibility" => "Privacy_Accessibility",
        _ => return Err("unknown permission".into()),
    };
    let url = format!("x-apple.systempreferences:com.apple.preference.security?{pane}");
    crate::os::open_url(&url)
}
