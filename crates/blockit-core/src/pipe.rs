//! Windows named-pipe transport for [`crate::ipc`] frames.
//!
//! Handles are opened for **overlapped** I/O so one thread can sit in a
//! read (with a wake event and a timeout) while another thread writes on the
//! same pipe: a synchronous pipe handle would serialise the two and a write
//! would wait for the next incoming message. Writes have a timeout, so a
//! hung peer can never stall the caller (the agent's UI thread writes
//! events directly).
//!
//! Security:
//! - The pipe's DACL ([`PIPE_SDDL`]) lets SYSTEM and Administrators do
//!   anything, interactive users only read/write data (no
//!   `FILE_CREATE_PIPE_INSTANCE`, so they can't add instances of their own),
//!   and denies network logons. Remote clients are rejected outright.
//! - The first instance is created with `FILE_FLAG_FIRST_PIPE_INSTANCE`, so
//!   the service notices if someone squatted on the name before it started.
//! - Clients connect with `SECURITY_IDENTIFICATION`, so a fake server can't
//!   impersonate the user who connects.
//! - Peers check each other's process ([`Pipe::client_pid`],
//!   [`Pipe::server_pid`], [`process_session`], [`process_image`]): the
//!   service only talks to agents it launched, the agent only trusts a
//!   server in session 0 (where only services run).

use crate::ipc::{FrameError, MAX_FRAME_LEN, write_frame};
use serde::{Serialize, de::DeserializeOwned};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL,
    LocalFree, WAIT_EVENT, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_SHARE_MODE,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
    WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId,
    GetNamedPipeServerSessionId, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, WaitNamedPipeW,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    CreateEventW, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW, ResetEvent, SetEvent, WaitForMultipleObjects,
};
use windows::core::{PCWSTR, PWSTR};

/// Pipe DACL: deny network; SYSTEM, Administrators and the pipe's owner
/// (the creating process's user: SYSTEM for the service, the developer in
/// `--console` mode, which needs it to create more instances) full;
/// interactive users `FILE_GENERIC_READ | FILE_GENERIC_WRITE` minus
/// `FILE_APPEND_DATA` (which on a pipe is `FILE_CREATE_PIPE_INSTANCE`).
pub const PIPE_SDDL: &str = "D:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;0x12019b;;;IU)";
/// What a client asks for: exactly what [`PIPE_SDDL`] grants users.
const CLIENT_ACCESS: u32 = 0x0012_019b;
const BUF: u32 = 64 * 1024;
const CHUNK: usize = 16 * 1024;

/// `windows::core::Error` → `io::Error` with the Win32 code when there is one.
pub fn win_io(e: windows::core::Error) -> io::Error {
    let hr = e.code().0 as u32;
    if hr & 0xFFFF_0000 == 0x8007_0000 {
        io::Error::from_raw_os_error((hr & 0xFFFF) as i32)
    } else {
        io::Error::other(e)
    }
}

fn is(e: &windows::core::Error, code: windows::Win32::Foundation::WIN32_ERROR) -> bool {
    e.code() == code.to_hresult()
}

/// NUL-terminated UTF-16.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// An owned manual-reset event.
#[derive(Debug)]
pub struct Event(HANDLE);

// SAFETY: an event handle may be used from any thread.
unsafe impl Send for Event {}
// SAFETY: as above; SetEvent/Wait are thread-safe.
unsafe impl Sync for Event {}

