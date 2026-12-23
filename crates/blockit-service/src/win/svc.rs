//! Service Control Manager glue, the data folder, the MSI's uninstall gate
//! (`msi-gate`, S11) and dev install/uninstall.
//!
//! `install`/`uninstall` here are for development and testing (they need an
//! elevated prompt). The MSI (`installer/`) does the real install: service,
//! ACLs on the install and data folders, Start menu entry. Both uninstall
//! paths go through the same gate ([`crate::gate`]).

use crate::slog;
use crate::win::launch::Launcher;
use crate::win::run::{self, Ctx};
use blockit_core::ipc::SERVICE_NAME;
use blockit_core::pipe::{SecurityDescriptor, wide, win_io};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{ERROR_CALL_NOT_IMPLEMENTED, NO_ERROR};
use windows::Win32::Security::{
    DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
    SetFileSecurityW,
};
use windows::Win32::System::Services::{
    ChangeServiceConfig2W, CloseServiceHandle, ControlService, CreateServiceW, DeleteService,
    OpenSCManagerW, OpenServiceW, QueryServiceStatus, RegisterServiceCtrlHandlerExW, SC_ACTION,
    SC_ACTION_RESTART, SC_HANDLE, SC_MANAGER_ALL_ACCESS, SERVICE_ACCEPT_SESSIONCHANGE,
    SERVICE_ACCEPT_POWEREVENT, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_ALL_ACCESS, SERVICE_AUTO_START,
    SERVICE_CHANGE_CONFIG, SERVICE_CONFIG_DESCRIPTION, SERVICE_CONFIG_FAILURE_ACTIONS,
    SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_POWEREVENT, SERVICE_CONTROL_SESSIONCHANGE, SERVICE_CONTROL_SHUTDOWN,
    SERVICE_CONTROL_STOP, SERVICE_DESCRIPTIONW, SERVICE_ERROR_NORMAL, SERVICE_FAILURE_ACTIONSW,
    SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START, SERVICE_START_PENDING, SERVICE_STATUS,
    SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING, SERVICE_STOPPED,
    SERVICE_TABLE_ENTRYW, SERVICE_USER_DEFINED_CONTROL, SERVICE_WIN32_OWN_PROCESS,
    StartServiceCtrlDispatcherW, StartServiceW,
};
use windows::core::{PCWSTR, PWSTR};

/// Custom control: tell agents to exit, remove the system protections,
/// then stop (uninstall). Only callers with `SERVICE_USER_DEFINED_CONTROL`
/// (admins) can send it, and it's ignored without an approval ticket.
pub const CONTROL_SHUTDOWN_AGENTS: u32 = 128;
/// Custom control: tell agents to exit and stop, keeping the protections
/// (update: the new version takes over). Same approval rule.
pub const CONTROL_UPGRADE: u32 = 129;

/// Service DACL: Windows' default plus `SERVICE_START` (RP) for interactive
/// users, so an agent can start a stopped service again (the agent half of
/// the mutual watchdog). Users still can't stop it.
const SERVICE_SDDL: &str = "D:(A;;CCLCSWRPWPDTLOCRRC;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)\
(A;;CCLCSWRPLOCRRC;;;IU)(A;;CCLCSWLOCRRC;;;SU)";
/// Data folder: SYSTEM + Administrators only, not inherited from ProgramData
/// (whose default lets users create files). Users get config via the pipe.
const DATA_SDDL: &str = "O:SYD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

static CTX: OnceLock<Arc<Ctx>> = OnceLock::new();
static STATUS: AtomicUsize = AtomicUsize::new(0);

pub fn agent_exe() -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    Ok(exe.with_file_name("blockit-agent.exe"))
}

/// `%ProgramData%\blockit` (service) or `%LOCALAPPDATA%\blockit\service`
/// (`--console`).
pub fn data_dir(console: bool) -> PathBuf {
    let var = if console {
        "LOCALAPPDATA"
    } else {
        "ProgramData"
    };
    let base =
        std::env::var_os(var).map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from);
    if console {
        base.join("blockit").join("service")
    } else {
        base.join("blockit")
    }
}

