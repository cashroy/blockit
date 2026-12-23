//! The macOS service's work: the socket server (config to agents, events
//! from them; requests from the settings app, see [`crate::ui`]). The same
//! state and rules as `win::run`, without the agent supervisor (launchd
//! keeps agents running) and without hosts protection or dev frames. The
//! cloud thread (S24) is `win::cloud`'s, through the same `Ctx` methods.
//!
//! Threads: the caller of [`run`] waits for a stop signal and imports a
//! dropped-in `config.json` in `--console` mode; one thread accepts
//! clients; each client gets a reader thread (blocking reads, no polling).

use super::store::RootDir;
use crate::slog;
use crate::state::{
    EventLog, Loaded, Lockout, RecallStore, Record, SealedConfig, StatsStore, redact, unix_ms,
};
use crate::ui::{UiConn, UiState};
use blockit_core::clock::{local_clock, local_day};
use blockit_core::config::Config;
use blockit_core::ipc::{
    AgentToService, PROTOCOL_VERSION, ServiceToAgent, ServiceToUi, UiErrorCode, UiToService,
    read_frame, write_frame,
};
use blockit_core::sock::{Peer, peer, process_path, same_file};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const SEND_TIMEOUT: Duration = Duration::from_secs(2);
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// Settings-app connections at once (each holds a thread).
const MAX_UI_CONNS: u32 = 4;
/// Every client connection at once (each holds a thread): one agent per
/// logged-in user plus the settings apps, with room to spare.
const MAX_CONNS: u32 = 32;
const CONFIG_SCAN: Duration = Duration::from_secs(5);

/// A connection we can write to from any thread.
#[derive(Debug)]
struct Conn(Mutex<UnixStream>);

impl Conn {
    fn send<T: serde::Serialize>(&self, msg: &T) -> bool {
        let mut s = self.0.lock().unwrap_or_else(|p| p.into_inner());
        write_frame(&mut *s, msg).is_ok()
    }
}

#[derive(Debug)]
pub struct Ctx {
    console: bool,
    agent_exe: PathBuf,
    pub data: PathBuf,
    /// S24: stop the cloud thread (after `ServiceStop` is recorded).
    pub cloud_stop: super::Signal,
    /// S24: the cloud thread has work (UI request, live command, flush).
    pub cloud_wake: super::Signal,
    pub cloud: super::cloud::Shared,
    state: Mutex<State>,
}

#[derive(Debug)]
struct State {
    config: Config,
    store: SealedConfig<RootDir>,
    config_unreadable: bool,
    lockout: Lockout,
    paused_until_ms: Option<i64>,
    /// "Ask to update": asked or allowed (memory only).
    update_ask: Option<blockit_core::ipc::UpdateAsk>,
    conns: u32,
    ui_conns: u32,
    recall: RecallStore,
    stats: StatsStore,
    picker: blockit_core::quotes::Picker,
    events: EventLog,
    /// Connected agents by user id (one per user).
    agents: BTreeMap<u32, Agent>,
    next_conn: u64,
}

#[derive(Debug)]
struct Agent {
    id: u64,
    conn: Arc<Conn>,
    usage_logged: Option<Instant>,
    /// S24: what the agent last said about its permissions.
    permissions: Option<blockit_core::ipc::Permissions>,
}