impl Event {
    pub fn new() -> io::Result<Self> {
        // SAFETY: unnamed manual-reset event, initially clear.
        unsafe { CreateEventW(None, true, false, None) }
            .map(Self)
            .map_err(win_io)
    }
    pub fn set(&self) {
        // SAFETY: valid handle owned by self.
        unsafe {
            let _ = SetEvent(self.0);
        }
    }
    pub fn reset(&self) {
        // SAFETY: valid handle owned by self.
        unsafe {
            let _ = ResetEvent(self.0);
        }
    }
    pub fn raw(&self) -> HANDLE {
        self.0
    }
    /// Is it set (without waiting)?
    pub fn is_set(&self) -> bool {
        wait_any(&[self.0], 0) == Waited::Index(0)
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: we own the handle.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waited {
    Index(usize),
    Timeout,
    Failed,
}

/// `WaitForMultipleObjects` (any), up to 64 handles.
pub fn wait_any(handles: &[HANDLE], timeout_ms: u32) -> Waited {
    // SAFETY: the caller keeps the handles open for the call.
    let r: WAIT_EVENT = unsafe { WaitForMultipleObjects(handles, false, timeout_ms) };
    if r == WAIT_TIMEOUT {
        Waited::Timeout
    } else if ((r.0 - WAIT_OBJECT_0.0) as usize) < handles.len() {
        Waited::Index((r.0 - WAIT_OBJECT_0.0) as usize)
    } else {
        Waited::Failed
    }
}

/// A security descriptor parsed from SDDL (freed on drop).
#[derive(Debug)]
pub struct SecurityDescriptor(PSECURITY_DESCRIPTOR);

// SAFETY: immutable after creation; only read by the OS.
unsafe impl Send for SecurityDescriptor {}
// SAFETY: as above.
unsafe impl Sync for SecurityDescriptor {}

impl SecurityDescriptor {
    pub fn from_sddl(sddl: &str) -> io::Result<Self> {
        let w = wide(sddl);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: valid NUL-terminated string and out-pointer.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(w.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
        }
        .map_err(win_io)?;
        Ok(Self(sd))
    }
    pub fn raw(&self) -> PSECURITY_DESCRIPTOR {
        self.0
    }
    /// Non-inheritable `SECURITY_ATTRIBUTES` pointing at this descriptor
    /// (valid while `self` lives).
    pub fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: false.into(),
        }
    }
}

impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSecurityDescriptor... with LocalAlloc.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0.0)));
        }
    }
}

/// One connected pipe (either end). Share it with `Arc`; one [`Reader`]
/// reads, any thread may [`Pipe::send`].
#[derive(Debug)]
pub struct Pipe {
    h: HANDLE,
    write: Mutex<Event>,
}

// SAFETY: the handle is overlapped; reads go through one Reader, writes are
// serialised by `write`. Kernel handles are usable from any thread.
unsafe impl Send for Pipe {}
// SAFETY: as above.
unsafe impl Sync for Pipe {}

impl Drop for Pipe {
    fn drop(&mut self) {
        // SAFETY: we own the handle; closing cancels anything pending.
        unsafe {
            let _ = CloseHandle(self.h);
        }
    }
}

impl Pipe {
    fn from_handle(h: HANDLE) -> io::Result<Self> {
        Ok(Self {
            h,
            write: Mutex::new(Event::new()?),
        })
    }

    /// Client side: connect to `name`, waiting up to `busy_wait_ms` if all
    /// instances are busy. `NotFound` when no server is listening.
    pub fn connect(name: &str, busy_wait_ms: u32) -> io::Result<Self> {
        let w = wide(name);
        loop {
            // SAFETY: valid name; overlapped, identification-only impersonation.
            let r = unsafe {
                CreateFileW(
                    PCWSTR(w.as_ptr()),
                    CLIENT_ACCESS,
                    FILE_SHARE_MODE(0),
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    None,
                )
            };
            match r {
                Ok(h) => return Self::from_handle(h),
                Err(e) if is(&e, ERROR_PIPE_BUSY) => {
                    // SAFETY: valid name.
                    if !unsafe { WaitNamedPipeW(PCWSTR(w.as_ptr()), busy_wait_ms) }.as_bool() {
                        return Err(io::Error::from(io::ErrorKind::TimedOut));
                    }
                }
                Err(e) => return Err(win_io(e)),
            }
        }
    }

    /// Process id of the connected client (server side).
    pub fn client_pid(&self) -> io::Result<u32> {
        let mut pid = 0;
        // SAFETY: out-pointer to a local.
        unsafe { GetNamedPipeClientProcessId(self.h, &mut pid) }.map_err(win_io)?;
        Ok(pid)
    }