/// Create the data folder; as the service, lock it down to SYSTEM + admins
/// (also when it already existed: someone may have pre-created it).
fn prepare_data_dir(dir: &Path, secure: bool) {
    if let Err(e) = std::fs::create_dir_all(dir) {
        slog!("data folder {}: {e}", dir.display());
        return;
    }
    if !secure {
        return;
    }
    let r = SecurityDescriptor::from_sddl(DATA_SDDL).map(|sd| {
        let w = wide(&dir.to_string_lossy());
        // SAFETY: valid path and descriptor.
        unsafe {
            SetFileSecurityW(
                PCWSTR(w.as_ptr()),
                OWNER_SECURITY_INFORMATION
                    | DACL_SECURITY_INFORMATION
                    | PROTECTED_DACL_SECURITY_INFORMATION,
                sd.raw(),
            )
        }
        .as_bool()
    });
    if !matches!(r, Ok(true)) {
        slog!(
            "couldn't secure {}: {}",
            dir.display(),
            io::Error::last_os_error()
        );
    }
}

fn build_ctx(launcher: Launcher, launch: bool, enforce: bool) -> io::Result<Arc<Ctx>> {
    let console = launcher == Launcher::Console;
    let data = data_dir(console);
    crate::log::init(Some(data.join("service.log")), console);
    prepare_data_dir(&data, !console);
    // An approval is for the uninstall/update that follows it, not for
    // later (a restart means that one finished or was rolled back).
    crate::gate::remove_ticket(&data);
    Ok(Arc::new(Ctx::new(
        launcher,
        launch,
        enforce,
        agent_exe()?,
        data,
    )?))
}

/// `--console [--no-launch] [--enforce]`: run in this console until
/// Ctrl+C. System protections are a preview unless `enforce` (elevated).
pub fn run_console(launch: bool, enforce: bool) -> io::Result<()> {
    let ctx = build_ctx(Launcher::Console, launch, enforce)?;
    let _ = CTX.set(ctx.clone());
    unsafe extern "system" fn on_ctrl(_: u32) -> windows::core::BOOL {
        if let Some(c) = CTX.get() {
            c.stop.set();
        }
        true.into()
    }
    // SAFETY: plain function pointer, valid for the process lifetime.
    unsafe {
        let _ = windows::Win32::System::Console::SetConsoleCtrlHandler(Some(on_ctrl), true);
    }
    run::run(ctx);
    Ok(())
}

fn set_status(state: SERVICE_STATUS_CURRENT_STATE, wait_hint_ms: u32) {
    let h = STATUS.load(Ordering::Relaxed);
    if h == 0 {
        return;
    }
    let accepted = if state == SERVICE_RUNNING {
        SERVICE_ACCEPT_STOP
            | SERVICE_ACCEPT_SHUTDOWN
            | SERVICE_ACCEPT_SESSIONCHANGE
            | SERVICE_ACCEPT_POWEREVENT
    } else {
        0
    };
    let st = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: accepted,
        dwWin32ExitCode: 0,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: wait_hint_ms,
    };
    // SAFETY: handle from RegisterServiceCtrlHandlerExW.
    unsafe {
        let _ = windows::Win32::System::Services::SetServiceStatus(
            SERVICE_STATUS_HANDLE(h as *mut _),
            &st,
        );
    }
}

