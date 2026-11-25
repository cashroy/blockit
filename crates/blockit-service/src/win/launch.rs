//! Finding user sessions and starting the agent in them.
//!
//! As a service (SYSTEM) the agent is started in each logged-on session with
//! that user's token (`WTSQueryUserToken` + `CreateProcessAsUserW`) on
//! `winsta0\default`, so it runs as the user, sees their desktop and can
//! draw the overlay. In `--console` mode (a developer running the service by
//! hand) there's no token to borrow, so the agent is started in our own
//! session with `CreateProcessW`.
//!
//! Agents start **suspended**: the caller records the pid first, then
//! resumes it, so the agent can't connect to the pipe before the service
//! knows it launched that pid.

use blockit_core::pipe::{process_image, process_session, same_path, wide};
use std::io;
use std::path::Path;
use windows::Win32::Foundation::{CloseHandle, HANDLE, STILL_ACTIVE};
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows::Win32::System::RemoteDesktop::{
    WTS_SESSION_INFOW, WTSActive, WTSConnected, WTSDisconnected, WTSEnumerateSessionsW,
    WTSFreeMemory, WTSQueryUserToken,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
    TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW,
    CreateProcessW, GetExitCodeProcess, OpenProcess, PROCESS_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, ResumeThread,
    STARTUPINFOW, TerminateProcess,
};
use windows::core::{PCWSTR, PWSTR};

/// Exit code we give an agent we kill for hanging ("block").
pub const KILLED_HUNG: u32 = 0xB10C;

/// A running agent process we own a handle to.
#[derive(Debug)]
pub struct Child {
    process: HANDLE,
    pub pid: u32,
}

// SAFETY: process handles can be used from any thread.
unsafe impl Send for Child {}

impl Child {
    pub fn raw(&self) -> HANDLE {
        self.process
    }

    /// `Some(code)` once it has exited.
    pub fn exit_code(&self) -> Option<u32> {
        let mut code = 0;
        // SAFETY: valid handle with query rights (from CreateProcess).
        unsafe { GetExitCodeProcess(self.process, &mut code) }.ok()?;
        (code != STILL_ACTIVE.0 as u32).then_some(code)
    }

    pub fn kill(&self, code: u32) {
        // SAFETY: valid handle with terminate rights (from CreateProcess).
        unsafe {
            let _ = TerminateProcess(self.process, code);
        }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        // SAFETY: we own the handle (the process keeps running).
        unsafe {
            let _ = CloseHandle(self.process);
        }
    }
}

/// A freshly created, still suspended agent.
#[derive(Debug)]
pub struct Suspended {
    child: Option<Child>,
    thread: HANDLE,
}

impl Suspended {
    pub fn pid(&self) -> u32 {
        self.child.as_ref().map_or(0, |c| c.pid)
    }

    pub fn resume(mut self) -> Child {
        // SAFETY: primary thread handle from CreateProcess.
        unsafe { ResumeThread(self.thread) };
        self.child.take().expect("resume once")
    }
}