    /// Process id of the server (client side).
    pub fn server_pid(&self) -> io::Result<u32> {
        let mut pid = 0;
        // SAFETY: out-pointer to a local.
        unsafe { GetNamedPipeServerProcessId(self.h, &mut pid) }.map_err(win_io)?;
        Ok(pid)
    }

    /// Session of the server (client side), read from the pipe itself: a
    /// user can't open a SYSTEM service's process, so `process_session`
    /// on [`Pipe::server_pid`] fails with access denied.
    pub fn server_session(&self) -> io::Result<u32> {
        let mut s = 0;
        // SAFETY: out-pointer to a local.
        unsafe { GetNamedPipeServerSessionId(self.h, &mut s) }.map_err(win_io)?;
        Ok(s)
    }

    /// Write one frame, giving up after `timeout_ms` (a hung peer).
    pub fn send<T: Serialize>(&self, msg: &T, timeout_ms: u32) -> Result<(), FrameError> {
        let mut bytes = Vec::with_capacity(256);
        write_frame(&mut bytes, msg)?;
        let ev = self.write.lock().unwrap_or_else(|p| p.into_inner());
        ev.reset();
        let mut ov = OVERLAPPED {
            hEvent: ev.raw(),
            ..Default::default()
        };
        // SAFETY: `bytes` and `ov` outlive the I/O: we wait for it (or
        // cancel and wait) before returning.
        unsafe {
            match WriteFile(self.h, Some(&bytes), None, Some(&mut ov)) {
                Ok(()) => {}
                Err(e) if is(&e, ERROR_IO_PENDING) => {}
                Err(e) => return Err(win_io(e).into()),
            }
            if wait_any(&[ev.raw()], timeout_ms) != Waited::Index(0) {
                let _ = CancelIoEx(self.h, Some(&ov));
                let mut n = 0;
                let _ = GetOverlappedResult(self.h, &ov, &mut n, true);
                return Err(io::Error::from(io::ErrorKind::TimedOut).into());
            }
            let mut n = 0;
            GetOverlappedResult(self.h, &ov, &mut n, false).map_err(win_io)?;
            if n as usize != bytes.len() {
                return Err(io::Error::from(io::ErrorKind::WriteZero).into());
            }
        }
        Ok(())
    }
}

/// What [`Reader::next`] returned.
#[derive(Debug)]
pub enum Next<T> {
    Msg(T),
    /// The wake handle at this index was signalled.
    Woken(usize),
    Timeout,
}

/// Reads frames from a [`Pipe`]. A read left pending by a timeout or wake
/// carries over to the next call (buffer and `OVERLAPPED` are boxed so they
/// don't move).
pub struct Reader {
    pipe: Arc<Pipe>,
    buf: Vec<u8>,
    chunk: Box<[u8]>,
    ov: Box<OVERLAPPED>,
    ev: Event,
    pending: bool,
}

// SAFETY: owned by one thread at a time; the OVERLAPPED is boxed.
unsafe impl Send for Reader {}

impl std::fmt::Debug for Reader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reader")
            .field("buffered", &self.buf.len())
            .field("pending", &self.pending)
            .finish()
    }
}

impl Reader {
    pub fn new(pipe: Arc<Pipe>) -> io::Result<Self> {
        Ok(Self {
            pipe,
            buf: Vec::new(),
            chunk: vec![0; CHUNK].into_boxed_slice(),
            ov: Box::default(),
            ev: Event::new()?,
            pending: false,
        })
    }