unsafe extern "system" fn handler(
    control: u32,
    event: u32,
    _data: *mut core::ffi::c_void,
    _context: *mut core::ffi::c_void,
) -> u32 {
    let ctx = CTX.get();
    match control {
        SERVICE_CONTROL_STOP
        | SERVICE_CONTROL_SHUTDOWN
        | CONTROL_SHUTDOWN_AGENTS
        | CONTROL_UPGRADE => {
            if let Some(c) = ctx {
                if control == CONTROL_SHUTDOWN_AGENTS || control == CONTROL_UPGRADE {
                    if !c.uninstall_allowed(control == CONTROL_UPGRADE) {
                        return NO_ERROR.0;
                    }
                    c.shutdown_agents.store(true, Ordering::Relaxed);
                    c.remove_protection
                        .store(control == CONTROL_SHUTDOWN_AGENTS, Ordering::Relaxed);
                    slog!(
                        "{} control accepted: agents exit, protections {}",
                        if control == CONTROL_UPGRADE {
                            "update"
                        } else {
                            "uninstall"
                        },
                        if control == CONTROL_UPGRADE {
                            "stay"
                        } else {
                            "removed"
                        }
                    );
                }
                let reason = match control {
                    SERVICE_CONTROL_SHUTDOWN => "shutdown",
                    CONTROL_SHUTDOWN_AGENTS => "uninstall",
                    CONTROL_UPGRADE => "update",
                    _ => "stop",
                };
                *c.stop_reason.lock().unwrap_or_else(|p| p.into_inner()) = Some(reason);
                set_status(SERVICE_STOP_PENDING, 10_000);
                c.stop.set();
            }
            NO_ERROR.0
        }
        SERVICE_CONTROL_SESSIONCHANGE => {
            if let Some(c) = ctx {
                c.wake.set();
            }
            NO_ERROR.0
        }
        SERVICE_CONTROL_POWEREVENT => {
            // S13: tell partners about sleep before the network goes, so a
            // sleeping PC isn't reported as silent.
            use windows::Win32::UI::WindowsAndMessaging::{PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND};
            if let Some(c) = ctx {
                let at_ms = crate::state::unix_ms();
                match event {
                    PBT_APMSUSPEND => {
                        c.record(&crate::state::Record::Suspend { at_ms });
                        c.cloud.flush_now.store(true, Ordering::Relaxed);
                        c.cloud_wake.set();
                    }
                    PBT_APMRESUMEAUTOMATIC => {
                        c.record(&crate::state::Record::Wake { at_ms });
                        c.cloud_wake.set();
                    }
                    _ => {}
                }
            }
            NO_ERROR.0
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR.0,
        _ => ERROR_CALL_NOT_IMPLEMENTED.0,
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    let name = wide(SERVICE_NAME);
    // SAFETY: valid name; handler is a plain function.
    let Ok(h) =
        (unsafe { RegisterServiceCtrlHandlerExW(PCWSTR(name.as_ptr()), Some(handler), None) })
    else {
        return;
    };
    STATUS.store(h.0 as usize, Ordering::Relaxed);
    set_status(SERVICE_START_PENDING, 5000);
    match build_ctx(Launcher::Service, true, true) {
        Ok(ctx) => {
            let _ = CTX.set(ctx.clone());
            set_status(SERVICE_RUNNING, 0);
            ensure_recovery();
            // A panic in the loop must not leave the SCM thinking we run.
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run::run(ctx)));
            if r.is_err() {
                slog!("service loop panicked; stopping (the SCM restarts us)");
                // Exit non-zero without reporting STOPPED, so the SCM's
                // failure actions restart the service.
                std::process::exit(1);
            }
        }
        Err(e) => slog!("can't start: {e}"),
    }
    set_status(SERVICE_STOPPED, 0);
}

/// Hand the main thread to the SCM. Fails with 1063 when not started by
/// the SCM (someone ran the exe by hand).
pub fn run_service() -> io::Result<()> {
    let mut name = wide(SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(name.as_mut_ptr()),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    // SAFETY: table is NUL-terminated and lives for the call (which blocks
    // until the service stops).
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }.map_err(win_io)
}

struct Sc(SC_HANDLE);

impl Drop for Sc {
    fn drop(&mut self) {
        // SAFETY: we own it.
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

fn open_scm(access: u32) -> io::Result<Sc> {
    // SAFETY: local machine, active database.
    unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), access) }
        .map(Sc)
        .map_err(win_io)
}

fn open_service(scm: &Sc, access: u32) -> io::Result<Sc> {
    let name = wide(SERVICE_NAME);
    // SAFETY: valid handle and name.
    unsafe { OpenServiceW(scm.0, PCWSTR(name.as_ptr()), access) }
        .map(Sc)
        .map_err(win_io)
}

/// Description + restart after 1, 5, 30 s on a crash. The service sets
/// this itself at every start (the MSI's failure-actions table is
/// unreliable); SYSTEM may, through the Administrators entry in the DACL.
fn set_recovery(svc: &Sc) -> io::Result<()> {
    let mut desc = wide(
        "Keeps block it. running: starts its agent in each user session and holds its settings.",
    );
    let d = SERVICE_DESCRIPTIONW {
        lpDescription: PWSTR(desc.as_mut_ptr()),
    };
    let mut actions = [
        SC_ACTION {
            Type: SC_ACTION_RESTART,
            Delay: 1000,
        },
        SC_ACTION {
            Type: SC_ACTION_RESTART,
            Delay: 5000,
        },
        SC_ACTION {
            Type: SC_ACTION_RESTART,
            Delay: 30_000,
        },
    ];
    let fa = SERVICE_FAILURE_ACTIONSW {
        dwResetPeriod: 24 * 3600,
        cActions: actions.len() as u32,
        lpsaActions: actions.as_mut_ptr(),
        ..Default::default()
    };
    // SAFETY: valid handle; structs live for the calls.
    unsafe {
        ChangeServiceConfig2W(
            svc.0,
            SERVICE_CONFIG_DESCRIPTION,
            Some((&d as *const SERVICE_DESCRIPTIONW).cast()),
        )
        .map_err(win_io)?;
        ChangeServiceConfig2W(
            svc.0,
            SERVICE_CONFIG_FAILURE_ACTIONS,
            Some((&fa as *const SERVICE_FAILURE_ACTIONSW).cast()),
        )
        .map_err(win_io)
    }
}

