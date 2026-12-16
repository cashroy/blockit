//! The agent's connection to `blockit-service` (S19), the twin of
//! `crate::win::ipc`: a Unix socket instead of the named pipe.
//!
//! A background thread connects (and reconnects every 2 s), says hello,
//! sends heartbeats and fills an inbox the watcher drains on its own loop.
//! The agent never stops protecting while the service is away; messages
//! sent then wait in a small outbox, and a [`AgentToService::ServiceGap`]
//! tells the service how long we were apart.
//!
//! Trust: only a server running as root (the launch daemon), or in dev mode
//! our own `blockit-service` next to this exe.

use blockit_core::config::Config;
use blockit_core::ipc::{
    AgentToService, HEARTBEAT_SECS, PEER_TIMEOUT_SECS, PROTOCOL_VERSION, ServiceToAgent,
    read_frame, write_frame,
};
use blockit_core::sock;
use std::collections::VecDeque;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const RECONNECT: Duration = Duration::from_secs(2);
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);
const OUTBOX_MAX: usize = 256;

#[derive(Debug)]
struct Shared {
    stream: Mutex<Option<UnixStream>>,
    inbox: Mutex<VecDeque<ServiceToAgent>>,
    outbox: Mutex<VecDeque<AgentToService>>,
    connected: AtomicBool,
    started: Instant,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn now_ms() -> i64 {
    crate::now_ms() as i64
}

/// Handle to the link thread.
#[derive(Debug, Clone)]
pub struct Link {
    shared: Arc<Shared>,
}

impl Link {
    pub fn start() -> Self {
        let shared = Arc::new(Shared {
            stream: Mutex::new(None),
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

    /// Send now if connected, else queue (oldest dropped past 256).
    pub fn send(&self, m: AgentToService) {
        {
            let mut g = lock(&self.shared.stream);
            if let Some(s) = g.as_mut() {
                if write_frame(s, &m).is_ok() {
                    return;
                }
                // A half-written frame: drop the connection, reconnect.
                let _ = s.shutdown(std::net::Shutdown::Both);
                *g = None;
            }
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

    /// Wait up to `timeout` for the first config.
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

/// The installed socket first, then the dev one (`--console`).
fn sock_paths() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(p) = std::env::var_os("BLOCKIT_SOCK") {
        v.push(PathBuf::from(p));
    }
    v.push(PathBuf::from(sock::SOCK_PATH));
    v.push(sock::dev_sock_path());
    v
}

fn trusted(s: &UnixStream) -> bool {
    let Ok(p) = sock::peer(s) else {
        return false;
    };
    if p.uid == 0 {
        return true;
    }
    // Dev: our own service binary next to us, run by the same user.
    let sibling = std::env::current_exe()
        .ok()
        .map(|e| e.with_file_name("blockit-service"));
    p.uid == sock::uid()
        && matches!(
            (sock::process_path(p.pid), sibling),
            (Some(a), Some(b)) if sock::same_file(&a, &b)
        )
}

/// A connection to the real service (the menu bar's requests).
pub(crate) fn connect_service() -> Option<UnixStream> {
    connect().filter(trusted)
}

fn connect() -> Option<UnixStream> {
    sock_paths()
        .into_iter()
        .find_map(|p| sock::connect(&p, Duration::from_secs(5)).ok())
}

fn link_thread(s: &Arc<Shared>) {
    let mut down_since: Option<i64> = None;
    let mut refused = 0u32;
    loop {
        match connect() {
            Some(c) if trusted(&c) => {
                match serve(s, c, &mut down_since) {
                    Ok(()) => refused = 0,
                    Err(why) => {
                        refused += 1;
                        if refused <= 3 {
                            eprintln!("[{}] service link: {why}", now_ms());
                        }
                    }
                }
                *lock(&s.stream) = None;
                if s.connected.swap(false, Ordering::Relaxed) {
                    down_since = Some(now_ms());
                    eprintln!("[{}] service link lost; still protecting", now_ms());
                }
            }
            Some(_) => {
                if refused == 0 {
                    eprintln!(
                        "[{}] service link: socket server isn't the service; ignored",
                        now_ms()
                    );
                }
                refused = refused.saturating_add(1);
            }
            None => {
                if down_since.is_none() {
                    down_since = Some(now_ms());
                    eprintln!("[{}] service not reachable; still protecting", now_ms());
                }
            }
        }
        std::thread::sleep(if refused > 3 {
            RECONNECT * 15
        } else {
            RECONNECT
        });
    }
}

/// One connection, until it drops.
fn serve(s: &Arc<Shared>, mut c: UnixStream, down_since: &mut Option<i64>) -> Result<(), String> {
    let e = |e: blockit_core::ipc::FrameError| e.to_string();
    write_frame(
        &mut c,
        &AgentToService::Hello {
            protocol: PROTOCOL_VERSION,
            agent_version: blockit_core::VERSION.into(),
            session_id: sock::uid(),
        },
    )
    .map_err(e)?;
    match read_frame::<_, ServiceToAgent>(&mut c) {
        Ok(ServiceToAgent::Welcome { protocol, .. }) if protocol == PROTOCOL_VERSION => {}
        Ok(ServiceToAgent::Welcome { protocol, .. }) => {
            return Err(format!(
                "service speaks protocol {protocol}, we speak {PROTOCOL_VERSION}"
            ));
        }
        _ => return Err("refused by the service".into()),
    }
    c.set_read_timeout(Some(Duration::from_secs(PEER_TIMEOUT_SECS)))
        .map_err(|e| e.to_string())?;
    c.set_write_timeout(Some(WRITE_TIMEOUT))
        .map_err(|e| e.to_string())?;
    let mut reader = c.try_clone().map_err(|e| e.to_string())?;
    *lock(&s.stream) = Some(c);
    s.connected.store(true, Ordering::Relaxed);
    eprintln!("[{}] connected to the service", now_ms());

    let link = Link { shared: s.clone() };
    if let Some(from) = down_since.take() {
        link.send(AgentToService::ServiceGap {
            from_ms: from,
            to_ms: now_ms(),
        });
    }
    let queued: Vec<_> = lock(&s.outbox).drain(..).collect();
    for m in queued {
        link.send(m);
    }

    // Reader: fills the inbox until the connection drops (or the service
    // goes quiet for PEER_TIMEOUT_SECS).
    let done = Arc::new(AtomicBool::new(false));
    let (sh, d) = (s.clone(), done.clone());
    let reader = std::thread::Builder::new()
        .name("service-read".into())
        .spawn(move || {
            while let Ok(m) = read_frame::<_, ServiceToAgent>(&mut reader) {
                lock(&sh.inbox).push_back(m);
            }
            d.store(true, Ordering::Relaxed);
        })
        .map_err(|e| e.to_string())?;
    let mut last_beat = Instant::now();
    while !done.load(Ordering::Relaxed) && lock(&s.stream).is_some() {
        std::thread::sleep(Duration::from_millis(250));
        if last_beat.elapsed() >= Duration::from_secs(HEARTBEAT_SECS) {
            last_beat = Instant::now();
            link.send(AgentToService::Heartbeat {
                uptime_ms: s.started.elapsed().as_millis() as u64,
            });
        }
    }
    if let Some(c) = lock(&s.stream).take() {
        let _ = c.shutdown(std::net::Shutdown::Both);
    }
    let _ = reader.join();
    Ok(())
}
