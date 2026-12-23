//! The service's work loop: the agent supervisor (one agent per logged-on
//! session, restarted when it dies or hangs) and the pipe server (config to
//! agents, events from them; requests from the settings app, see
//! [`crate::ui`]).
//!
//! Threads: the supervisor (the caller of [`run`]) waits on the stop event,
//! the wake event (session changes) and every agent process handle, so an
//! agent that's killed is restarted within its backoff, not on a poll. One
//! thread accepts pipe clients; each connected agent gets a reader thread.
//! Nothing here polls faster than every 2 s.

use crate::slog;
use crate::state::{
    EventLog, Hung, Loaded, Lockout, RecallStore, Record, SealedConfig, Watch, redact, unix_ms,
};
use crate::ui::{UiConn, UiState};
use crate::win::launch::{Child, KILLED_HUNG, Launcher, adopt, running_agents};
use blockit_core::config::{Config, Protection, Strictness};
use blockit_core::dpapi::Dpapi;
use blockit_core::ipc::{
    AGENT_EXIT_RESTART, AgentToService, PIPE_NAME, PROTOCOL_VERSION, ServiceToAgent, ServiceToUi,
    UI_IDLE_LOCK_SECS, UiErrorCode, UiToService,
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
/// Settings-app connections at once (each holds a thread).
const MAX_UI_CONNS: u32 = 4;
/// A settings-app connection with no request this long is closed (the app
/// reconnects when it needs to).
const UI_DROP_AFTER: Duration = Duration::from_secs(6 * UI_IDLE_LOCK_SECS);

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
    /// On stop, take the system protections away too (approved uninstall;
    /// an update keeps them).
    pub remove_protection: AtomicBool,
    pub agent_exe: PathBuf,
    pub data: PathBuf,
    /// Change the system (hosts, policies, DNS). `false` only in
    /// `--console` without `--enforce` (preview files instead).
    pub enforce: bool,
    /// The config changed: re-check the system protections now.
    pub protect_wake: Event,
    /// S13: stop the cloud thread (after `ServiceStop` is recorded, so its
    /// last upload includes it).
    pub cloud_stop: Event,
    /// S13: the cloud thread has work (UI request, live command, flush).
    pub cloud_wake: Event,
    pub cloud: crate::win::cloud::Shared,
    /// Why we're stopping: `shutdown`, `stop`, `uninstall`, `update`.
    pub stop_reason: Mutex<Option<&'static str>>,
    state: Mutex<State>,
}