fn ensure_recovery() {
    let r = open_scm(windows::Win32::System::Services::SC_MANAGER_CONNECT)
        .and_then(|scm| open_service(&scm, SERVICE_CHANGE_CONFIG | SERVICE_START))
        .and_then(|svc| set_recovery(&svc));
    if let Err(e) = r {
        slog!("couldn't set the service's restart-on-failure: {e}");
    }
}

/// Dev install (elevated): register, set recovery + DACL, start.
pub fn install() -> io::Result<()> {
    let exe = std::env::current_exe()?;
    if !agent_exe()?.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "blockit-agent.exe must be next to blockit-service.exe",
        ));
    }
    let scm = open_scm(SC_MANAGER_ALL_ACCESS)?;
    let name = wide(SERVICE_NAME);
    let display = wide("block it.");
    let path = wide(&format!("\"{}\"", exe.display()));
    // SAFETY: valid handle and strings; LocalSystem (null account).
    let svc = unsafe {
        CreateServiceW(
            scm.0,
            PCWSTR(name.as_ptr()),
            PCWSTR(display.as_ptr()),
            SERVICE_ALL_ACCESS,
            SERVICE_WIN32_OWN_PROCESS,
            SERVICE_AUTO_START,
            SERVICE_ERROR_NORMAL,
            PCWSTR(path.as_ptr()),
            PCWSTR::null(),
            None,
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
        )
    }
    .map(Sc)
    .or_else(|e| {
        // 1073 = already installed: reuse it.
        if e.code().0 as u32 & 0xFFFF == 1073 {
            open_service(&scm, SERVICE_ALL_ACCESS)
        } else {
            Err(win_io(e))
        }
    })?;
    set_recovery(&svc)?;
    let sd = SecurityDescriptor::from_sddl(SERVICE_SDDL)?;
    // SAFETY: valid handle; structs live for the calls.
    unsafe {
        windows::Win32::System::Services::SetServiceObjectSecurity(
            svc.0,
            DACL_SECURITY_INFORMATION,
            sd.raw(),
        )
        .map_err(win_io)?;
        if let Err(e) = StartServiceW(svc.0, None) {
            // 1056 = already running.
            if e.code().0 as u32 & 0xFFFF != 1056 {
                return Err(win_io(e));
            }
        }
    }
    println!("installed and started: {}", exe.display());
    Ok(())
}

fn state_of(svc: &Sc) -> Option<SERVICE_STATUS_CURRENT_STATE> {
    let mut st = SERVICE_STATUS::default();
    // SAFETY: valid handle; out-param.
    unsafe { QueryServiceStatus(svc.0, &mut st) }.ok()?;
    Some(st.dwCurrentState)
}

