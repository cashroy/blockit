//! macOS transport for [`crate::ipc`] frames (S19): a Unix domain socket,
//! the twin of the Windows named pipe ([`crate`]`::pipe`).
//!
//! Same frames as the pipe (`u32` LE length + JSON, [`crate::ipc::write_frame`]).
//! Security, like the pipe's:
//! - The socket lives in a root-owned folder (`/var/run`), so only root can
//!   create it; it is `0666` so every user's agent and settings app can
//!   connect (the password is the gate for settings, as on Windows).
//! - Peers check each other: the service only talks to agents whose
//!   executable is the installed agent ([`peer`], [`process_path`]); the
//!   agent and app only trust a server run by root ([`peer`] uid 0), or in
//!   dev mode our own `blockit-service` next to them.
//!
//! No extra crates: the few libc calls are declared here.

use std::io;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

/// Where the service listens.
pub const SOCK_PATH: &str = "/var/run/blockit.sock";

/// Dev (`--console`) socket, in the caller's temp folder.
pub fn dev_sock_path() -> PathBuf {
    std::env::temp_dir().join("blockit-dev.sock")
}

/// Who is on the other end of a connected socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peer {
    pub uid: u32,
    pub pid: i32,
}

#[cfg(target_os = "macos")]
mod ffi {
    use std::ffi::{c_int, c_void};
    /// `SOL_LOCAL` / `LOCAL_PEERPID` from `<sys/un.h>`.
    pub const SOL_LOCAL: c_int = 0;
    pub const LOCAL_PEERPID: c_int = 2;
    pub const PROC_PIDPATHINFO_MAXSIZE: usize = 4096;
    unsafe extern "C" {
        pub fn getpeereid(fd: c_int, uid: *mut u32, gid: *mut u32) -> c_int;
        pub fn getsockopt(
            fd: c_int,
            level: c_int,
            name: c_int,
            value: *mut c_void,
            len: *mut u32,
        ) -> c_int;
        pub fn proc_pidpath(pid: c_int, buf: *mut c_void, size: u32) -> c_int;
        pub fn geteuid() -> u32;
        pub fn getuid() -> u32;
    }
}

/// The peer's uid and pid.
#[cfg(target_os = "macos")]
pub fn peer(s: &UnixStream) -> io::Result<Peer> {
    let fd = s.as_raw_fd();
    let (mut uid, mut gid) = (0u32, 0u32);
    // SAFETY: out-pointers to locals.
    if unsafe { ffi::getpeereid(fd, &mut uid, &mut gid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut pid: i32 = 0;
    let mut len = std::mem::size_of::<i32>() as u32;
    // SAFETY: `pid` is an int of `len` bytes.
    let r = unsafe {
        ffi::getsockopt(
            fd,
            ffi::SOL_LOCAL,
            ffi::LOCAL_PEERPID,
            (&mut pid as *mut i32).cast(),
            &mut len,
        )
    };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Peer { uid, pid })
}

/// Full path of a process's executable.
#[cfg(target_os = "macos")]
pub fn process_path(pid: i32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0u8; ffi::PROC_PIDPATHINFO_MAXSIZE];
    // SAFETY: the buffer is as long as we say.
    let n = unsafe { ffi::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return None;
    }
    buf.truncate(n as usize);
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(&buf)))
}

/// Our effective uid (0 = root).
#[cfg(target_os = "macos")]
pub fn euid() -> u32 {
    // SAFETY: no arguments.
    unsafe { ffi::geteuid() }
}

/// Our real uid (the logged-in user for an agent).
#[cfg(target_os = "macos")]
pub fn uid() -> u32 {
    // SAFETY: no arguments.
    unsafe { ffi::getuid() }
}

/// Same file, after resolving links (the installed path may be a link).
pub fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Connect with read/write timeouts set (a hung peer never stalls us).
pub fn connect(path: &std::path::Path, timeout: Duration) -> io::Result<UnixStream> {
    let s = UnixStream::connect(path)?;
    s.set_write_timeout(Some(timeout))?;
    s.set_read_timeout(Some(timeout))?;
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::{AgentToService, read_frame, write_frame};

    #[test]
    fn frames_over_a_socket_pair() {
        let (mut a, mut b) = UnixStream::pair().unwrap();
        write_frame(&mut a, &AgentToService::Heartbeat { uptime_ms: 7 }).unwrap();
        let m: AgentToService = read_frame(&mut b).unwrap();
        assert_eq!(m, AgentToService::Heartbeat { uptime_ms: 7 });
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn peer_is_us() {
        let (a, _b) = UnixStream::pair().unwrap();
        let p = peer(&a).unwrap();
        assert_eq!(p.uid, euid());
        assert_eq!(p.pid as u32, std::process::id());
        let me = process_path(p.pid).unwrap();
        assert!(same_file(&me, &std::env::current_exe().unwrap()));
    }
}