impl Drop for Suspended {
    fn drop(&mut self) {
        // Never resumed: don't leave a frozen process behind.
        if let Some(c) = &self.child {
            c.kill(1);
        }
        // SAFETY: we own the thread handle.
        unsafe {
            let _ = CloseHandle(self.thread);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Launcher {
    /// Running as the Windows service (SYSTEM).
    Service,
    /// `--console`: our own session only.
    Console,
}

impl Launcher {
    /// Sessions that should have an agent: a user is logged on (active or
    /// switched away from; not session 0).
    pub fn sessions(self) -> Vec<u32> {
        match self {
            Launcher::Console => process_session(std::process::id()).into_iter().collect(),
            Launcher::Service => user_sessions(),
        }
    }

    pub fn launch(self, session: u32, exe: &Path) -> io::Result<Suspended> {
        let app = wide(&exe.to_string_lossy());
        // `--managed`: the agent may exit to be restarted (config changes).
        let mut cmd = wide(&format!("\"{}\" --managed", exe.display()));
        let dir = exe.parent().map(|d| wide(&d.to_string_lossy()));
        let dir = dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr()));
        let mut desktop = wide(r"winsta0\default");
        let mut pi = PROCESS_INFORMATION::default();
        match self {
            Launcher::Console => {
                let si = STARTUPINFOW {
                    cb: size_of::<STARTUPINFOW>() as u32,
                    ..Default::default()
                };
                // SAFETY: buffers outlive the call; pi is an out-param.
                unsafe {
                    CreateProcessW(
                        PCWSTR(app.as_ptr()),
                        Some(PWSTR(cmd.as_mut_ptr())),
                        None,
                        None,
                        false,
                        CREATE_SUSPENDED,
                        None,
                        dir,
                        &si,
                        &mut pi,
                    )
                }
                .map_err(blockit_core::pipe::win_io)?;
            }
            Launcher::Service => {
                let mut token = HANDLE::default();
                // SAFETY: out-param; needs SYSTEM (SeTcbPrivilege).
                unsafe { WTSQueryUserToken(session, &mut token) }
                    .map_err(blockit_core::pipe::win_io)?;
                let mut env = std::ptr::null_mut();
                // SAFETY: valid token; env freed below.
                let env_ok =
                    unsafe { CreateEnvironmentBlock(&mut env, Some(token), false) }.is_ok();
                let si = STARTUPINFOW {
                    cb: size_of::<STARTUPINFOW>() as u32,
                    lpDesktop: PWSTR(desktop.as_mut_ptr()),
                    ..Default::default()
                };
                // SAFETY: token from WTS, buffers outlive the call.
                let r = unsafe {
                    CreateProcessAsUserW(
                        Some(token),
                        PCWSTR(app.as_ptr()),
                        Some(PWSTR(cmd.as_mut_ptr())),
                        None,
                        None,
                        false,
                        CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW | CREATE_SUSPENDED,
                        env_ok.then_some(env as *const _),
                        dir,
                        &si,
                        &mut pi,
                    )
                };
                // SAFETY: we own both.
                unsafe {
                    if env_ok {
                        let _ = DestroyEnvironmentBlock(env);
                    }
                    let _ = CloseHandle(token);
                }
                r.map_err(blockit_core::pipe::win_io)?;
            }
        }
        Ok(Suspended {
            child: Some(Child {
                process: pi.hProcess,
                pid: pi.dwProcessId,
            }),
            thread: pi.hThread,
        })
    }
}

/// Take over an agent we didn't start (it outlived a previous service
/// process: a plain stop or a crash leaves agents protecting).
pub fn adopt(pid: u32) -> Option<Child> {
    // SAFETY: plain open; the handle is owned by the returned Child.
    let h = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE,
            false,
            pid,
        )
    }
    .ok()?;
    let c = Child { process: h, pid };
    c.exit_code().is_none().then_some(c)
}

/// Running copies of `exe` (by full path), with their sessions.
pub fn running_agents(exe: &Path) -> Vec<(u32, Child)> {
    let mut out = Vec::new();
    let name = exe
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    // SAFETY: snapshot handle closed below; entry has dwSize set.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let mut e = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
            let exe_name = String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase();
            let pid = e.th32ProcessID;
            if exe_name == name
                && process_image(pid).is_some_and(|p| same_path(&p, exe))
                && let (Some(session), Some(child)) = (process_session(pid), adopt(pid))
            {
                out.push((session, child));
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

fn user_sessions() -> Vec<u32> {
    let mut out = Vec::new();
    let mut info: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
    let mut n = 0u32;
    // SAFETY: out-params; freed with WTSFreeMemory below.
    if unsafe { WTSEnumerateSessionsW(None, 0, 1, &mut info, &mut n) }.is_err() {
        return out;
    }
    // SAFETY: WTS returned `n` entries at `info`.
    let list = unsafe { std::slice::from_raw_parts(info, n as usize) };
    for s in list {
        if s.SessionId == 0 || ![WTSActive, WTSConnected, WTSDisconnected].contains(&s.State) {
            continue;
        }
        // Someone is logged on only if there's a user token.
        let mut token = HANDLE::default();
        // SAFETY: out-param; closed at once.
        if unsafe { WTSQueryUserToken(s.SessionId, &mut token) }.is_ok() {
            // SAFETY: we own it.
            unsafe {
                let _ = CloseHandle(token);
            }
            out.push(s.SessionId);
        }
    }
    // SAFETY: allocated by WTSEnumerateSessionsW.
    unsafe { WTSFreeMemory(info.cast()) };
    out
}
