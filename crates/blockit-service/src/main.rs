//! blockit-service: the Windows service (SYSTEM, session 0). Starts the
//! agent in every logged-on user session and restarts it if it dies or
//! hangs; owns the config (sent to agents over the named pipe), the recall
//! counts and the local event log; serves the settings app (password, sealed
//! config, pause; S9); keeps SafeSearch in the hosts file, browser
//! policies and family DNS in place (S10, `protect` + `win::enforce`).
//! Uninstall gate (S11, `gate`). Supabase sync (S13, `cloud` + `win::cloud`).
//!
//! Usage:
//!   blockit-service                    run as the service (the SCM starts it)
//!   blockit-service --console [--no-launch] [--enforce]
//!                                      run in this console until Ctrl+C,
//!                                      data in %LOCALAPPDATA%\blockit\service;
//!                                      starts the agent in this session, or
//!                                      with --no-launch accepts an agent you
//!                                      start yourself; system protections
//!                                      are only previewed (files in the data
//!                                      folder) unless --enforce (elevated),
//!                                      and removed again on Ctrl+C
//!   blockit-service msi-gate [--upgrade]
//!                                      the uninstall gate the MSI runs as
//!                                      SYSTEM (S11): exit 0 = go ahead
//!                                      (service stopped, protections
//!                                      removed unless --upgrade), 10 = no
//!                                      approval from the app
//!   blockit-service install | uninstall | start
//!                                      dev helpers (elevated); uninstall
//!                                      goes through the same gate
//!
//! macOS (S19, `mac`): a root launch daemon on a Unix socket.
//!   blockit-service                    run as the daemon (launchd starts it)
//!   blockit-service --console          run as you until Ctrl+C: data in
//!                                      $TMPDIR/blockit-service-dev, the dev
//!                                      socket, and the blockit-agent next
//!                                      to this exe may connect
//!   blockit-service pkg-gate [--upgrade]
//!                                      the uninstall/update gate the .pkg
//!                                      and uninstall.sh run as root: exit
//!                                      0 = go ahead, 10 = no approval

pub mod cloud;
pub mod gate;
pub mod log;
pub mod protect;
pub mod state;
pub mod ui;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
mod win;

#[cfg(windows)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |f: &str| args.iter().any(|a| a == f);
    let r = match args.first().map(String::as_str) {
        Some("--console") => win::svc::run_console(!has("--no-launch"), has("--enforce")),
        Some("install") => win::svc::install(),
        Some("uninstall") => win::svc::uninstall(),
        Some("start") => win::svc::start(),
        Some("msi-gate") => match win::svc::msi_gate(has("--upgrade")) {
            Ok(0) => Ok(()),
            Ok(code) => std::process::exit(code),
            Err(e) => Err(e),
        },
        Some("--version") => {
            println!(
                "blockit-service {} (protocol {}, config v{})",
                blockit_core::VERSION,
                blockit_core::ipc::PROTOCOL_VERSION,
                blockit_core::config::CONFIG_VERSION,
            );
            Ok(())
        }
        None => win::svc::run_service().map_err(|e| {
            if e.raw_os_error() == Some(1063) {
                std::io::Error::other(
                    "not started by the service manager; use --console to run it by hand",
                )
            } else {
                e
            }
        }),
        Some(other) => Err(std::io::Error::other(format!("unknown argument {other}"))),
    };
    if let Err(e) = r {
        eprintln!("blockit-service: {e}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "macos")]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |f: &str| args.iter().any(|a| a == f);
    let r = match args.first().map(String::as_str) {
        None => mac::serve(false),
        Some("--console") => mac::serve(true),
        Some("pkg-gate") => match mac::pkg_gate(has("--upgrade")) {
            Ok(0) => Ok(()),
            Ok(code) => std::process::exit(code),
            Err(e) => Err(e),
        },
        Some("--version") => {
            println!(
                "blockit-service {} (protocol {}, config v{})",
                blockit_core::VERSION,
                blockit_core::ipc::PROTOCOL_VERSION,
                blockit_core::config::CONFIG_VERSION,
            );
            Ok(())
        }
        Some(other) => Err(std::io::Error::other(format!("unknown argument {other}"))),
    };
    if let Err(e) = r {
        eprintln!("blockit-service: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn main() {
    eprintln!("blockit-service: only Windows and macOS are supported");
    std::process::exit(1);
}
