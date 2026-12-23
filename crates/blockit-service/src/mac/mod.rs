//! macOS service (S19): a root launch daemon (`uk.cashroy.blockit.service`)
//! that owns the config, the password gate, the stats and the event log,
//! and serves agents and the settings app over a Unix socket
//! ([`blockit_core::sock::SOCK_PATH`]). Agents are started per user by
//! launchd (`uk.cashroy.blockit.agent`, a LaunchAgent with KeepAlive), so
//! unlike Windows the service doesn't supervise them; it only checks that
//! a connecting agent is the installed binary.
//!
//! Online features (S24) run the Windows cloud worker's own file
//! ([`cloud`]). Not on macOS yet (see ROADMAP "Still open"): hosts/DNS
//! protection, dev frames, the Storage page.

#[path = "../win/cloud.rs"]
pub mod cloud;
pub mod run;
pub mod store;

use crate::slog;
use crate::state::{EventLog, Record, SealedConfig, unix_ms};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

/// Where the .pkg installs everything (root-owned).
pub const INSTALL_DIR: &str = "/Library/Application Support/blockit";

pub fn installed_agent() -> PathBuf {
    PathBuf::from(INSTALL_DIR).join("bin/blockit-agent")
}

/// The service's data: `INSTALL_DIR/data` (root-only), or a folder in the
/// user's temp dir in `--console` mode.
pub fn data_dir(console: bool) -> PathBuf {
    if console {
        std::env::temp_dir().join("blockit-service-dev")
    } else {
        PathBuf::from(INSTALL_DIR).join("data")
    }
}

static STOP: AtomicBool = AtomicBool::new(false);
static STOP_SIG: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

extern "C" fn on_signal(sig: std::ffi::c_int) {
    STOP_SIG.store(sig, Ordering::Relaxed);
    STOP.store(true, Ordering::Relaxed);
}

unsafe extern "C" {
    fn signal(sig: std::ffi::c_int, handler: extern "C" fn(std::ffi::c_int)) -> usize;
}

const SIGINT: std::ffi::c_int = 2;
const SIGTERM: std::ffi::c_int = 15;

pub fn stopping() -> bool {
    STOP.load(Ordering::Relaxed)
}

/// A manual-reset flag a thread can sleep on (the Windows event's job).
#[derive(Debug, Default)]
pub struct Signal {
    on: std::sync::Mutex<bool>,
    cv: std::sync::Condvar,
}

impl Signal {
    fn guard(&self) -> std::sync::MutexGuard<'_, bool> {
        self.on.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn set(&self) {
        *self.guard() = true;
        self.cv.notify_all();
    }

    pub fn reset(&self) {
        *self.guard() = false;
    }

    pub fn is_set(&self) -> bool {
        *self.guard()
    }

    /// Until set or `d` passes.
    pub fn wait(&self, d: std::time::Duration) {
        let g = self.guard();
        let _ = self.cv.wait_timeout_while(g, d, |on| !*on);
    }
}

/// Run until SIGTERM (launchd stop) or Ctrl+C. `console`: data in the temp
/// dir, the dev socket, and any `blockit-agent` next to this exe may
/// connect.
pub fn serve(console: bool) -> std::io::Result<()> {
    let data = data_dir(console);
    store::secure_dir(&data)?;
    crate::log::init(Some(data.join("service.log")), console);
    // An approval is for the uninstall/update that follows it, not for
    // later (a restart means that one finished or was rolled back).
    crate::gate::remove_ticket(&data);
    if !console && blockit_core::sock::euid() != 0 {
        return Err(std::io::Error::other(
            "the service runs as root under launchd; use --console to run it by hand",
        ));
    }
    // SAFETY: installs an async-signal-safe handler (atomic stores only).
    unsafe {
        signal(SIGINT, on_signal);
        signal(SIGTERM, on_signal);
    }
    let agent = if console {
        std::env::current_exe()?.with_file_name("blockit-agent")
    } else {
        installed_agent()
    };
    let sock = if console {
        blockit_core::sock::dev_sock_path()
    } else {
        PathBuf::from(blockit_core::sock::SOCK_PATH)
    };
    let ctx = std::sync::Arc::new(run::Ctx::new(console, agent, data)?);
    run::run(ctx, &sock)
}

/// The uninstall/update gate the .pkg's preinstall script and
/// `uninstall.sh` run as root: 0 = go ahead, 10 = no approval from the app.
pub fn pkg_gate(upgrade: bool) -> std::io::Result<i32> {
    use crate::gate::{self, Verdict};
    let data = data_dir(false);
    if !data.exists() {
        // Nothing installed yet: a first install.
        return Ok(0);
    }
    crate::log::init(Some(data.join("service.log")), true);
    let events = EventLog {
        path: data.join("events.jsonl"),
        max_bytes: 1024 * 1024,
    };
    let loaded = SealedConfig::new(data.clone(), store::RootDir).load();
    let ticket = gate::read_ticket(&data, &store::RootDir);
    let what = if upgrade { "update" } else { "uninstall" };
    match gate::decide(&loaded, ticket.as_ref(), unix_ms(), upgrade) {
        Verdict::Refuse(why) => {
            slog!("{what} refused: {why}");
            let _ = events.append(&Record::UninstallRefused {
                at_ms: unix_ms(),
                by: "installer".into(),
            });
            Ok(gate::EXIT_REFUSED)
        }
        Verdict::Allow(why) => {
            slog!("{what} allowed: {why}");
            let _ = events.append(&Record::UninstallStarted {
                at_ms: unix_ms(),
                upgrade,
            });
            Ok(0)
        }
    }
}

pub(crate) fn stop_reason() -> &'static str {
    match STOP_SIG.load(Ordering::Relaxed) {
        SIGINT => "console",
        _ => "stop",
    }
}
