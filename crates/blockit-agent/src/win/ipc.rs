//! The agent's link to the service (named pipe, S8).
//!
//! One background thread owns the connection: it connects, checks the
//! server is the real service (a process in session 0, or our own
//! `blockit-service.exe` next to us in `--console` dev mode), says hello,
//! then reads. Messages from the service go into an inbox and the watcher
//! thread is woken with [`WM_APP_IPC`]. Any thread can [`Link::send`]: it
//! writes at once (1 s timeout) or queues while the service is away.
//!
//! **Agent half of the mutual watchdog.** When the pipe breaks or the
//! service stops answering, the agent keeps protecting with the config it
//! has, tries to reconnect every 2 s and to start the service every 10 s
//! (the service's DACL lets interactive users start it, not stop it). When
//! it's back, the agent reports how long it was gone
//! ([`AgentToService::ServiceGap`], a tamper signal for S13).

use blockit_core::config::Config;
use blockit_core::ipc::{
    AgentToService, HEARTBEAT_SECS, PEER_TIMEOUT_SECS, PIPE_NAME, PROTOCOL_VERSION, SERVICE_NAME,
    ServiceToAgent,
};
use blockit_core::pipe::{Next, Pipe, Reader, process_image, process_session, same_path, wide};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, SC_MANAGER_CONNECT, SERVICE_START,
    StartServiceW,
};
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_APP};
use windows::core::PCWSTR;

/// Posted to the watcher thread when the inbox has messages or the link
/// went up/down.
pub const WM_APP_IPC: u32 = WM_APP + 4;

const SEND_TIMEOUT_MS: u32 = 1000;
const RECONNECT: Duration = Duration::from_secs(2);
const START_SERVICE_EVERY: Duration = Duration::from_secs(10);
/// Messages kept while the service is away (oldest dropped first).
const OUTBOX_MAX: usize = 256;

#[derive(Debug)]
struct Shared {
    tid: u32,
    pipe: Mutex<Option<Arc<Pipe>>>,
    inbox: Mutex<VecDeque<ServiceToAgent>>,
    outbox: Mutex<VecDeque<AgentToService>>,
    connected: AtomicBool,
    started: Instant,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

#[derive(Debug, Clone)]
pub struct Link {
    shared: Arc<Shared>,
}

pub fn now_ms() -> i64 {
    crate::now_ms() as i64
}

impl Link {
    /// Start the link thread. `tid` is the watcher thread (it must already
    /// have a message queue).
    pub fn start(tid: u32) -> Self {
        let shared = Arc::new(Shared {
            tid,
            pipe: Mutex::new(None),
            inbox: Mutex::new(VecDeque::new()),
            outbox: Mutex::new(VecDeque::new()),
            connected: AtomicBool::new(false),
            started: Instant::now(),
        });
        let s = shared.clone();
        let _ = std::thread::Builder::new()
            .name("service-link".into())
            .spawn(move || link_thread(&s));
        Self { shared }
    }

    pub fn connected(&self) -> bool {
        self.shared.connected.load(Ordering::Relaxed)
    }

    /// Send now, or queue until the service is back.
    pub fn send(&self, m: AgentToService) {
        let pipe = lock(&self.shared.pipe).clone();
        if let Some(p) = pipe
            && p.send(&m, SEND_TIMEOUT_MS).is_ok()
        {
            return;
        }
        let mut q = lock(&self.shared.outbox);
        if q.len() >= OUTBOX_MAX {
            q.pop_front();
        }
        q.push_back(m);
    }

    pub fn take_inbox(&self) -> Vec<ServiceToAgent> {
        lock(&self.shared.inbox).drain(..).collect()
    }

