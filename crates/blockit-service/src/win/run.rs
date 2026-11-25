//! The service's work loop: the agent supervisor (one agent per logged-on
//! session, restarted when it dies or hangs) and the pipe server (config to
//! agents, events from them).
//!
//! Threads: the supervisor (the caller of [`run`]) waits on the stop event,
//! the wake event (session changes) and every agent process handle, so an
//! agent that's killed is restarted within its backoff, not on a poll. One
//! thread accepts pipe clients; each connected agent gets a reader thread.
//! Nothing here polls faster than every 2 s.

use crate::slog;
use crate::state::{ConfigFile, EventLog, Hung, RecallStore, Record, Watch, redact, unix_ms};
use crate::win::launch::{Child, KILLED_HUNG, Launcher, adopt, running_agents};
use blockit_core::config::Config;
use blockit_core::ipc::{
    AGENT_EXIT_RESTART, AgentToService, PIPE_NAME, PROTOCOL_VERSION, ServiceToAgent,
};
use blockit_core::pipe::{
    Event, Next, Pipe, Reader, Server, Waited, process_image, process_session, same_path, wait_any,
};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const TICK_MS: u32 = 2000;
const SESSION_SCAN: Duration = Duration::from_secs(15);
const CONFIG_SCAN: Duration = Duration::from_secs(5);
const SEND_TIMEOUT_MS: u32 = 2000;

#[derive(Debug)]
pub struct Ctx {
    pub stop: Event,
    /// Session change (logon/logoff/connect): rescan sessions now.
    pub wake: Event,
    pub launcher: Launcher,
    /// Start agents ourselves. `false` (`--console --no-launch`) accepts any
    /// genuine agent exe that connects (for running one by hand).
    pub launch: bool,
    /// On stop, tell agents to exit (uninstall). A plain stop leaves them
    /// protecting; they report the gap when the service is back.
    pub shutdown_agents: AtomicBool,
    pub agent_exe: PathBuf,
    state: Mutex<State>,
}

#[derive(Debug)]
struct State {
    config: Config,
    file: ConfigFile,
    config_error: Option<String>,
    recall: RecallStore,
    events: EventLog,
    slots: BTreeMap<u32, Slot>,
    next_conn: u64,
}

#[derive(Debug, Default)]
struct Slot {
    watch: Watch,
    child: Option<Child>,
    conn: Option<(u64, Arc<Pipe>)>,
    /// A user is logged on in this session.
    wanted: bool,
    killed_hung: bool,
    /// When the agent's `Usage` report was last written to the log.
    usage_logged: Option<Instant>,
    launch_errors: u32,
}