#[derive(Debug)]
struct State {
    config: Config,
    store: SealedConfig<Dpapi>,
    /// Something is stored but no copy reads: protecting with defaults,
    /// and first-run password setup stays closed.
    config_unreadable: bool,
    lockout: Lockout,
    paused_until_ms: Option<i64>,
    /// "Ask to update": asked or allowed (memory only).
    update_ask: Option<blockit_core::ipc::UpdateAsk>,
    ui_conns: u32,
    recall: RecallStore,
    /// S15: streak + daily counts.
    stats: crate::state::StatsStore,
    /// S15: quotes for the "I'm struggling" screen.
    picker: blockit_core::quotes::Picker,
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
        enforce: bool,
        agent_exe: PathBuf,
        data: PathBuf,
    ) -> std::io::Result<Self> {
        let mut store = SealedConfig::new(data.clone(), Dpapi);
        store.import_always = launcher == Launcher::Console;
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
        Ok(Self {
            stop: Event::new()?,
            wake: Event::new()?,
            launcher,
            launch,
            shutdown_agents: AtomicBool::new(false),
            remove_protection: AtomicBool::new(false),
            agent_exe,
            data: data.clone(),
            enforce,
            protect_wake: Event::new()?,
            cloud_stop: Event::new()?,
            cloud_wake: Event::new()?,
            cloud: crate::win::cloud::Shared::new(),
            stop_reason: Mutex::new(None),
            state: Mutex::new(State {
                config,
                store,
                config_unreadable,
                lockout: Lockout::default(),
                paused_until_ms: None,
                update_ask: None,
                ui_conns: 0,
                recall: RecallStore::load(data.join("recall.json")),
                stats: {
                    let mut s = crate::state::StatsStore::load(data.join("stats.json"));
                    if s.streaks.start_day.is_none() {
                        s.streaks.begin(crate::win::svc::local_day());
                        let _ = s.save();
                    }
                    s
                },
                picker: blockit_core::quotes::Picker::new(),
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

    /// The protection section in force, and the strictness right now
    /// (schedules can raise it; YouTube follows it).
    pub fn protection(&self) -> (Protection, Strictness) {
        let (day, minute) = crate::win::svc::local_clock();
        let st = self.lock();
        (
            st.config.protection,
            st.config.effective_strictness(day, minute),
        )
    }

    pub fn record(&self, r: &Record) {
        self.lock().record(r);
    }

    /// S15: a weekly summary to send, if due.
    pub fn summary_due(&self) -> Option<(i32, crate::cloud::WeeklySummary)> {
        self.lock().summary_due()
    }

    /// S15: the summary up to `end_day` reached the server.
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

    /// S16d: the "Help improve" section only (no full clone).
    pub fn improve(&self) -> blockit_core::config::Improve {
        self.lock().config.improve
    }

    pub fn dev_enabled(&self) -> bool {
        self.lock().config.dev.enabled
    }

    /// Change the config from inside the service (S13: pairing, partners),
    /// store it sealed and push it to agents.
    pub fn update_config(&self, f: impl FnOnce(&mut Config)) -> std::io::Result<()> {
        let mut st = self.lock();
        let mut c = st.config.clone();
        f(&mut c);
        if c == st.config {
            return Ok(());
        }
        st.commit(c)?;
        let msg = config_msg(&st.config);
        let pipes = st.agent_pipes();
        drop(st);
        broadcast(pipes, &msg);
        Ok(())
    }

    /// A remote command that was rejected still uses up its seq.
    /// `nonce`: a correctly signed command's (nonce, expiry), remembered so
    /// a replay of it is refused too.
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

    /// Apply a checked remote command (S13) and remember its seq in the
    /// same sealed write, so it can never be applied twice.
    pub fn apply_remote(
        &self,
        seq: u64,
        kind: &str,
        nonce: Option<(uuid::Uuid, i64)>,
        a: blockit_cloud::command::Action,
    ) -> Result<(), String> {
        use blockit_cloud::command::Action;
        // S17c: an answer to an unblock request goes to the agent that
        // asked (its card waits for it).
        let mut to_one: Option<(u32, ServiceToAgent)> = None;
        if let Action::ApproveUnblock { request_id, .. } | Action::DenyUnblock { request_id } = &a {
            // S25: only while its card still waits (not let off, closed or
            // gone from its page); the server withdraws the others.
            let Some(asked) = self.cloud.take_asked(request_id) else {
                self.remote_rejected(seq, kind, nonce);
                return Err("that request isn't waiting on this device any more".into());
            };
            let (session, id) = (asked.session, asked.id);
            to_one = Some((
                session,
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
            if let Err(e) = crate::gate::write_ticket(&self.data, &Dpapi, &ticket) {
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
            self.protect_wake.set();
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
        let pipes = st.agent_pipes();
        drop(guard);
        for m in &to_agents {
            broadcast(pipes.clone(), m);
        }
        if let Some((session, m)) = to_one {
            self.to_agent(session, &m);
        }
        Ok(())
    }

    /// S17c: send to the agent of one session, if it's connected.
    pub fn to_agent(&self, session: u32, msg: &ServiceToAgent) {
        let pipe = self
            .lock()
            .slots
            .get(&session)
            .and_then(|s| s.conn.as_ref().map(|c| c.1.clone()));
        if let Some(p) = pipe {
            let _ = p.send(msg, SEND_TIMEOUT_MS);
        }
    }

    /// Take the system protections away when stopping: on uninstall, and
    /// when leaving the dev console. A plain service stop leaves them.
    pub fn clear_protection_on_exit(&self) -> bool {
        self.remove_protection.load(Ordering::Relaxed) || self.launcher == Launcher::Console
    }

    /// May the uninstall/update controls stop us (S11)? A valid approval
    /// ticket, or no password set yet. Refusals are logged.
    pub fn uninstall_allowed(&self, upgrade: bool) -> bool {
        let mut st = self.lock();
        let loaded = if st.config_unreadable {
            Err("unreadable".to_string())
        } else {
            Ok(crate::state::Loaded::Config(st.config.clone()))
        };
        let ticket = crate::gate::read_ticket(&self.data, &Dpapi);
        match crate::gate::decide(&loaded, ticket.as_ref(), unix_ms(), upgrade) {
            crate::gate::Verdict::Allow(_) => true,
            crate::gate::Verdict::Refuse(why) => {
                slog!("uninstall control refused: {why}");
                st.record(&Record::UninstallRefused {
                    at_ms: unix_ms(),
                    by: "service_control".into(),
                });
                false
            }
        }
    }
}

impl State {
    fn record(&mut self, r: &Record) {
        if let Err(e) = self.events.append(r) {
            slog!("event log: {e}");
        }
        if let Some(t) = crate::state::StatsStore::tally_of(r) {
            if self.stats.streaks.tally(t, crate::win::svc::local_day()) {
                slog!("streak reset (a site or text block)");
            }
            if let Err(e) = self.stats.save() {
                slog!("stats.json: {e}");
            }
        }
    }

    /// S15: requests the service answers from its own state.
    fn local_reply(&mut self, req: &UiToService) -> ServiceToUi {
        match req {
            UiToService::GetStats => {
                let today = crate::win::svc::local_day();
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
            _ => ServiceToUi::Quote {
                quote: self
                    .picker
                    .pick(&self.config.content, blockit_core::quotes::seed()),
            },
        }
    }

    /// S15: the weekly partner summary, if one is due (the cloud thread
    /// sends it and then calls [`Ctx::summary_sent`]).
    fn summary_due(&self) -> Option<(i32, crate::cloud::WeeklySummary)> {
        crate::cloud::weekly_summary(&self.stats.streaks, crate::win::svc::local_day())
    }

    fn agent_pipes(&self) -> Vec<Arc<Pipe>> {
        self.slots
            .values()
            .filter_map(|s| s.conn.as_ref().map(|c| c.1.clone()))
            .collect()
    }

    /// S17c: today's "This is wrong" uses, for the agents' cards.
    fn wrong_used(&self) -> ServiceToAgent {
        let day = crate::win::svc::local_day();
        let used = self.stats.streaks.days.get(&day).map_or(0, |d| d.wrong);
        ServiceToAgent::WrongUsed { day, used }
    }

    fn agents_connected(&self) -> u32 {
        self.slots.values().filter(|s| s.conn.is_some()).count() as u32
    }

    fn paused(&self) -> Option<i64> {
        self.paused_until_ms.filter(|t| *t > unix_ms())
    }

    /// Seal and store `c`, then make it the config in force. The caller
    /// pushes it to agents.
    fn commit(&mut self, c: Config) -> std::io::Result<()> {
        self.store.save(&c)?;
        self.config = c;
        self.config_unreadable = false;
        Ok(())
    }
}

/// Send to every connected agent (outside the state lock).
fn broadcast(pipes: Vec<Arc<Pipe>>, msg: &ServiceToAgent) {
    for p in pipes {
        let _ = p.send(msg, SEND_TIMEOUT_MS);
    }
}

fn config_msg(c: &Config) -> ServiceToAgent {
    ServiceToAgent::Config(Box::new(c.without_secrets()))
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
    let clean = crate::cloud::last_stop_was_clean(&ctx.data.join("events.jsonl"));
    ctx.lock().record(&Record::ServiceStart {
        at_ms: unix_ms(),
        version: blockit_core::VERSION.into(),
        clean,
    });
    let cloud = {
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("cloud".into())
            .stack_size(512 * 1024)
            .spawn(move || crate::win::cloud::run(ctx))
            .ok()
    };
    let acc = {
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("pipe-accept".into())
            .spawn(move || accept_loop(ctx))
            .ok()
    };
    let protect = {
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("protect".into())
            .spawn(move || crate::win::enforce::run(ctx))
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
    if let Some(t) = protect {
        let _ = t.join();
    }
    let reason = ctx
        .stop_reason
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .or(if ctx.launcher == Launcher::Console {
            Some("console")
        } else {
            None
        });
    ctx.lock().record(&Record::ServiceStop {
        at_ms: unix_ms(),
        reason: reason.map(str::to_string),
    });
    ctx.cloud_stop.set();
    if let Some(t) = cloud {
        let _ = t.join();
    }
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
        slog!(
            "adopted running agent in session {session} (pid {})",
            child.pid
        );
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

/// A plain `config.json` dropped in the data folder: imported when there's
/// no sealed config yet (upgrade from S8) or in `--console` dev mode.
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
            // An imported file without a hash keeps the current password.
            if c.security.password_hash.is_none() {
                c.security = st.config.security.clone();
            }
            // Pairing, device id and command seq belong to the service
            // (S13): a dropped-in file never changes them.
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
    ctx.protect_wake.set();
    let msg = config_msg(&st.config);
    let pipes = st.agent_pipes();
    drop(st);
    broadcast(pipes, &msg);
}

fn stop_agents(ctx: &Ctx) {
    let console = ctx.launcher == Launcher::Console;
    if !ctx.shutdown_agents.load(Ordering::Relaxed) && !console {
        slog!("stopping; agents keep protecting and will report the gap");
        return;
    }
    let pipes = ctx.lock().agent_pipes();
    broadcast(pipes, &ServiceToAgent::Shutdown);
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

/// One pipe client: the first message says whether it's an agent or the
/// settings app.
fn serve(ctx: &Ctx, pipe: Arc<Pipe>) {
    let Ok(pid) = pipe.client_pid() else {
        return;
    };
    let Ok(mut reader) = Reader::new(pipe.clone()) else {
        return;
    };
    let first = match reader.next::<serde_json::Value>(&[ctx.stop.raw()], 5000) {
        Ok(Next::Msg(v)) => v,
        _ => {
            slog!("pipe client pid {pid}: no hello; dropped");
            return;
        }
    };
    if let Ok(UiToService::Hello { protocol, .. }) = serde_json::from_value(first.clone()) {
        serve_ui(ctx, &pipe, &mut reader, pid, protocol);
        return;
    }
    let (protocol, version) = match serde_json::from_value(first) {
        Ok(AgentToService::Hello {
            protocol,
            agent_version,
            ..
        }) => (protocol, agent_version),
        _ => {
            slog!("pipe client pid {pid}: no hello; dropped");
            return;
        }
    };
    serve_agent(ctx, &pipe, &mut reader, pid, protocol, version);
}

/// One agent connection: identity check, config, then messages.
fn serve_agent(
    ctx: &Ctx,
    pipe: &Arc<Pipe>,
    reader: &mut Reader,
    pid: u32,
    protocol: u32,
    version: String,
) {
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
                    Ok((id, s, st.config.without_secrets(), st.paused(), st.wrong_used()))
                }
            }
        }
    };
    let (id, session, config, paused, wrong_used) = match accepted {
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
            .is_ok()
        && paused.is_none_or(|until_ms| {
            pipe.send(&ServiceToAgent::Pause { until_ms }, SEND_TIMEOUT_MS)
                .is_ok()
        })
        && pipe.send(&wrong_used, SEND_TIMEOUT_MS).is_ok();
    if ok {
        let mut frames = blockit_core::dev::Assembler::default();
        loop {
            match reader.next::<AgentToService>(&[ctx.stop.raw()], 30_000) {
                Ok(Next::Msg(AgentToService::DevFrame {
                    id,
                    part,
                    parts,
                    data,
                })) => dev_frame(ctx, session, &mut frames, id, part, parts, &data),
                Ok(Next::Msg(m)) => handle(ctx, session, pipe, m),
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
        drop(st);
        // S25: its cards went with it; withdraw their requests.
        ctx.cloud.set_open(session, None);
        ctx.cloud_wake.set();
    }
}

/// One settings-app connection. Any interactive user may connect (the pipe
/// ACL); the password is the gate ([`crate::ui`]).
fn serve_ui(ctx: &Ctx, pipe: &Arc<Pipe>, reader: &mut Reader, pid: u32, protocol: u32) {
    let welcome = ServiceToUi::Welcome {
        protocol: PROTOCOL_VERSION,
        service_version: blockit_core::VERSION.into(),
    };
    if protocol != PROTOCOL_VERSION {
        slog!("settings app pid {pid} speaks protocol {protocol}; dropped");
        let _ = pipe.send(&welcome, SEND_TIMEOUT_MS);
        return;
    }
    {
        let mut st = ctx.lock();
        if st.ui_conns >= MAX_UI_CONNS {
            drop(st);
            let _ = pipe.send(
                &ServiceToUi::Error {
                    code: UiErrorCode::Internal,
                    message: "Too many settings windows are open.".into(),
                },
                SEND_TIMEOUT_MS,
            );
            return;
        }
        st.ui_conns += 1;
    }
    let session = process_session(pid).unwrap_or(u32::MAX);
    slog!("settings app connected (pid {pid}, session {session})");
    let mut conn = UiConn::new(Instant::now());
    if pipe.send(&welcome, SEND_TIMEOUT_MS).is_ok() {
        loop {
            match reader.next::<UiToService>(&[ctx.stop.raw()], 30_000) {
                Ok(Next::Msg(req)) => {
                    let r = ui_request(ctx, &mut conn, req);
                    if pipe.send(&r, SEND_TIMEOUT_MS).is_err() {
                        break;
                    }
                }
                Ok(Next::Timeout) if conn.last_request.elapsed() < UI_DROP_AFTER => {}
                Ok(_) => break,
                Err(_) => break,
            }
        }
    }
    ctx.lock().ui_conns -= 1;
    slog!("settings app disconnected (pid {pid})");
}

fn ui_request(ctx: &Ctx, conn: &mut UiConn, req: UiToService) -> ServiceToUi {
    let (day, minute) = crate::win::svc::local_clock();
    let mut guard = ctx.lock();
    let st = &mut *guard;
    let agents_connected = st.agents_connected();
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
        return crate::win::cloud::ui(ctx, *r);
    }
    for r in &out.records {
        st.record(r);
    }
    let mut reply = match out.local.take() {
        Some(l) if matches!(*l, UiToService::GetDev | UiToService::ClearDev) => {
            dev_reply(ctx, &st.config, &l)
        }
        Some(l)
            if matches!(
                *l,
                UiToService::GetStorage
                    | UiToService::ClearStore { .. }
                    | UiToService::ListDevFrames { .. }
                    | UiToService::DeleteDevFrame { .. }
            ) =>
        {
            storage_reply(ctx, st, &l)
        }
        Some(l) => st.local_reply(&l),
        None => out.reply.unwrap_or(ServiceToUi::Ok),
    };
    if out
        .records
        .iter()
        .any(|r| matches!(r, Record::Struggling { .. } | Record::UpdateRequested { .. }))
    {
        slog!("telling partners now (\"I'm struggling\" or \"Ask to update\")");
        ctx.cloud.flush_now.store(true, std::sync::atomic::Ordering::Relaxed);
        ctx.cloud_wake.set();
    }
    if let Some(t) = &out.uninstall {
        match crate::gate::write_ticket(&ctx.data, &Dpapi, t) {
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
                ctx.protect_wake.set();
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
    let pipes = st.agent_pipes();
    drop(guard);
    for m in &to_agents {
        broadcast(pipes.clone(), m);
    }
    reply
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
        AgentToService::AsksOpen { ids } => {
            drop(st);
            ctx.cloud.set_open(session, Some(ids));
            ctx.cloud_wake.set();
        }
        AgentToService::UnblockRequest { id, app, domain, category } => {
            st.record(&Record::UnblockRequest {
                at_ms: unix_ms(),
                session,
                app: app.clone(),
            });
            let remote = &st.config.remote;
            let can = remote.enabled && !remote.partners.is_empty();
            drop(st);
            if can {
                // S25: its card waits from now (the agent's AsksOpen may
                // come a tick later), so the withdraw sweep keeps it.
                {
                    let mut open = ctx.cloud.open.lock().unwrap_or_else(|p| p.into_inner());
                    let ids = open.entry(session).or_default();
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
                ctx.cloud
                    .asks
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(crate::win::cloud::Ask {
                        session,
                        id,
                        app,
                        domain,
                        category,
                    });
                ctx.cloud_wake.set();
            } else {
                let _ = pipe.send(
                    &ServiceToAgent::AskState {
                        id,
                        state: blockit_core::ipc::AskState::Failed,
                    },
                    SEND_TIMEOUT_MS,
                );
            }
        }
        AgentToService::FalseBlockReport { app, .. } => {
            let ask = st.config.wrong_asks_partner();
            let nth = match st.wrong_used() {
                ServiceToAgent::WrongUsed { used, .. } => used + 1,
                _ => 1,
            };
            st.record(&Record::FalseBlockReport {
                at_ms: unix_ms(),
                session,
                app,
                ask,
                nth,
            });
            let used = st.wrong_used();
            drop(st);
            let _ = pipe.send(&used, SEND_TIMEOUT_MS);
        }
        // macOS only.
        AgentToService::Permissions(_) => {}
        AgentToService::Improve(s) => {
            let imp = st.config.improve;
            drop(st);
            if imp.share && imp.install_id.is_some() {
                let mut q = ctx.cloud.improve.lock().unwrap_or_else(|p| p.into_inner());
                if q.len() < crate::win::cloud::IMPROVE_QUEUE {
                    q.push(s.cleaned());
                }
                if q.len() >= crate::win::cloud::IMPROVE_BATCH {
                    ctx.cloud_wake.set();
                }
            }
        }
        // Taken by `serve_agent`.
        AgentToService::DevFrame { .. } | AgentToService::Hello { .. } => {}
    }
}

/// S16d: where dev frames are kept (admin-only, under the data folder).
fn dev_store(ctx: &Ctx) -> blockit_core::dev::DevStore {
    blockit_core::dev::DevStore::new(ctx.data.join("dev"))
}

/// S16d: one chunk of a "This is wrong" frame. Saved (sealed, capped) only
/// while dev mode is on; the work happens off the state lock.
fn dev_frame(
    ctx: &Ctx,
    session: u32,
    frames: &mut blockit_core::dev::Assembler,
    id: u64,
    part: u32,
    parts: u32,
    data: &str,
) {
    let Some(bytes) = blockit_core::dev::b64_decode(data) else {
        slog!("dev frame from session {session}: bad chunk; dropped");
        return;
    };
    let Some(plain) = frames.add(id, part, parts, &bytes) else {
        return;
    };
    if !ctx.dev_enabled() {
        slog!("dev frame from session {session} ignored: developer mode is off");
        return;
    }
    let at_ms = blockit_core::dev::peek_meta(&plain).map_or(unix_ms(), |m| m.at_ms);
    let store = dev_store(ctx);
    match store.save(&plain, at_ms, &blockit_core::dpapi::DpapiMachine) {
        Ok(_) => {
            let u = store.usage();
            slog!(
                "dev frame saved (session {session}); {} frames, {:.1} MB",
                u.frames,
                u.bytes as f64 / 1_048_576.0
            );
        }
        Err(e) => slog!("couldn't save a dev frame: {e}"),
    }
}

fn dev_reply(ctx: &Ctx, config: &Config, req: &UiToService) -> ServiceToUi {
    let store = dev_store(ctx);
    if matches!(req, UiToService::ClearDev) {
        let n = store.clear();
        slog!("dev frames cleared from the app ({n} deleted)");
    }
    let u = store.usage();
    ServiceToUi::Dev(blockit_core::ipc::DevView {
        enabled: config.dev.enabled,
        frames: u.frames,
        bytes: u.bytes,
        cap_bytes: store.cap,
    })
}

/// S16d Storage page. Sizes are worked out here, on request only.
fn storage_reply(ctx: &Ctx, st: &mut State, req: &UiToService) -> ServiceToUi {
    use blockit_core::storage::{self, StoreId};
    let paths = storage::ServicePaths {
        data: ctx.data.clone(),
        install: ctx.agent_exe.parent().map(PathBuf::from).unwrap_or_default(),
    };
    match req {
        UiToService::ListDevFrames { offset } => return dev_frames_page(ctx, *offset),
        UiToService::DeleteDevFrame { name, offset } => {
            if dev_store(ctx).delete(name) {
                slog!("a dev frame was deleted from the app");
            }
            return dev_frames_page(ctx, *offset);
        }
        UiToService::ClearStore { store } => match store {
            StoreId::DevFrames => {
                let n = dev_store(ctx).clear();
                slog!("storage: dev frames cleared ({n})");
            }
            StoreId::ServiceLog => {
                storage::delete_files(&paths.files(StoreId::ServiceLog));
                slog!("storage: the service log was cleared from the app");
            }
            StoreId::Events => {
                // Keep what isn't online yet, so a partner still gets it.
                let cursor = crate::cloud::load_creds(&ctx.data, &Dpapi)
                    .filter(|c| c.device_id.is_some())
                    .map(|c| c.event_cursor_ms);
                let _ = std::fs::remove_file(ctx.data.join("events.1.jsonl"));
                let live = ctx.data.join("events.jsonl");
                let text = std::fs::read_to_string(&live).unwrap_or_default();
                if let Err(e) = crate::state::write_atomic(&live, storage::trim_events(&text, cursor).as_bytes()) {
                    slog!("storage: events.jsonl: {e}");
                }
                slog!("storage: the event history was cleared from the app");
            }
            StoreId::Stats => {
                storage::delete_files(&paths.files(StoreId::Stats));
                st.recall = RecallStore::load(ctx.data.join("recall.json"));
                st.stats = crate::state::StatsStore::load(ctx.data.join("stats.json"));
                st.stats.streaks.begin(crate::win::svc::local_day());
                let _ = st.stats.save();
                slog!("storage: stats cleared from the app");
            }
            // Needed, or kept by the app itself.
            _ => {}
        },
        _ => {}
    }
    ServiceToUi::Storage {
        items: paths.inventory(dev_store(ctx).cap, blockit_core::stats::KEEP_DAYS as u32),
    }
}

/// Dev frames per page: thumbnails stay well under the 1 MiB pipe frame.
const DEV_PAGE: usize = 8;
const DEV_THUMB_W: u32 = 192;

fn dev_frames_page(ctx: &Ctx, offset: u32) -> ServiceToUi {
    use blockit_core::dev::{decode_plain, open_file};
    let store = dev_store(ctx);
    let mut all = store.list();
    all.reverse();
    let mut frames = Vec::new();
    let mut budget: usize = 640 * 1024;
    for (path, bytes) in all.iter().skip(offset as usize).take(DEV_PAGE) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let Ok((meta, bgr)) = std::fs::read(path)
            .ok()
            .and_then(|b| open_file(&b, &blockit_core::dpapi::DpapiMachine).ok())
            .ok_or(())
            .and_then(|p| decode_plain(&p).map_err(|_| ()))
        else {
            continue;
        };
        let thumb = blockit_core::storage::thumb_png(&bgr, meta.width, meta.height, DEV_THUMB_W)
            .map(|png| format!("data:image/png;base64,{}", blockit_core::dev::b64_encode(&png)))
            .filter(|t| t.len() <= budget);
        budget -= thumb.as_ref().map_or(0, String::len);
        frames.push(blockit_core::ipc::DevFrameInfo {
            name,
            bytes: *bytes,
            at_ms: meta.at_ms,
            top: meta.crops.iter().map(|c| c.classes[1] + c.classes[3]).reduce(f32::max),
            app: meta.app,
            source: meta.source,
            score: meta.score.filter(|s| s.is_finite()),
            strictness: meta.strictness,
            thumb,
        });
    }
    ServiceToUi::DevFrames(blockit_core::ipc::DevFramesView {
        total: all.len() as u32,
        offset,
        frames,
    })
}

/// A random (v4) UUID from the OS CSPRNG (nil if it fails, which then
/// just means no sharing id).
fn random_uuid() -> uuid::Uuid {
    use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    let mut b = [0u8; 16];
    // SAFETY: writes exactly the slice we pass.
    let st = unsafe { BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if st.is_ok() {
        uuid::Builder::from_random_bytes(b).into_uuid()
    } else {
        uuid::Uuid::nil()
    }
}