    fn take_frame(&mut self) -> Result<Option<Vec<u8>>, FrameError> {
        if self.buf.len() < 4 {
            return Ok(None);
        }
        let len = u32::from_le_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]);
        if len > MAX_FRAME_LEN {
            return Err(FrameError::TooLarge(len as usize));
        }
        let end = 4 + len as usize;
        if self.buf.len() < end {
            return Ok(None);
        }
        let body = self.buf[4..end].to_vec();
        self.buf.drain(..end);
        Ok(Some(body))
    }

    /// Next message, or a wake/timeout. A closed pipe is an `Io` error
    /// (`BrokenPipe`).
    pub fn next<T: DeserializeOwned>(
        &mut self,
        wake: &[HANDLE],
        timeout_ms: u32,
    ) -> Result<Next<T>, FrameError> {
        loop {
            if let Some(body) = self.take_frame()? {
                return Ok(Next::Msg(serde_json::from_slice(&body)?));
            }
            if !self.pending {
                self.ev.reset();
                *self.ov = OVERLAPPED {
                    hEvent: self.ev.raw(),
                    ..Default::default()
                };
                // SAFETY: chunk and ov are boxed and live in self; Drop
                // cancels and waits for a pending read.
                match unsafe {
                    ReadFile(
                        self.pipe.h,
                        Some(&mut self.chunk),
                        None,
                        Some(&mut *self.ov),
                    )
                } {
                    Ok(()) => {}
                    Err(e) if is(&e, ERROR_IO_PENDING) => {}
                    Err(e) => return Err(win_io(e).into()),
                }
                self.pending = true;
            }
            let mut handles = Vec::with_capacity(1 + wake.len());
            handles.push(self.ev.raw());
            handles.extend_from_slice(wake);
            match wait_any(&handles, timeout_ms) {
                Waited::Index(0) => {
                    self.pending = false;
                    let mut n = 0;
                    // SAFETY: the read completed (event set).
                    unsafe { GetOverlappedResult(self.pipe.h, &*self.ov, &mut n, false) }
                        .map_err(win_io)?;
                    if n == 0 {
                        continue;
                    }
                    self.buf.extend_from_slice(&self.chunk[..n as usize]);
                }
                Waited::Index(i) => return Ok(Next::Woken(i - 1)),
                Waited::Timeout => return Ok(Next::Timeout),
                Waited::Failed => return Err(io::Error::last_os_error().into()),
            }
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        if self.pending {
            // SAFETY: cancel our read and wait so the kernel stops using
            // chunk/ov before they're freed.
            unsafe {
                let _ = CancelIoEx(self.pipe.h, Some(&*self.ov));
                let mut n = 0;
                let _ = GetOverlappedResult(self.pipe.h, &*self.ov, &mut n, true);
            }
        }
    }
}

/// Server side: creates instances and accepts one client at a time.
#[derive(Debug)]
pub struct Server {
    name: Vec<u16>,
    sd: SecurityDescriptor,
    first: bool,
}

impl Server {
    pub fn new(name: &str) -> io::Result<Self> {
        Ok(Self {
            name: wide(name),
            sd: SecurityDescriptor::from_sddl(PIPE_SDDL)?,
            first: true,
        })
    }

    /// Wait for the next client. `Ok(None)` when `stop` was signalled.
    /// The first call fails with `PermissionDenied` if another process
    /// already owns the pipe name (squatting).
    pub fn accept(&mut self, stop: HANDLE) -> io::Result<Option<Pipe>> {
        let sa = self.sd.attributes();
        let mut open = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
        if self.first {
            open |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        // SAFETY: valid name and security attributes.
        let h = unsafe {
            CreateNamedPipeW(
                PCWSTR(self.name.as_ptr()),
                open,
                PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                BUF,
                BUF,
                0,
                Some(&sa),
            )
        };
        if h.is_invalid() {
            return Err(io::Error::last_os_error());
        }
        self.first = false;
        let pipe = Pipe::from_handle(h)?;
        let ev = Event::new()?;
        let mut ov = OVERLAPPED {
            hEvent: ev.raw(),
            ..Default::default()
        };
        // SAFETY: ov lives until the connect completes or is cancelled below.
        unsafe {
            match ConnectNamedPipe(h, Some(&mut ov)) {
                Ok(()) => return Ok(Some(pipe)),
                Err(e) if is(&e, ERROR_PIPE_CONNECTED) => return Ok(Some(pipe)),
                Err(e) if is(&e, ERROR_IO_PENDING) => {}
                Err(e) => return Err(win_io(e)),
            }
            match wait_any(&[ev.raw(), stop], u32::MAX) {
                Waited::Index(0) => {
                    let mut n = 0;
                    GetOverlappedResult(h, &ov, &mut n, false).map_err(win_io)?;
                    Ok(Some(pipe))
                }
                _ => {
                    let _ = CancelIoEx(h, Some(&ov));
                    let mut n = 0;
                    let _ = GetOverlappedResult(h, &ov, &mut n, true);
                    Ok(None)
                }
            }
        }
    }
}

/// Windows session of a process (no handle needed).
pub fn process_session(pid: u32) -> Option<u32> {
    let mut s = 0;
    // SAFETY: out-pointer to a local.
    unsafe { ProcessIdToSessionId(pid, &mut s) }.ok()?;
    Some(s)
}

/// Full path of a process's executable.
pub fn process_image(pid: u32) -> Option<PathBuf> {
    // SAFETY: limited query right; handle closed below.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: buffer and length match.
    let r = unsafe {
        QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
    };
    // SAFETY: we opened it.
    unsafe {
        let _ = CloseHandle(h);
    }
    r.ok()?;
    Some(PathBuf::from(String::from_utf16_lossy(
        &buf[..len as usize],
    )))
}

/// Case-insensitive path equality (Windows paths).
pub fn same_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    a.to_string_lossy()
        .eq_ignore_ascii_case(&b.to_string_lossy())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::{AgentToService, ServiceToAgent};
    use std::time::Duration;