impl Ctx {
    pub fn new(
        launcher: Launcher,
        launch: bool,
        agent_exe: PathBuf,
        data: PathBuf,
    ) -> std::io::Result<Self> {
        let mut file = ConfigFile::new(data.join("config.json"));
        let (config, config_error) = match file.poll() {
            Ok(c) => (c.unwrap_or_default(), None),
            Err(e) => (Config::default(), Some(e)),
        };
        if let Some(e) = &config_error {
            slog!("config.json unreadable ({e}); using defaults");
        }
        Ok(Self {
            stop: Event::new()?,
            wake: Event::new()?,
            launcher,
            launch,
            shutdown_agents: AtomicBool::new(false),
            agent_exe,
            state: Mutex::new(State {
                config,
                file,
                config_error,
                recall: RecallStore::load(data.join("recall.json")),
                events: EventLog {
                    path: data.join("events.jsonl"),
                    max_bytes: 1024 * 1024,
                },
                slots: BTreeMap::new(),
                next_conn: 1,
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // A panicking connection thread must not stop enforcement.
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl State {
    fn record(&self, r: &Record) {
        if let Err(e) = self.events.append(r) {
            slog!("event log: {e}");
        }
    }
}

/// Run until `ctx.stop` is set.
pub fn run(ctx: Arc<Ctx>) {
    slog!(
        "blockit-service {} started (protocol {}, {:?}, agent {})",
        blockit_core::VERSION,
        PROTOCOL_VERSION,
        ctx.launcher,
        ctx.agent_exe.display()
    );
    ctx.lock().record(&Record::ServiceStart {
        at_ms: unix_ms(),
        version: blockit_core::VERSION.into(),
    });
    let acc = {
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("pipe-accept".into())
            .spawn(move || accept_loop(ctx))
            .ok()
    };
    if ctx.launch {
        adopt_running(&ctx);
    }
    let mut last_sessions: Option<Instant> = None;
    let mut last_config = Instant::now();
    let mut first = true;
    loop {
        let mut handles = vec![ctx.stop.raw(), ctx.wake.raw()];
        handles.extend(
            ctx.lock()
                .slots
                .values()
                .filter_map(|s| s.child.as_ref().map(Child::raw))
                .take(60),
        );
        // First pass at once: start agents without waiting a tick.
        let w = wait_any(&handles, if first { 0 } else { TICK_MS });
        first = false;
        if ctx.stop.is_set() {
            break;
        }
        if w == Waited::Index(1) {
            ctx.wake.reset();
            last_sessions = None;
        }
        if w == Waited::Failed {
            std::thread::sleep(Duration::from_millis(TICK_MS as u64));
        }
        let now = Instant::now();
        let rescan = last_sessions.is_none_or(|t| now.duration_since(t) >= SESSION_SCAN);
        if rescan {
            last_sessions = Some(now);
        }
        supervise(&ctx, now, rescan);
        if now.duration_since(last_config) >= CONFIG_SCAN {
            last_config = now;
            reload_config(&ctx);
        }
    }
    stop_agents(&ctx);
    ctx.lock().record(&Record::ServiceStop { at_ms: unix_ms() });
    if let Some(t) = acc {
        let _ = t.join();
    }
    slog!("blockit-service stopped");
}

/// Agents still running from before this service process started (a stop
/// or crash leaves them protecting): watch them instead of starting a
/// second agent in the same session. They reconnect within seconds.
fn adopt_running(ctx: &Ctx) {
    let found = running_agents(&ctx.agent_exe);
    let mut st = ctx.lock();
    let now = Instant::now();
    for (session, child) in found {
        let slot = st.slots.entry(session).or_default();
        if slot.child.is_some() {
            // Two in one session: keep the first, the other is refused.
            continue;
        }
        slog!("adopted running agent in session {session} (pid {})", child.pid);
        slot.watch.launched(child.pid, now);
        slot.child = Some(child);
    }
}

/// Reap exited agents, follow sessions, (re)launch, kill hung agents.
fn supervise(ctx: &Ctx, now: Instant, rescan: bool) {
    let mut st = ctx.lock();
    let st = &mut *st;
    // 1. Exits.
    let mut exits = Vec::new();
    for (&session, slot) in st.slots.iter_mut() {
        let Some(code) = slot.child.as_ref().and_then(Child::exit_code) else {
            continue;
        };
        let pid = slot.watch.pid.unwrap_or(0);
        slot.child = None;
        let hung = std::mem::take(&mut slot.killed_hung);
        let wait = slot.watch.exited(code, now);
        if code == AGENT_EXIT_RESTART {
            slog!("agent (session {session}, pid {pid}) asked to be restarted");
        } else {
            slog!(
                "agent (session {session}, pid {pid}) exited with {code:#x}{}; restart in {:.0} s",
                if hung { " (killed: hung)" } else { "" },
                wait.as_secs_f64()
            );
            exits.push(Record::AgentExit {
                at_ms: unix_ms(),
                session,
                code,
                hung,
            });
        }
    }
    for r in &exits {
        st.record(r);
    }
    // 2. Sessions.
    if rescan {
        let want = ctx.launcher.sessions();
        for s in &want {
            st.slots.entry(*s).or_default().wanted = true;
        }
        for (s, slot) in st.slots.iter_mut() {
            if !want.contains(s) && slot.wanted {
                slot.wanted = false;
                slog!("session {s} has no user now; its agent won't be restarted");
            }
        }
        st.slots
            .retain(|_, s| s.wanted || s.child.is_some() || s.conn.is_some());
    }
    // 3. Launch.
    if ctx.launch {
        for (&session, slot) in st.slots.iter_mut() {
            if !slot.wanted || !slot.watch.due(now) {
                continue;
            }
            match ctx.launcher.launch(session, &ctx.agent_exe) {
                Ok(susp) => {
                    // Record the pid before the agent can run and connect.
                    slot.watch.launched(susp.pid(), now);
                    slot.launch_errors = 0;
                    let child = susp.resume();
                    slog!("agent started in session {session} (pid {})", child.pid);
                    slot.child = Some(child);
                }
                Err(e) => {
                    let wait = slot.watch.launch_failed(now);
                    slot.launch_errors += 1;
                    // Log the first few, then every 20th (e.g. no token yet).
                    if slot.launch_errors <= 3 || slot.launch_errors.is_multiple_of(20) {
                        slog!(
                            "can't start agent in session {session}: {e}; retry in {:.0} s",
                            wait.as_secs_f64()
                        );
                    }
                }
            }
        }
    }
    // 4. Hung agents: kill; the exit path restarts them.
    for (&session, slot) in st.slots.iter_mut() {
        let (Some(child), Some(why)) = (&slot.child, slot.watch.hung(now)) else {
            continue;
        };
        if slot.killed_hung {
            continue;
        }
        slog!(
            "agent (session {session}, pid {}) {}; killing it",
            child.pid,
            match why {
                Hung::NeverConnected => "never connected",
                Hung::Silent => "stopped answering",
            }
        );
        child.kill(KILLED_HUNG);
        slot.killed_hung = true;
    }
}

fn reload_config(ctx: &Ctx) {
    let mut st = ctx.lock();
    let new = match st.file.poll() {
        Ok(Some(c)) => {
            st.config_error = None;
            c
        }
        Ok(None) => return,
        Err(e) => {
            if st.config_error.as_ref() != Some(&e) {
                slog!("config.json unreadable ({e}); keeping the last good config");
                st.config_error = Some(e);
            }
            return;
        }
    };
    if new == st.config {
        return;
    }
    st.config = new;
    slog!("config changed; sending it to agents");
    let msg = ServiceToAgent::Config(Box::new(st.config.without_secrets()));
    let conns: Vec<Arc<Pipe>> = st
        .slots
        .values()
        .filter_map(|s| s.conn.as_ref().map(|c| c.1.clone()))
        .collect();
    drop(st);
    for p in conns {
        let _ = p.send(&msg, SEND_TIMEOUT_MS);
    }
}

fn stop_agents(ctx: &Ctx) {
    let console = ctx.launcher == Launcher::Console;
    if !ctx.shutdown_agents.load(Ordering::Relaxed) && !console {
        slog!("stopping; agents keep protecting and will report the gap");
        return;
    }
    let conns: Vec<Arc<Pipe>> = ctx
        .lock()
        .slots
        .values()
        .filter_map(|s| s.conn.as_ref().map(|c| c.1.clone()))
        .collect();
    for p in &conns {
        let _ = p.send(&ServiceToAgent::Shutdown, SEND_TIMEOUT_MS);
    }
    // Give them a moment, then make sure the ones we started are gone.
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if ctx
            .lock()
            .slots
            .values()
            .all(|s| s.child.as_ref().is_none_or(|c| c.exit_code().is_some()))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    for s in ctx.lock().slots.values() {
        if let Some(c) = &s.child
            && c.exit_code().is_none()
        {
            c.kill(0);
        }
    }
    slog!("agents told to shut down");
}

fn accept_loop(ctx: Arc<Ctx>) {
    let mut server = match Server::new(PIPE_NAME) {
        Ok(s) => s,
        Err(e) => {
            slog!("pipe: {e}");
            return;
        }
    };
    let mut failures = 0u32;
    loop {
        match server.accept(ctx.stop.raw()) {
            Ok(Some(pipe)) => {
                failures = 0;
                let ctx = ctx.clone();
                let _ = std::thread::Builder::new()
                    .name("pipe-conn".into())
                    .spawn(move || serve(&ctx, Arc::new(pipe)));
            }
            Ok(None) => return,
            Err(e) => {
                failures += 1;
                if failures <= 3 || failures.is_multiple_of(60) {
                    if e.kind() == std::io::ErrorKind::PermissionDenied {
                        slog!("pipe name already taken by another process (squatting?): {e}");
                    } else {
                        slog!("pipe accept: {e}");
                    }
                }
                if wait_any(&[ctx.stop.raw()], 1000) == Waited::Index(0) {
                    return;
                }
            }
        }
    }
}

/// One agent connection: hello, identity check, config, then messages.
fn serve(ctx: &Ctx, pipe: Arc<Pipe>) {
    let Ok(pid) = pipe.client_pid() else {
        return;
    };
    let Ok(mut reader) = Reader::new(pipe.clone()) else {
        return;
    };
    let (protocol, version) = match reader.next::<AgentToService>(&[ctx.stop.raw()], 5000) {
        Ok(Next::Msg(AgentToService::Hello {
            protocol,
            agent_version,
            ..
        })) => (protocol, agent_version),
        _ => {
            slog!("pipe client pid {pid}: no hello; dropped");
            return;
        }
    };
    let welcome = ServiceToAgent::Welcome {
        protocol: PROTOCOL_VERSION,
        service_version: blockit_core::VERSION.into(),
    };
    if protocol != PROTOCOL_VERSION {
        slog!("agent pid {pid} speaks protocol {protocol} (we speak {PROTOCOL_VERSION}); dropped");
        let _ = pipe.send(&welcome, SEND_TIMEOUT_MS);
        return;
    }
    // The real session comes from the OS, not from the hello.
    let Some(session) = process_session(pid) else {
        return;
    };
    let accepted = {
        let mut st = ctx.lock();
        let st = &mut *st;
        let ours = st
            .slots
            .iter()
            .find(|(_, s)| s.watch.pid == Some(pid))
            .map(|(k, _)| *k);
        let genuine = || process_image(pid).is_some_and(|p| same_path(&p, &ctx.agent_exe));
        let session = match ours {
            Some(s) => Some(s),
            // `--no-launch`: any genuine agent may connect.
            None if !ctx.launch && genuine() => Some(session),
            // Our agent exe that we didn't start (it outlived an earlier
            // service process): adopt it if its session has none of ours.
            None if genuine()
                && st
                    .slots
                    .get(&session)
                    .is_none_or(|s| s.child.is_none() && s.conn.is_none()) =>
            {
                match adopt(pid) {
                    Some(child) => {
                        slog!("adopted agent in session {session} (pid {pid})");
                        let slot = st.slots.entry(session).or_default();
                        slot.watch.launched(pid, Instant::now());
                        slot.child = Some(child);
                        Some(session)
                    }
                    None => None,
                }
            }
            None => None,
        };
        match session {
            None => Err("not an agent we started"),
            Some(s) => {
                let slot = st.slots.entry(s).or_default();
                if slot.conn.is_some() {
                    Err("this session already has a connected agent")
                } else {
                    let id = st.next_conn;
                    st.next_conn += 1;
                    let slot = st.slots.entry(s).or_default();
                    slot.conn = Some((id, pipe.clone()));
                    slot.watch.connected = true;
                    slot.watch.heard(Instant::now());
                    Ok((id, s, st.config.without_secrets()))
                }
            }
        }
    };
    let (id, session, config) = match accepted {
        Ok(a) => a,
        Err(why) => {
            slog!("agent pid {pid} (session {session}) refused: {why}");
            return;
        }
    };
    slog!("agent connected: session {session}, pid {pid}, version {version}");
    let ok = pipe.send(&welcome, SEND_TIMEOUT_MS).is_ok()
        && pipe
            .send(&ServiceToAgent::Config(Box::new(config)), SEND_TIMEOUT_MS)
            .is_ok();
    if ok {
        loop {
            match reader.next::<AgentToService>(&[ctx.stop.raw()], 30_000) {
                Ok(Next::Msg(m)) => handle(ctx, session, &pipe, m),
                Ok(Next::Timeout) => {}
                Ok(Next::Woken(_)) => break,
                Err(e) => {
                    slog!("agent (session {session}, pid {pid}) disconnected: {e}");
                    break;
                }
            }
        }
    }
    let mut st = ctx.lock();
    if let Some(slot) = st.slots.get_mut(&session)
        && slot.conn.as_ref().is_some_and(|c| c.0 == id)
    {
        slot.conn = None;
        slot.watch.connected = false;
    }
}

fn handle(ctx: &Ctx, session: u32, pipe: &Pipe, m: AgentToService) {
    let now = Instant::now();
    let mut st = ctx.lock();
    if let Some(slot) = st.slots.get_mut(&session) {
        slot.watch.heard(now);
    }
    match m {
        AgentToService::Heartbeat { .. } => {
            drop(st);
            let _ = pipe.send(&ServiceToAgent::Ping, SEND_TIMEOUT_MS);
        }
        AgentToService::Blocked(ev) => {
            let event = redact(ev, &st.config);
            slog!(
                "block {:?} via {:?} ({:?}) in {} (session {session})",
                event.category,
                event.source,
                event.action,
                event.app
            );
            st.record(&Record::Block { session, event });
        }
        AgentToService::RecallSample {
            strictness,
            hit,
            weak,
        } => {
            let unix = (unix_ms() / 1000) as u64;
            st.recall.counts.add(strictness, hit, weak, unix);
            if let Err(e) = st.recall.save() {
                slog!("recall.json: {e}");
            }
            let t = *st.recall.counts.tier(strictness);
            slog!(
                "recall {strictness:?}: pixels flagged {} of {} domain blocks ({} weak or more)",
                t.pixel_hits,
                t.domain_blocks,
                t.pixel_weak
            );
        }
        AgentToService::RecallImport(c) => {
            st.recall.counts.merge(&c);
            if let Err(e) = st.recall.save() {
                slog!("recall.json: {e}");
            }
            slog!("imported the agent's old recall counts (session {session})");
        }
        AgentToService::ServiceGap { from_ms, to_ms } => {
            slog!(
                "agent (session {session}) couldn't reach the service for {:.1} s",
                (to_ms - from_ms) as f64 / 1000.0
            );
            st.record(&Record::ServiceGap {
                at_ms: unix_ms(),
                session,
                from_ms,
                to_ms,
            });
        }
        AgentToService::Usage { cpu_ppm, rss_kib } => {
            // Into the log every 10 minutes: enough to spot budget creep.
            if let Some(slot) = st.slots.get_mut(&session)
                && slot
                    .usage_logged
                    .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(600))
            {
                slot.usage_logged = Some(now);
                slog!(
                    "agent (session {session}) usage: cpu {:.3}%, working set {:.1} MB",
                    cpu_ppm as f64 / 10_000.0,
                    rss_kib as f64 / 1024.0
                );
            }
        }
        AgentToService::UnblockRequest { app, .. } => {
            st.record(&Record::UnblockRequest {
                at_ms: unix_ms(),
                session,
                app,
            });
        }
        AgentToService::FalseBlockReport { app, .. } => {
            st.record(&Record::FalseBlockReport {
                at_ms: unix_ms(),
                session,
                app,
            });
        }
        AgentToService::Hello { .. } => {}
    }
}