impl Ctx {
    pub fn new(console: bool, agent_exe: PathBuf, data: PathBuf) -> std::io::Result<Self> {
        let mut store = SealedConfig::new(data.clone(), RootDir);
        store.import_always = console;
        let (config, config_unreadable) = match store.load() {
            Ok(Loaded::Fresh) => (Config::default(), false),
            Ok(Loaded::Config(c)) => (c, false),
            Ok(Loaded::Backup(c, e)) => {
                slog!("config.dat unreadable ({e}); using the backup");
                (c, false)
            }
            Err(e) => {
                slog!("config.dat unreadable ({e}); protecting with defaults");
                (Config::default(), true)
            }
        };
        let mut stats = StatsStore::load(data.join("stats.json"));
        if stats.streaks.start_day.is_none() {
            stats.streaks.begin(local_day());
            let _ = stats.save();
        }
        Ok(Self {
            console,
            agent_exe,
            data: data.clone(),
            cloud_stop: super::Signal::default(),
            cloud_wake: super::Signal::default(),
            cloud: super::cloud::Shared::new(),
            state: Mutex::new(State {
                config,
                store,
                config_unreadable,
                lockout: Lockout::default(),
                paused_until_ms: None,
                update_ask: None,
                conns: 0,
                ui_conns: 0,
                recall: RecallStore::load(data.join("recall.json")),
                stats,
                picker: blockit_core::quotes::Picker::new(),
                events: EventLog {
                    path: data.join("events.jsonl"),
                    max_bytes: 1024 * 1024,
                },
                agents: BTreeMap::new(),
                next_conn: 1,
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // A panicking connection thread must not stop enforcement.
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    // ---- what the cloud thread (`win/cloud.rs`) uses; as on Windows ----

    pub fn record(&self, r: &Record) {
        self.lock().record(r);
    }

    /// A weekly summary to send, if due.
    pub fn summary_due(&self) -> Option<(i32, crate::cloud::WeeklySummary)> {
        crate::cloud::weekly_summary(&self.lock().stats.streaks, local_day())
    }

    /// The summary up to `end_day` reached the server.
    pub fn summary_sent(&self, end_day: i32) {
        let mut st = self.lock();
        st.stats.streaks.summary_day = Some(end_day);
        if let Err(e) = st.stats.save() {
            slog!("stats.json: {e}");
        }
    }

    /// A copy of the config in force.
    pub fn config(&self) -> Config {
        self.lock().config.clone()
    }

    /// The "Help improve" section only.
    pub fn improve(&self) -> blockit_core::config::Improve {
        self.lock().config.improve
    }

    /// Change the config from inside the service (pairing, partners),
    /// store it and push it to agents.
    pub fn update_config(&self, f: impl FnOnce(&mut Config)) -> std::io::Result<()> {
        let mut st = self.lock();
        let mut c = st.config.clone();
        f(&mut c);
        if c == st.config {
            return Ok(());
        }
        st.commit(c)?;
        let msg = config_msg(&st.config);
        let conns = st.agent_conns();
        drop(st);
        broadcast(conns, &msg);
        Ok(())
    }

    /// A rejected remote command still uses up its seq (and a signed one's
    /// nonce, so a replay is refused too).
    pub fn remote_rejected(&self, seq: u64, kind: &str, nonce: Option<(uuid::Uuid, i64)>) {
        let mut st = self.lock();
        let mut c = st.config.clone();
        c.remote.last_command_seq = c.remote.last_command_seq.max(seq);
        if let Some((n, exp)) = nonce {
            c.remote.remember_nonce(n, exp, unix_ms());
        }
        if let Err(e) = st.commit(c) {
            slog!("couldn't store the command seq: {e}");
        }
        st.record(&Record::RemoteCommand {
            at_ms: unix_ms(),
            seq,
            command: kind.into(),
            applied: false,
        });
    }

    /// Apply a checked remote command and remember its seq in the same
    /// write, so it can never be applied twice (`win::run`'s twin).
    pub fn apply_remote(
        &self,
        seq: u64,
        kind: &str,
        nonce: Option<(uuid::Uuid, i64)>,
        a: blockit_cloud::command::Action,
    ) -> Result<(), String> {
        use blockit_cloud::command::Action;
        // An answer to an unblock request goes to the agent that asked.
        let mut to_one: Option<(u32, ServiceToAgent)> = None;
        if let Action::ApproveUnblock { request_id, .. } | Action::DenyUnblock { request_id } = &a {
            // S25: only while its card still waits (not let off, closed or
            // gone from its page); the server withdraws the others.
            let Some(asked) = self.cloud.take_asked(request_id) else {
                self.remote_rejected(seq, kind, nonce);
                return Err("that request isn't waiting on this device any more".into());
            };
            let (uid, id) = (asked.session, asked.id);
            to_one = Some((
                uid,
                match &a {
                    Action::ApproveUnblock { minutes, .. } => ServiceToAgent::TemporaryAllow {
                        id,
                        app: asked.app,
                        domain: asked.domain,
                        until_ms: unix_ms() + i64::from(*minutes) * 60_000,
                    },
                    _ => ServiceToAgent::AskState {
                        id,
                        state: blockit_core::ipc::AskState::Denied,
                    },
                },
            ));
        }
        let now = unix_ms();
        let mut guard = self.lock();
        let st = &mut *guard;
        let mut c = st.config.clone();
        c.remote.last_command_seq = c.remote.last_command_seq.max(seq);
        if let Some((n, exp)) = nonce {
            c.remote.remember_nonce(n, exp, now);
        }
        // An update approval is only as good as its ticket: write it first.
        if let Action::ApproveUpdate { version } = &a {
            let Some((ticket, ask)) = crate::ui::approved_update(version, now) else {
                drop(guard);
                self.remote_rejected(seq, kind, nonce);
                return Err("this device already has that version".into());
            };
            if let Err(e) = crate::gate::write_ticket(&self.data, &RootDir, &ticket) {
                slog!("couldn't store the update approval: {e}");
                return Err("couldn't save on the device".into());
            }
            st.update_ask = Some(ask);
        }
        let sections = crate::cloud::apply_to_config(&a, &mut c);
        let mut to_agents = Vec::new();
        let mut records = Vec::new();
        match &a {
            Action::Pause { minutes } => {
                let until_ms = now + *minutes as i64 * 60_000;
                st.paused_until_ms = Some(until_ms);
                to_agents.push(ServiceToAgent::Pause { until_ms });
                records.push(Record::Paused { at_ms: now, until_ms });
            }
            Action::Resume => {
                st.paused_until_ms = None;
                to_agents.push(ServiceToAgent::Resume);
                records.push(Record::Resumed { at_ms: now });
            }
            Action::ResetPassword(_) => {
                st.lockout = Lockout::default();
                records.push(Record::PasswordReset { at_ms: now });
            }
            _ => {}
        }
        if let Err(e) = st.commit(c) {
            slog!("couldn't store a remote command: {e}");
            return Err("couldn't save on the device".into());
        }
        if !sections.is_empty() {
            to_agents.insert(0, config_msg(&st.config));
        }
        records.push(Record::RemoteCommand {
            at_ms: now,
            seq,
            command: kind.into(),
            applied: true,
        });
        for r in &records {
            st.record(r);
        }
        slog!("remote command {seq} ({kind}) applied");
        let conns = st.agent_conns();
        drop(guard);
        for m in &to_agents {
            broadcast(conns.clone(), m);
        }
        if let Some((uid, m)) = to_one {
            self.to_agent(uid, &m);
        }
        Ok(())
    }

    /// Send to one user's agent, if it's connected. (`session` on Windows,
    /// the user id here.)
    pub fn to_agent(&self, uid: u32, msg: &ServiceToAgent) {
        let conn = self.lock().agents.get(&uid).map(|a| a.conn.clone());
        if let Some(c) = conn {
            let _ = c.send(msg);
        }
    }
}

impl State {
    fn record(&mut self, r: &Record) {
        if let Err(e) = self.events.append(r) {
            slog!("event log: {e}");
        }
        if let Some(t) = StatsStore::tally_of(r) {
            if self.stats.streaks.tally(t, local_day()) {
                slog!("streak reset (a site or text block)");
            }
            if let Err(e) = self.stats.save() {
                slog!("stats.json: {e}");
            }
        }
    }

    fn commit(&mut self, c: Config) -> std::io::Result<()> {
        self.store.save(&c)?;
        self.config = c;
        self.config_unreadable = false;
        Ok(())
    }

    fn agent_conns(&self) -> Vec<Arc<Conn>> {
        self.agents.values().map(|a| a.conn.clone()).collect()
    }

    fn paused(&self) -> Option<i64> {
        self.paused_until_ms.filter(|t| *t > unix_ms())
    }

    /// Requests the service answers from its own state.
    fn local_reply(&mut self, req: &UiToService) -> ServiceToUi {
        match req {
            UiToService::GetStats => {
                let today = local_day();
                let s = &self.stats.streaks;
                ServiceToUi::Stats(Box::new(blockit_core::ipc::StatsView {
                    streak_days: s.current_days(today),
                    best_days: s.best(today),
                    since_day: s.start_day,
                    today_day: today,
                    today: s.sum(today, 1),
                    week: s.sum(today, 7),
                    month: s.sum(today, 30),
                    days: s.series(today, 14),
                    recall: self.recall.counts.clone(),
                }))
            }
            UiToService::NextQuote | UiToService::Struggling { .. } => ServiceToUi::Quote {
                quote: self
                    .picker
                    .pick(&self.config.content, blockit_core::quotes::seed()),
            },
            _ => not_on_mac(),
        }
    }
}

fn not_on_mac() -> ServiceToUi {
    ServiceToUi::Error {
        code: UiErrorCode::Internal,
        message: "This isn't on Mac yet.".into(),
    }
}

fn broadcast(conns: Vec<Arc<Conn>>, msg: &ServiceToAgent) {
    for c in conns {
        let _ = c.send(msg);
    }
}

fn config_msg(c: &Config) -> ServiceToAgent {
    ServiceToAgent::Config(Box::new(c.without_secrets()))
}

/// Bind the socket and serve until [`super::stopping`].
pub fn run(ctx: Arc<Ctx>, sock: &Path) -> std::io::Result<()> {
    // Only root can write /var/run, so a leftover file there is ours.
    let _ = std::fs::remove_file(sock);
    let listener = UnixListener::bind(sock)?;
    // Any user may connect: agents are checked by binary, the settings app
    // by password ([`crate::ui`]).
    std::fs::set_permissions(sock, std::fs::Permissions::from_mode(0o666))?;
    slog!(
        "blockit-service {} started on macOS (protocol {}, {}, agent {})",
        blockit_core::VERSION,
        PROTOCOL_VERSION,
        if ctx.console { "console" } else { "launchd" },
        ctx.agent_exe.display()
    );
    let clean = crate::cloud::last_stop_was_clean(&ctx.data.join("events.jsonl"));
    ctx.lock().record(&Record::ServiceStart {
        at_ms: unix_ms(),
        version: blockit_core::VERSION.into(),
        clean,
    });
    {
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("accept".into())
            .spawn(move || accept_loop(&ctx, listener))?;
    }
    let cloud = {
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("cloud".into())
            .stack_size(512 * 1024)
            .spawn(move || super::cloud::run(ctx))
            .ok()
    };
    let mut last_config = Instant::now();
    let mut watch = AgentWatch::default();
    while !super::stopping() {
        std::thread::sleep(Duration::from_millis(500));
        if ctx.console && last_config.elapsed() >= CONFIG_SCAN {
            last_config = Instant::now();
            reload_config(&ctx);
        }
        if !ctx.console {
            watch.tick(&ctx);
        }
    }
    let reason = super::stop_reason();
    ctx.lock().record(&Record::ServiceStop {
        at_ms: unix_ms(),
        reason: Some(reason.into()),
    });
    ctx.cloud_stop.set();
    ctx.cloud_wake.set();
    if let Some(t) = cloud {
        let _ = t.join();
    }
    let _ = std::fs::remove_file(sock);
    slog!("blockit-service stopped ({reason})");
    Ok(())
}

/// launchd keeps each user's agent running, but a user can unload it for
/// their own login (`launchctl bootout gui/<uid>/…`). The daemon notices
/// when the person at the screen has had no agent connected for a while
/// and loads it again (the Windows supervisor's job, done the launchd way).
#[derive(Debug, Default)]
struct AgentWatch {
    checked: Option<Instant>,
    missing: Option<(u32, Instant)>,
    tried: Option<Instant>,
}

const WATCH_EVERY: Duration = Duration::from_secs(15);
const MISSING_FOR: Duration = Duration::from_secs(30);
const RETRY_EVERY: Duration = Duration::from_secs(60);
pub const AGENT_LABEL: &str = "uk.cashroy.blockit.agent";
pub const AGENT_PLIST: &str = "/Library/LaunchAgents/uk.cashroy.blockit.agent.plist";

impl AgentWatch {
    fn tick(&mut self, ctx: &Ctx) {
        let now = Instant::now();
        if self.checked.is_some_and(|t| now.duration_since(t) < WATCH_EVERY) {
            return;
        }
        self.checked = Some(now);
        // The owner of /dev/console is the user at the screen (root at the
        // login window).
        use std::os::unix::fs::MetadataExt;
        let Ok(uid) = std::fs::metadata("/dev/console").map(|m| m.uid()) else {
            return;
        };
        if uid == 0 || ctx.lock().agents.contains_key(&uid) {
            self.missing = None;
            return;
        }
        let since = match self.missing {
            Some((u, t)) if u == uid => t,
            _ => {
                self.missing = Some((uid, now));
                return;
            }
        };
        if now.duration_since(since) < MISSING_FOR
            || self.tried.is_some_and(|t| now.duration_since(t) < RETRY_EVERY)
        {
            return;
        }
        self.tried = Some(now);
        slog!("no agent for user {uid} for {} s; loading it", now.duration_since(since).as_secs());
        let domain = format!("gui/{uid}");
        let loaded = launchctl(&["bootstrap", &domain, AGENT_PLIST]);
        if !loaded {
            // Already loaded (crashing or stuck): restart it.
            launchctl(&["kickstart", "-k", &format!("{domain}/{AGENT_LABEL}")]);
        }
    }
}

fn launchctl(args: &[&str]) -> bool {
    std::process::Command::new("/bin/launchctl")
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// `--console`: import a dropped-in `config.json` (as on Windows).
fn reload_config(ctx: &Ctx) {
    let mut st = ctx.lock();
    let have_sealed = st.store.path().exists();
    let new = match st.store.poll_import(have_sealed) {
        None => return,
        Some(Err(e)) => {
            slog!("{e}");
            return;
        }
        Some(Ok(mut c)) => {
            if c.security.password_hash.is_none() {
                c.security = st.config.security.clone();
            }
            c.remote = st.config.remote.clone();
            c
        }
    };
    if let Err(e) = st.commit(new) {
        slog!("couldn't store the imported config.json: {e}");
        return;
    }
    st.store.imported();
    slog!("imported config.json (now sealed in config.dat); sending it to agents");
    let msg = config_msg(&st.config);
    let conns = st.agent_conns();
    drop(st);
    broadcast(conns, &msg);
}

fn accept_loop(ctx: &Arc<Ctx>, listener: UnixListener) {
    for s in listener.incoming() {
        let Ok(s) = s else { continue };
        {
            let mut st = ctx.lock();
            if st.conns >= MAX_CONNS {
                slog!("too many connections; one dropped");
                continue;
            }
            st.conns += 1;
        }
        let ctx2 = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("client".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                serve(&ctx2, s);
                ctx2.lock().conns -= 1;
            });
        if spawned.is_err() {
            ctx.lock().conns -= 1;
        }
    }
}

fn serve(ctx: &Ctx, s: UnixStream) {
    let Ok(who) = peer(&s) else { return };
    let _ = s.set_write_timeout(Some(SEND_TIMEOUT));
    let _ = s.set_read_timeout(Some(HELLO_TIMEOUT));
    let Ok(mut reader) = s.try_clone() else { return };
    let first: serde_json::Value = match read_frame(&mut reader) {
        Ok(v) => v,
        Err(_) => {
            slog!("client pid {}: no hello; dropped", who.pid);
            return;
        }
    };
    // After the hello, reads block until the client says something or goes.
    let _ = s.set_read_timeout(None);
    let conn = Arc::new(Conn(Mutex::new(s)));
    if let Ok(UiToService::Hello { protocol, .. }) = serde_json::from_value(first.clone()) {
        serve_ui(ctx, &conn, &mut reader, who, protocol);
        return;
    }
    match serde_json::from_value(first) {
        Ok(AgentToService::Hello {
            protocol,
            agent_version,
            ..
        }) => serve_agent(ctx, &conn, &mut reader, who, protocol, agent_version),
        _ => slog!("client pid {}: no hello; dropped", who.pid),
    }
}

/// Is the process at the other end the agent binary we trust?
fn genuine_agent(ctx: &Ctx, who: Peer) -> bool {
    process_path(who.pid).is_some_and(|p| same_file(&p, &ctx.agent_exe))
}

fn serve_agent(
    ctx: &Ctx,
    conn: &Arc<Conn>,
    reader: &mut UnixStream,
    who: Peer,
    protocol: u32,
    version: String,
) {
    let welcome = ServiceToAgent::Welcome {
        protocol: PROTOCOL_VERSION,
        service_version: blockit_core::VERSION.into(),
    };
    if protocol != PROTOCOL_VERSION {
        slog!(
            "agent pid {} speaks protocol {protocol} (we speak {PROTOCOL_VERSION}); dropped",
            who.pid
        );
        let _ = conn.send(&welcome);
        return;
    }
    if !genuine_agent(ctx, who) {
        slog!("agent pid {} refused: not the installed agent", who.pid);
        return;
    }
    // The user comes from the kernel, not from the hello.
    let uid = who.uid;
    let accepted = {
        let mut st = ctx.lock();
        if st.agents.contains_key(&uid) {
            Err("this user already has a connected agent")
        } else {
            let id = st.next_conn;
            st.next_conn += 1;
            st.agents.insert(
                uid,
                Agent {
                    id,
                    conn: conn.clone(),
                    usage_logged: None,
                    permissions: None,
                },
            );
            Ok((id, st.config.without_secrets(), st.paused(), wrong_used(&st)))
        }
    };
    let (id, config, paused, wrong) = match accepted {
        Ok(a) => a,
        Err(why) => {
            slog!("agent pid {} (user {uid}) refused: {why}", who.pid);
            return;
        }
    };
    slog!("agent connected: user {uid}, pid {}, version {version}", who.pid);
    let ok = conn.send(&welcome)
        && conn.send(&ServiceToAgent::Config(Box::new(config)))
        && paused.is_none_or(|until_ms| conn.send(&ServiceToAgent::Pause { until_ms }))
        && conn.send(&wrong);
    if ok {
        loop {
            match read_frame::<_, AgentToService>(reader) {
                Ok(m) => handle(ctx, uid, conn, m),
                Err(e) => {
                    slog!("agent (user {uid}, pid {}) disconnected: {e}", who.pid);
                    break;
                }
            }
        }
    }
    let mut st = ctx.lock();
    if st.agents.get(&uid).is_some_and(|a| a.id == id) {
        st.agents.remove(&uid);
    }
}

/// S17c: today's "This is wrong" uses, for the agents' cards.
fn wrong_used(st: &State) -> ServiceToAgent {
    let day = local_day();
    let used = st.stats.streaks.days.get(&day).map_or(0, |d| d.wrong);
    ServiceToAgent::WrongUsed { day, used }
}

fn handle(ctx: &Ctx, uid: u32, conn: &Conn, m: AgentToService) {
    let mut st = ctx.lock();
    match m {
        AgentToService::Heartbeat { .. } => {
            drop(st);
            let _ = conn.send(&ServiceToAgent::Ping);
        }
        AgentToService::Blocked(ev) => {
            let event = redact(ev, &st.config);
            slog!(
                "block {:?} via {:?} ({:?}) in {} (user {uid})",
                event.category,
                event.source,
                event.action,
                event.app
            );
            st.record(&Record::Block {
                session: uid,
                event,
            });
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
        }
        AgentToService::RecallImport(c) => {
            st.recall.counts.merge(&c);
            if let Err(e) = st.recall.save() {
                slog!("recall.json: {e}");
            }
        }
        AgentToService::ServiceGap { from_ms, to_ms } => {
            slog!(
                "agent (user {uid}) couldn't reach the service for {:.1} s",
                (to_ms - from_ms) as f64 / 1000.0
            );
            st.record(&Record::ServiceGap {
                at_ms: unix_ms(),
                session: uid,
                from_ms,
                to_ms,
            });
        }
        AgentToService::Usage { cpu_ppm, rss_kib } => {
            let now = Instant::now();
            if let Some(a) = st.agents.get_mut(&uid)
                && a
                    .usage_logged
                    .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(600))
            {
                a.usage_logged = Some(now);
                slog!(
                    "agent (user {uid}) usage: cpu {:.3}%, memory {:.1} MB",
                    cpu_ppm as f64 / 10_000.0,
                    rss_kib as f64 / 1024.0
                );
            }
        }
        AgentToService::UnblockRequest { id, app, domain, category } => {
            st.record(&Record::UnblockRequest {
                at_ms: unix_ms(),
                session: uid,
                app: app.clone(),
            });
            let remote = &st.config.remote;
            let can = remote.enabled && !remote.partners.is_empty();
            drop(st);
            if can {
                ctx.cloud
                    .asks
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(super::cloud::Ask {
                        session: uid,
                        id,
                        app,
                        domain,
                        category,
                    });
                ctx.cloud_wake.set();
            } else {
                let _ = conn.send(&ServiceToAgent::AskState {
                    id,
                    state: blockit_core::ipc::AskState::Failed,
                });
            }
        }
        AgentToService::FalseBlockReport { app, .. } => {
            let ask = st.config.wrong_asks_partner();
            let nth = st.stats.streaks.days.get(&local_day()).map_or(0, |d| d.wrong) + 1;
            st.record(&Record::FalseBlockReport {
                at_ms: unix_ms(),
                session: uid,
                app,
                ask,
                nth,
            });
            let used = wrong_used(&st);
            drop(st);
            let _ = conn.send(&used);
        }
        AgentToService::Permissions(p) => {
            if let Some(a) = st.agents.get_mut(&uid)
                && a.permissions != Some(p)
            {
                slog!(
                    "agent (user {uid}): screen recording {}, accessibility {}",
                    if p.screen { "on" } else { "off" },
                    if p.accessibility { "on" } else { "off" }
                );
                a.permissions = Some(p);
            }
        }
        AgentToService::Improve(s) => {
            let imp = st.config.improve;
            drop(st);
            if imp.share && imp.install_id.is_some() {
                let mut q = ctx.cloud.improve.lock().unwrap_or_else(|p| p.into_inner());
                if q.len() < super::cloud::IMPROVE_QUEUE {
                    q.push(s.cleaned());
                }
                if q.len() >= super::cloud::IMPROVE_BATCH {
                    ctx.cloud_wake.set();
                }
            }
        }
        AgentToService::AsksOpen { ids } => {
            drop(st);
            ctx.cloud.set_open(uid, Some(ids));
            ctx.cloud_wake.set();
        }
        // Not on macOS yet: dev frames.
        AgentToService::DevFrame { .. } | AgentToService::Hello { .. } => {}
    }
}

/// One settings-app connection. Any user may connect (the socket is 0666);
/// the password is the gate ([`crate::ui`]).
fn serve_ui(ctx: &Ctx, conn: &Conn, reader: &mut UnixStream, who: Peer, protocol: u32) {
    let welcome = ServiceToUi::Welcome {
        protocol: PROTOCOL_VERSION,
        service_version: blockit_core::VERSION.into(),
    };
    if protocol != PROTOCOL_VERSION {
        slog!("settings app pid {} speaks protocol {protocol}; dropped", who.pid);
        let _ = conn.send(&welcome);
        return;
    }
    {
        let mut st = ctx.lock();
        if st.ui_conns >= MAX_UI_CONNS {
            drop(st);
            let _ = conn.send(&ServiceToUi::Error {
                code: UiErrorCode::Internal,
                message: "Too many settings windows are open.".into(),
            });
            return;
        }
        st.ui_conns += 1;
    }
    slog!("settings app connected (pid {}, user {})", who.pid, who.uid);
    let mut ui = UiConn::new(Instant::now());
    if conn.send(&welcome) {
        while let Ok(req) = read_frame::<_, UiToService>(reader) {
            let r = ui_request(ctx, &mut ui, who.uid, req);
            if !conn.send(&r) {
                break;
            }
        }
    }
    ctx.lock().ui_conns -= 1;
    slog!("settings app disconnected (pid {})", who.pid);
}

/// `uid`: the app's user (whose agent's permissions the status carries).
fn ui_request(ctx: &Ctx, conn: &mut UiConn, uid: u32, req: UiToService) -> ServiceToUi {
    let (day, minute) = local_clock();
    let mut guard = ctx.lock();
    let st = &mut *guard;
    let agents_connected = st.agents.len() as u32;
    let mut view = UiState {
        config: &st.config,
        lockout: &mut st.lockout,
        paused_until_ms: st.paused_until_ms,
        agents_connected,
        config_unreadable: st.config_unreadable,
        effective_strictness: st.config.effective_strictness(day, minute),
        now: Instant::now(),
        now_ms: unix_ms(),
        fresh_id: random_uuid(),
        update_ask: &mut st.update_ask,
    };
    let mut out = crate::ui::handle(req, conn, &mut view);
    st.paused_until_ms = view.paused_until_ms;
    if let Some(r) = out.remote.take() {
        drop(guard);
        return super::cloud::ui(ctx, *r);
    }
    for r in &out.records {
        st.record(r);
    }
    if out
        .records
        .iter()
        .any(|r| matches!(r, Record::Struggling { .. } | Record::UpdateRequested { .. }))
    {
        slog!("telling partners now (\"I'm struggling\" or \"Ask to update\")");
        ctx.cloud.flush_now.store(true, std::sync::atomic::Ordering::Relaxed);
        ctx.cloud_wake.set();
    }
    let mut reply = match out.local.take() {
        Some(l) => st.local_reply(&l),
        None => out.reply.unwrap_or(ServiceToUi::Ok),
    };
    if let Some(t) = &out.uninstall {
        match crate::gate::write_ticket(&ctx.data, &RootDir, t) {
            Ok(()) => slog!(
                "uninstall approved in the app (via {}) for {} min",
                t.via,
                blockit_core::ipc::UNINSTALL_APPROVAL_SECS / 60
            ),
            Err(e) => {
                slog!("couldn't store the uninstall approval: {e}");
                reply = ServiceToUi::Error {
                    code: UiErrorCode::Internal,
                    message: "Couldn't save the approval.".into(),
                };
            }
        }
    }
    let mut to_agents = Vec::new();
    if let Some(c) = out.new_config {
        match st.commit(*c) {
            Ok(()) => {
                slog!("settings saved from the app; sending them to agents");
                to_agents.push(config_msg(&st.config));
            }
            Err(e) => {
                slog!("couldn't store settings: {e}");
                reply = ServiceToUi::Error {
                    code: UiErrorCode::Internal,
                    message: "Couldn't save the settings.".into(),
                };
            }
        }
    }
    match out.pause {
        Some(Some(until_ms)) => {
            slog!(
                "filtering paused from the app for {} min",
                (until_ms - unix_ms() + 59_999) / 60_000
            );
            to_agents.push(ServiceToAgent::Pause { until_ms });
        }
        Some(None) => {
            slog!("filtering resumed from the app");
            to_agents.push(ServiceToAgent::Resume);
        }
        None => {}
    }
    if let ServiceToUi::Status(s) = &mut reply {
        s.permissions = st.agents.get(&uid).and_then(|a| a.permissions);
    }
    let conns = st.agent_conns();
    drop(guard);
    for m in &to_agents {
        broadcast(conns.clone(), m);
    }
    reply
}

/// A random (v4) UUID from /dev/urandom (nil if it fails, which then just
/// means no sharing id).
fn random_uuid() -> uuid::Uuid {
    use std::io::Read;
    let mut b = [0u8; 16];
    match std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)) {
        Ok(()) => uuid::Builder::from_random_bytes(b).into_uuid(),
        Err(_) => uuid::Uuid::nil(),
    }
}