    /// Wait up to `timeout` for the service's first config (taken out of
    /// the inbox; other messages stay).
    pub fn wait_config(&self, timeout: Duration) -> Option<Config> {
        let end = Instant::now() + timeout;
        loop {
            {
                let mut q = lock(&self.shared.inbox);
                if let Some(i) = q
                    .iter()
                    .position(|m| matches!(m, ServiceToAgent::Config(_)))
                    && let Some(ServiceToAgent::Config(c)) = q.remove(i)
                {
                    return Some(*c);
                }
            }
            if Instant::now() >= end {
                return None;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

fn wake(s: &Shared) {
    // SAFETY: plain thread message; harmless if the queue is gone.
    unsafe {
        let _ = PostThreadMessageW(s.tid, WM_APP_IPC, WPARAM(0), LPARAM(0));
    }
}

/// The server must be the service: a session-0 process, or (dev) our own
/// `blockit-service.exe` next to this exe.
fn trusted(p: &Pipe) -> bool {
    // From the pipe, not the process: users can't open the SYSTEM service.
    if p.server_session().ok() == Some(0) {
        return true;
    }
    let Ok(pid) = p.server_pid() else {
        return false;
    };
    let sibling = std::env::current_exe()
        .ok()
        .map(|e| e.with_file_name("blockit-service.exe"));
    match (process_image(pid), sibling) {
        (Some(a), Some(b)) => same_path(&a, &b),
        _ => false,
    }
}

/// Ask the SCM to start the service (works for users: see the service DACL).
fn start_service() -> bool {
    let name = wide(SERVICE_NAME);
    // SAFETY: handles closed below; null machine/database = local, active.
    unsafe {
        let Ok(scm) = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) else {
            return false;
        };
        let ok = match OpenServiceW(scm, PCWSTR(name.as_ptr()), SERVICE_START) {
            Ok(svc) => {
                let ok = StartServiceW(svc, None).is_ok();
                let _ = CloseServiceHandle(svc);
                ok
            }
            Err(_) => false,
        };
        let _ = CloseServiceHandle(scm);
        ok
    }
}

fn link_thread(s: &Shared) {
    let session = process_session(std::process::id()).unwrap_or(0);
    let mut down_since: Option<i64> = None;
    let mut last_start: Option<Instant> = None;
    let mut refused = 0u32;
    loop {
        match Pipe::connect(PIPE_NAME, 2000) {
            Ok(p) if trusted(&p) => {
                let p = Arc::new(p);
                match serve(s, &p, session, &mut down_since) {
                    Ok(()) => refused = 0,
                    Err(why) => {
                        refused += 1;
                        if refused <= 3 {
                            eprintln!("[{}] service link: {why}", now_ms());
                        }
                    }
                }
                *lock(&s.pipe) = None;
                if s.connected.swap(false, Ordering::Relaxed) {
                    down_since = Some(now_ms());
                    eprintln!("[{}] service link lost; still protecting", now_ms());
                    wake(s);
                }
            }
            Ok(_) => eprintln!(
                "[{}] service link: pipe server isn't the service; ignored",
                now_ms()
            ),
            Err(_) => {
                if down_since.is_none() {
                    down_since = Some(now_ms());
                    eprintln!("[{}] service not reachable; still protecting", now_ms());
                }
            }
        }
        // Not connected: ask Windows to start the service now and then.
        if last_start.is_none_or(|t| t.elapsed() >= START_SERVICE_EVERY) {
            last_start = Some(Instant::now());
            if start_service() {
                eprintln!("[{}] started the stopped service", now_ms());
            }
        }
        // Back off harder when the service keeps refusing us (e.g. a
        // second agent in a session that already has one).
        let wait = if refused > 3 {
            RECONNECT * 15
        } else {
            RECONNECT
        };
        std::thread::sleep(wait);
    }
}

/// One connection, until it breaks. `Err` = refused / mismatched.
fn serve(
    s: &Shared,
    p: &Arc<Pipe>,
    session: u32,
    down_since: &mut Option<i64>,
) -> Result<(), String> {
    let mut reader = Reader::new(p.clone()).map_err(|e| e.to_string())?;
    p.send(
        &AgentToService::Hello {
            protocol: PROTOCOL_VERSION,
            agent_version: blockit_core::VERSION.into(),
            session_id: session,
        },
        SEND_TIMEOUT_MS,
    )
    .map_err(|e| e.to_string())?;
    match reader.next::<ServiceToAgent>(&[], 5000) {
        Ok(Next::Msg(ServiceToAgent::Welcome { protocol, .. })) if protocol == PROTOCOL_VERSION => {
        }
        Ok(Next::Msg(ServiceToAgent::Welcome { protocol, .. })) => {
            return Err(format!(
                "service speaks protocol {protocol}, we speak {PROTOCOL_VERSION}"
            ));
        }
        _ => return Err("refused by the service".into()),
    }
    *lock(&s.pipe) = Some(p.clone());
    s.connected.store(true, Ordering::Relaxed);
    eprintln!("[{}] connected to the service", now_ms());
    if let Some(from) = down_since.take() {
        let _ = p.send(
            &AgentToService::ServiceGap {
                from_ms: from,
                to_ms: now_ms(),
            },
            SEND_TIMEOUT_MS,
        );
    }
    // Counts from before S8 move to the service once.
    if let Some(path) = crate::recall::legacy_path()
        && let Some(c) = crate::recall::load(&path)
        && p.send(&AgentToService::RecallImport(c), SEND_TIMEOUT_MS)
            .is_ok()
    {
        let _ = std::fs::remove_file(&path);
    }
    let queued: Vec<_> = lock(&s.outbox).drain(..).collect();
    for m in queued {
        let _ = p.send(&m, SEND_TIMEOUT_MS);
    }
    wake(s);
    let hb = Duration::from_secs(HEARTBEAT_SECS);
    let mut last_rx = Instant::now();
    let mut last_hb = Instant::now();
    loop {
        let left = hb.saturating_sub(last_hb.elapsed());
        match reader.next::<ServiceToAgent>(&[], left.as_millis() as u32 + 1) {
            Ok(Next::Msg(m)) => {
                last_rx = Instant::now();
                if !matches!(m, ServiceToAgent::Ping) {
                    lock(&s.inbox).push_back(m);
                    wake(s);
                }
            }
            Ok(_) => {}
            Err(_) => return Ok(()),
        }
        if last_rx.elapsed() > Duration::from_secs(PEER_TIMEOUT_SECS) {
            eprintln!("[{}] service stopped answering", now_ms());
            return Ok(());
        }
        if last_hb.elapsed() >= hb {
            last_hb = Instant::now();
            let up = s.started.elapsed().as_millis() as u64;
            if p.send(
                &AgentToService::Heartbeat { uptime_ms: up },
                SEND_TIMEOUT_MS,
            )
            .is_err()
            {
                return Ok(());
            }
        }
    }
}