/// Send `control` to the service if it runs, and wait until it stopped.
/// `Ok(false)` = not installed.
fn stop_with(control: u32) -> io::Result<bool> {
    let scm = open_scm(windows::Win32::System::Services::SC_MANAGER_CONNECT)?;
    let svc = match open_service(&scm, SERVICE_QUERY_STATUS | SERVICE_USER_DEFINED_CONTROL) {
        Ok(s) => s,
        // 1060 = not installed.
        Err(e) if e.raw_os_error() == Some(1060) => return Ok(false),
        Err(e) => return Err(e),
    };
    if state_of(&svc).is_none_or(|s| s == SERVICE_STOPPED) {
        slog!("service wasn't running");
        return Ok(true);
    }
    let mut st = SERVICE_STATUS::default();
    // SAFETY: valid handle; out-param.
    unsafe { ControlService(svc.0, control, &mut st) }.map_err(win_io)?;
    let t0 = Instant::now();
    let deadline = t0 + Duration::from_secs(20);
    while Instant::now() < deadline {
        if state_of(&svc).is_none_or(|s| s == SERVICE_STOPPED) {
            slog!(
                "service stopped {} ms after control {control}",
                t0.elapsed().as_millis()
            );
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err(io::Error::other(
        "the service didn't stop (was the approval refused?)",
    ))
}

/// The uninstall gate (S11), run by the MSI as SYSTEM before anything is
/// stopped or removed (and by the dev `uninstall`). Checks the approval
/// ([`crate::gate::decide`]); if allowed, stops the service and its agents
/// and, unless `upgrade`, removes the hosts block, browser policies and
/// family DNS (also when the service wasn't running). Returns the exit
/// code: 0, or [`crate::gate::EXIT_REFUSED`].
pub fn msi_gate(upgrade: bool) -> io::Result<i32> {
    use crate::gate::{self, Verdict};
    use crate::state::{EventLog, Record, SealedConfig, unix_ms};
    let data = data_dir(false);
    // Into the service log too: it's where the owner looks.
    crate::log::init(Some(data.join("service.log")), true);
    let events = EventLog {
        path: data.join("events.jsonl"),
        max_bytes: 1024 * 1024,
    };
    let loaded = SealedConfig::new(data.clone(), blockit_core::dpapi::Dpapi).load();
    let ticket = gate::read_ticket(&data, &blockit_core::dpapi::Dpapi);
    let what = if upgrade { "update" } else { "uninstall" };
    match gate::decide(&loaded, ticket.as_ref(), unix_ms(), upgrade) {
        Verdict::Refuse(why) => {
            slog!("{what} refused: {why}");
            let _ = events.append(&Record::UninstallRefused {
                at_ms: unix_ms(),
                by: "installer".into(),
            });
            return Ok(gate::EXIT_REFUSED);
        }
        Verdict::Allow(why) => slog!("{what} allowed: {why}"),
    }
    let _ = events.append(&Record::UninstallStarted {
        at_ms: unix_ms(),
        upgrade,
    });
    let control = if upgrade {
        CONTROL_UPGRADE
    } else {
        CONTROL_SHUTDOWN_AGENTS
    };
    let log_path = data.join("service.log");
    let log_from = std::fs::metadata(&log_path).map_or(0, |m| m.len());
    let stopped = stop_with(control);
    // What the service logged while stopping, for the installer's log (the
    // data folder, service.log included, is deleted after an uninstall).
    if let Ok(bytes) = std::fs::read(&log_path) {
        let new = bytes.get(log_from as usize..).unwrap_or_default();
        for line in String::from_utf8_lossy(new).lines() {
            eprintln!("service: {line}");
        }
    }
    stopped?;
    if !upgrade {
        // The service cleared them as it stopped; do it again in case it
        // wasn't running (needs dns_backup.json, still in the data folder).
        crate::win::enforce::Enforcer::new(true, data.clone()).clear();
        crate::win::enforce::remove_empty_policy_keys();
    }
    Ok(0)
}

/// Dev uninstall (elevated): the same gate as the MSI, then delete the
/// service. Leaves the data folder (the MSI removes it).
pub fn uninstall() -> io::Result<()> {
    if msi_gate(false)? != 0 {
        return Err(io::Error::other(
            "not approved: unlock the block it. app and choose Uninstall first",
        ));
    }
    let scm = open_scm(SC_MANAGER_ALL_ACCESS)?;
    let svc = open_service(&scm, windows::Win32::Storage::FileSystem::DELETE.0)?;
    // SAFETY: valid handle with DELETE.
    unsafe { DeleteService(svc.0) }.map_err(win_io)?;
    println!("stopped and removed");
    Ok(())
}

/// Start the installed service (used by the agent's watchdog too, which
/// only needs `SERVICE_START`; see [`SERVICE_SDDL`]).
pub fn start() -> io::Result<()> {
    let scm = open_scm(windows::Win32::System::Services::SC_MANAGER_CONNECT)?;
    let svc = open_service(&scm, SERVICE_START)?;
    // SAFETY: valid handle.
    unsafe { StartServiceW(svc.0, None) }.map_err(win_io)
}

/// Local weekday + minute of day (schedules), same as the agent's.
/// Today's local date as a day number (days since 1970-01-01), for the
/// streak counter (S15).
pub fn local_day() -> i32 {
    // SAFETY: no arguments.
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    blockit_core::stats::days_from_civil(t.wYear as i32, t.wMonth as u32, t.wDay as u32)
}

pub fn local_clock() -> (blockit_core::config::Weekday, u16) {
    use blockit_core::config::Weekday;
    // SAFETY: no arguments.
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let day = match t.wDayOfWeek {
        0 => Weekday::Sun,
        1 => Weekday::Mon,
        2 => Weekday::Tue,
        3 => Weekday::Wed,
        4 => Weekday::Thu,
        5 => Weekday::Fri,
        _ => Weekday::Sat,
    };
    (day, t.wHour * 60 + t.wMinute)
}