    #[test]
    fn round_trip_with_concurrent_write_and_wake() {
        // A unique name so parallel test runs don't collide.
        let name = format!(r"\\.\pipe\blockit-test-{}", std::process::id());
        let stop = Arc::new(Event::new().unwrap());
        let mut server = Server::new(&name).unwrap();
        let stop2 = stop.clone();
        let srv = std::thread::spawn(move || {
            let pipe = Arc::new(server.accept(stop2.raw()).unwrap().unwrap());
            assert_eq!(pipe.client_pid().unwrap(), std::process::id());
            let mut r = Reader::new(pipe.clone()).unwrap();
            let got: Next<AgentToService> = r.next(&[], 5000).unwrap();
            assert!(matches!(
                got,
                Next::Msg(AgentToService::Heartbeat { uptime_ms: 7 })
            ));
            pipe.send(&ServiceToAgent::Ping, 1000).unwrap();
            // Wait to be woken by `stop`.
            let w: Next<AgentToService> = r.next(&[stop2.raw()], 5000).unwrap();
            assert!(matches!(w, Next::Woken(0)));
            // The next accept returns None at once: stop is still set.
            assert!(server.accept(stop2.raw()).unwrap().is_none());
        });
        let pipe = loop {
            match Pipe::connect(&name, 1000) {
                Ok(p) => break Arc::new(p),
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        };
        assert_eq!(pipe.server_pid().unwrap(), std::process::id());
        let mut r = Reader::new(pipe.clone()).unwrap();
        // Nothing to read yet: times out, read stays pending.
        assert!(matches!(
            r.next::<ServiceToAgent>(&[], 50).unwrap(),
            Next::Timeout
        ));
        // Write while our read is pending (needs overlapped I/O).
        pipe.send(&AgentToService::Heartbeat { uptime_ms: 7 }, 1000)
            .unwrap();
        let got: Next<ServiceToAgent> = r.next(&[], 5000).unwrap();
        assert!(matches!(got, Next::Msg(ServiceToAgent::Ping)));
        stop.set();
        srv.join().unwrap();
        // Server side closed: reading fails.
        assert!(r.next::<ServiceToAgent>(&[], 5000).is_err());
        assert_eq!(
            process_session(std::process::id()),
            process_session(std::process::id())
        );
        assert!(process_image(std::process::id()).is_some());
    }

    #[test]
    fn second_first_instance_is_refused() {
        let name = format!(r"\\.\pipe\blockit-test-squat-{}", std::process::id());
        let stop = Arc::new(Event::new().unwrap());
        let mut a = Server::new(&name).unwrap();
        let s2 = stop.clone();
        let t = std::thread::spawn(move || a.accept(s2.raw()).unwrap());
        std::thread::sleep(Duration::from_millis(100));
        let mut b = Server::new(&name).unwrap();
        let e = b.accept(stop.raw()).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        stop.set();
        assert!(t.join().unwrap().is_none());
    }
}
