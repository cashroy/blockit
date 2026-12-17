//! The `cloud` thread (S13): keeps this device in touch with Supabase while
//! online features are on (`remote.enabled`).
//!
//! - **Check-in** (`device_checkin`) every `remote.heartbeat_secs` (5 min):
//!   the heartbeat the tamper sweep watches, plus the partner list.
//! - **Commands**: a Realtime socket (own thread, blocked in a receive)
//!   only wakes us; commands are always read with
//!   `device_pending_commands` and checked (seq, server-clock expiry,
//!   signature when a partner key is known) before they're applied and
//!   acked. While the socket isn't live we poll every 60 s.
//! - **Events**: new `events.jsonl` records → `device_events` (count-only,
//!   see `crate::cloud::to_event`), at most once a minute, and once more
//!   as the service stops (so `uninstall_started` gets out before the
//!   uninstaller deletes the data folder).
//!
//! - **Content** (S15, S15b): the person's partner quotes, verse picks and
//!   built-in pack choice, re-read when the check-in's `content_rev` moves
//!   (Realtime nudges a check-in at once), at least hourly, and when the
//!   Quotes page asks (works locked, at most every 15 s); cached in the
//!   sealed config. A pack choice made on this PC is sent first. The verse
//!   switch and the mode are pushed when they change; the weekly summary
//!   (counts only) goes out once a week.
//!
//! Idle cost: one wait per 25 s while the socket is up (its heartbeat), a
//! check-in every 5 min; nothing at all while online features are off.
//!
//! S24: the macOS daemon runs this same file (`mac::cloud`); the few
//! OS-specific lines are `cfg`-gated below.

use crate::cloud::{self as logic, Creds, load_creds, save_creds};
use crate::slog;
use crate::state::{Record, unix_ms};
use super::run::Ctx;
use blockit_cloud::client::{Checkin, Client, Pending, Project};
use blockit_cloud::command::{Decision, decide};
use blockit_cloud::http::{NetError, WebSocket, WsConnect};
use blockit_cloud::keys::{DeviceKey, b64_decode, b64_encode};
use blockit_cloud::realtime::{self, Incoming};
use blockit_cloud::report::fold_blocks;
#[cfg(target_os = "macos")]
use blockit_cloud::machttp::MacHttp as OsHttp;
#[cfg(windows)]
use blockit_cloud::winhttp::WinHttp as OsHttp;
use blockit_core::config::{Partner, PartnerRole};
#[cfg(windows)]
use blockit_core::dpapi::Dpapi as Sealer;
use blockit_core::ipc::{RemoteView, ServiceToUi, UiErrorCode, UiToService};
#[cfg(windows)]
use blockit_core::pipe::{Waited, wait_any};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;
use zeroize::Zeroizing;

#[cfg(target_os = "macos")]
use super::store::RootDir as Sealer;
#[cfg(target_os = "macos")]
const PLATFORM: &str = "macos";
#[cfg(windows)]
const PLATFORM: &str = "windows";

/// Poll this often while Realtime isn't live.
const POLL_FALLBACK: Duration = Duration::from_secs(60);
/// Upload new local events at most this often.
const UPLOAD_EVERY: Duration = Duration::from_secs(60);
/// While a pairing code is on screen, check in this often so the new
/// partner shows up quickly.
const PAIRING_CHECKIN: Duration = Duration::from_secs(20);
/// Realtime socket silent this long (heartbeat replies stopped): drop it.
const RT_STALE_MS: i64 = 70_000;
const RT_RETRY_MIN: Duration = Duration::from_secs(30);
const RT_RETRY_MAX: Duration = Duration::from_secs(600);
/// A UI request waits this long for the cloud thread.
const UI_TIMEOUT: Duration = Duration::from_secs(30);
/// Partner content is re-read at least this often (S15b: hourly; changes
/// normally arrive sooner through `content_rev`).
const CONTENT_EVERY: Duration = Duration::from_secs(60 * 60);
/// The app's "check for new ones" (works locked) reaches the server at most
/// this often.
const REFRESH_MIN: Duration = Duration::from_secs(15);

struct Job {
    req: UiToService,
    reply: Sender<ServiceToUi>,
}

/// What the rest of the service shares with the cloud thread.
#[derive(Debug)]
pub struct Shared {
    tx: Mutex<Sender<Job>>,
    rx: Mutex<Option<Receiver<Job>>>,
    view: Mutex<RemoteView>,
    /// Upload new events now (sleep, uninstall).
    pub flush_now: AtomicBool,
    /// Realtime is joined and recently heard from.
    live: AtomicBool,
    /// S16d "Help improve block it." samples waiting to be sent.
    pub improve: Mutex<Vec<blockit_core::dev::ImproveSample>>,
    /// S17c: unblock requests waiting to be sent.
    pub asks: Mutex<Vec<Ask>>,
    /// S17c: sent unblock requests (server id → which card, which app/site),
    /// so an approval reaches the right card.
    pub asked: Mutex<HashMap<Uuid, Asked>>,
    /// S25: per agent session, the requests whose cards still wait
    /// (`AgentToService::AsksOpen`). Anything else is withdrawn.
    pub open: Mutex<HashMap<u32, Vec<u64>>>,
    /// S25: tell the server which requests still wait (set at start, so
    /// requests left pending by an earlier run are withdrawn too).
    pub withdraw_due: AtomicBool,
}

/// S17c: an unblock request from an agent ("This is wrong" after the wait).
#[derive(Debug, Clone)]
pub struct Ask {
    pub session: u32,
    pub id: u64,
    pub app: String,
    /// S25: the site's host, when the window was a browser in front.
    pub domain: Option<String>,
    pub category: blockit_core::event::Category,
}

/// S25: a sent request, kept until it's answered or its card goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    /// The agent's session and its own number for the card.
    pub session: u32,
    pub id: u64,
    pub app: String,
    pub domain: Option<String>,
}

impl Shared {
    /// S25: an agent's waiting cards changed (`None`: the agent went).
    pub fn set_open(&self, session: u32, ids: Option<Vec<u64>>) {
        let mut open = lock(&self.open);
        match ids {
            Some(ids) => open.insert(session, ids),
            None => open.remove(&session),
        };
        drop(open);
        self.withdraw_due.store(true, Ordering::Relaxed);
    }

    /// S25: take the sent request `request` for an answer, if its card
    /// still waits.
    pub fn take_asked(&self, request: &Uuid) -> Option<Asked> {
        let a = lock(&self.asked).remove(request)?;
        let waits = lock(&self.open)
            .get(&a.session)
            .is_some_and(|ids| ids.contains(&a.id));
        waits.then_some(a)
    }

    /// S25: drop sent requests whose cards went; the ids still waiting.
    fn still_waiting(&self) -> Vec<Uuid> {
        let open = lock(&self.open);
        let mut asked = lock(&self.asked);
        asked.retain(|_, a| open.get(&a.session).is_some_and(|ids| ids.contains(&a.id)));
        let mut keep: Vec<Uuid> = asked.keys().copied().collect();
        keep.sort_unstable();
        keep
    }
}

/// S17c: sent requests kept for approvals (the oldest go first).
const ASKED_KEEP: usize = 100;

/// S16d: samples per request (the server takes at most this many).
pub const IMPROVE_BATCH: usize = 50;
/// S16d: samples kept while offline (the oldest are kept; later ones drop).
pub const IMPROVE_QUEUE: usize = 200;
/// S16d: send at most this often unless a batch is full.
const IMPROVE_EVERY: Duration = Duration::from_secs(10 * 60);

impl std::fmt::Debug for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Job")
    }
}

impl Shared {
    pub fn new() -> Self {
        let (tx, rx) = channel();
        Self {
            tx: Mutex::new(tx),
            rx: Mutex::new(Some(rx)),
            view: Mutex::new(RemoteView::default()),
            flush_now: AtomicBool::new(false),
            live: AtomicBool::new(false),
            improve: Mutex::new(Vec::new()),
            asks: Mutex::new(Vec::new()),
            asked: Mutex::new(HashMap::new()),
            open: Mutex::new(HashMap::new()),
            withdraw_due: AtomicBool::new(true),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// A settings-app request that passed the checks in `ui::handle`.
pub fn ui(ctx: &Ctx, req: UiToService) -> ServiceToUi {
    if req == UiToService::GetRemote {
        return ServiceToUi::Remote(view(ctx));
    }
    let (reply, rx) = channel();
    if lock(&ctx.cloud.tx).send(Job { req, reply }).is_err() {
        return offline_err("Online features aren't running.");
    }
    ctx.cloud_wake.set();
    rx.recv_timeout(UI_TIMEOUT)
        .unwrap_or_else(|_| offline_err("block it. online didn't answer in time."))
}

fn view(ctx: &Ctx) -> RemoteView {
    let cfg = ctx.config();
    let mut v = lock(&ctx.cloud.view).clone();
    v.enabled = cfg.remote.enabled;
    v.registered = cfg.remote.device_id.is_some();
    v.partners = cfg.remote.partners.clone();
    v.live = v.enabled && ctx.cloud.live.load(Ordering::Relaxed);
    v
}

fn offline_err(msg: &str) -> ServiceToUi {
    ServiceToUi::Error {
        code: UiErrorCode::Offline,
        message: msg.into(),
    }
}

fn net_err(e: &NetError) -> ServiceToUi {
    match e {
        NetError::Offline(_) => {
            offline_err("Can't reach block it. online. Check the internet connection.")
        }
        NetError::Status(_, m) | NetError::Bad(m) => offline_err(&format!("block it. online: {m}")),
    }
}

/// 32 bytes from the OS CSPRNG.
#[cfg(windows)]
fn random_seed() -> Option<Zeroizing<[u8; 32]>> {
    use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    let mut seed = Zeroizing::new([0u8; 32]);
    // SAFETY: writes exactly the slice we pass.
    let st = unsafe { BCryptGenRandom(None, &mut seed[..], BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    st.is_ok().then_some(seed)
}

/// 32 bytes from the OS CSPRNG.
#[cfg(target_os = "macos")]
fn random_seed() -> Option<Zeroizing<[u8; 32]>> {
    use std::io::Read;
    let mut seed = Zeroizing::new([0u8; 32]);
    let mut f = std::fs::File::open("/dev/urandom").ok()?;
    f.read_exact(&mut seed[..]).ok()?;
    Some(seed)
}

/// Sleep until there's work, the stop signal, or `wait_ms` passes. `false`:
/// waiting failed (back off a little).
#[cfg(windows)]
fn wait_for_work(ctx: &Ctx, wait_ms: u32) -> bool {
    wait_any(&[ctx.cloud_stop.raw(), ctx.cloud_wake.raw()], wait_ms) != Waited::Failed
}

#[cfg(target_os = "macos")]
fn wait_for_work(ctx: &Ctx, wait_ms: u32) -> bool {
    ctx.cloud_wake.wait(Duration::from_millis(u64::from(wait_ms)));
    true
}

/// The Realtime connection, shared with its reader thread.
#[derive(Default)]
struct Rt {
    ws: Mutex<Option<Arc<dyn WebSocket>>>,
    alive: AtomicBool,
    joined: AtomicBool,
    change: AtomicBool,
    /// S15b: the person's content changed (check in now).
    content_change: AtomicBool,
    last_rx_ms: AtomicI64,
    refs: AtomicU64,
}

impl Rt {
    fn next_ref(&self) -> u64 {
        self.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn live(&self) -> bool {
        self.joined.load(Ordering::Relaxed)
            && unix_ms() - self.last_rx_ms.load(Ordering::Relaxed) < RT_STALE_MS
    }

    fn send(&self, text: &str) -> bool {
        let ws = lock(&self.ws).clone();
        ws.is_some_and(|w| w.send_text(text).is_ok())
    }

    fn close(&self) {
        if let Some(w) = lock(&self.ws).clone() {
            w.close();
        }
    }
}

struct Worker {
    /// S16d: last "Help improve" send.
    last_improve: Option<Instant>,
    ctx: Arc<Ctx>,
    http: Arc<OsHttp>,
    project: Project,
    creds: Creds,
    /// Access token and when to refresh it.
    session: Option<(Zeroizing<String>, Instant)>,
    next_checkin: Instant,
    checkin_fails: u32,
    next_poll: Instant,
    last_upload: Option<Instant>,
    log_len: u64,
    pairing_until: Option<Instant>,
    rt: Arc<Rt>,
    rt_retry_at: Instant,
    rt_fails: u32,
    rt_next_hb: Instant,
    /// Outcomes already decided, by command id (re-ack the same answer).
    decided: HashMap<Uuid, (&'static str, String)>,
    /// S15: next partner-content read.
    next_content: Instant,
    /// S15b: the `content_rev` last read (None: read at the next check-in).
    content_rev: Option<i64>,
    /// S15b: last content read the app asked for.
    last_refresh: Option<Instant>,
    /// S15: a failed settings push (verses, mode, summary) waits until then.
    next_push: Instant,
}

pub fn run(ctx: Arc<Ctx>) {
    let Some(rx) = lock(&ctx.cloud.rx).take() else {
        return;
    };
    let http = match OsHttp::new() {
        Ok(h) => Arc::new(h),
        Err(e) => {
            slog!("online features unavailable: {e}");
            return;
        }
    };
    let now = Instant::now();
    let creds = load_creds(&ctx.data, &Sealer).unwrap_or_default();
    let mut w = Worker {
        ctx: ctx.clone(),
        http,
        project: blockit_cloud::project(),
        creds,
        session: None,
        next_checkin: now,
        checkin_fails: 0,
        next_poll: now,
        last_upload: None,
        log_len: 0,
        pairing_until: None,
        rt: Arc::new(Rt::default()),
        rt_retry_at: now,
        rt_fails: 0,
        rt_next_hb: now,
        decided: HashMap::new(),
        next_content: now,
        content_rev: None,
        last_refresh: None,
        next_push: now,
        last_improve: None,
    };
    loop {
        let wait = w.next_wait();
        let ok = wait_for_work(&ctx, wait);
        if ctx.cloud_stop.is_set() {
            break;
        }
        if !ok {
            std::thread::sleep(Duration::from_secs(5));
        }
        ctx.cloud_wake.reset();
        while let Ok(job) = rx.try_recv() {
            let r = w.handle_ui(job.req);
            let _ = job.reply.send(r);
        }
        w.tick();
        w.asks();
        w.withdraw();
        w.improve(false);
        ctx.cloud.live.store(w.online() && w.rt.live(), Ordering::Relaxed);
    }
    w.final_flush();
    w.improve(true);
    w.rt.close();
}

impl Worker {
    /// S17c: send queued unblock requests (a row in `unblock_requests`; its
    /// insert trigger pushes to the partners). The app's name, the site's
    /// host (S25: Parent mode or "include domains") and the category, never
    /// a title, URL or screen text.
    fn asks(&mut self) {
        use blockit_core::ipc::{AskState, ServiceToAgent};
        let asks = std::mem::take(&mut *lock(&self.ctx.cloud.asks));
        for a in asks {
            let state = match (self.online(), self.creds.device_id) {
                (true, Some(device)) => {
                    let app: String = a
                        .app
                        .chars()
                        .filter(|c| *c != '/' && *c != '\\')
                        .take(128)
                        .collect();
                    let domain = logic::request_domain(&self.ctx.config(), a.domain.as_deref());
                    let row = json!({
                        "device_id": device,
                        "app_name": if app.is_empty() { "unknown".to_string() } else { app },
                        "domain": domain,
                        "category": a.category,
                    });
                    let r = self.token().and_then(|t| {
                        self.client()
                            .insert_returning_id(&t, "unblock_requests", &row)
                    });
                    match r {
                        Ok(id) => {
                            let mut m = lock(&self.ctx.cloud.asked);
                            if m.len() >= ASKED_KEEP {
                                m.clear();
                            }
                            m.insert(
                                id,
                                Asked {
                                    session: a.session,
                                    id: a.id,
                                    app: a.app.clone(),
                                    domain,
                                },
                            );
                            slog!("unblock request sent ({})", a.app);
                            AskState::Sent
                        }
                        Err(e) => {
                            slog!("couldn't send an unblock request: {e}");
                            AskState::Failed
                        }
                    }
                }
                _ => AskState::Failed,
            };
            self.ctx
                .to_agent(a.session, &ServiceToAgent::AskState { id: a.id, state });
        }
    }

    /// S25: withdraw this device's pending requests whose cards went (let
    /// off, closed, left the page, or an earlier run's), so the partner's
    /// phone stops offering an approval nobody waits for.
    fn withdraw(&mut self) {
        if !self.online() || !self.ctx.cloud.withdraw_due.swap(false, Ordering::Relaxed) {
            return;
        }
        let keep = self.ctx.cloud.still_waiting();
        let args = json!({ "p_keep": keep });
        let r = self
            .token()
            .and_then(|t| self.client().rpc::<i64>(&t, "device_withdraw_unblocks", args));
        match r {
            Ok(0) => {}
            Ok(n) => slog!("withdrew {n} unblock request(s) whose card went"),
            // Refused (e.g. the server doesn't know the call yet): don't loop.
            Err(NetError::Status(s, m)) if (400..500).contains(&s) && s != 401 && s != 429 => {
                slog!("couldn't withdraw unblock requests ({s}: {m})");
            }
            Err(e) => {
                slog!("unblock requests not withdrawn yet ({e})");
                self.ctx.cloud.withdraw_due.store(true, Ordering::Relaxed);
            }
        }
    }

    /// S16d: send queued "Help improve" samples (anonymous RPC, any install,
    /// online features or not). Numbers only.
    fn improve(&mut self, stopping: bool) {
        let cfg = self.ctx.improve();
        let mut q = lock(&self.ctx.cloud.improve);
        let Some(id) = cfg.install_id.filter(|id| cfg.share && !id.is_nil()) else {
            q.clear();
            return;
        };
        let due = self.last_improve.is_none_or(|t| t.elapsed() >= IMPROVE_EVERY);
        if q.is_empty() || !(stopping || due || q.len() >= IMPROVE_BATCH) {
            return;
        }
        let n = q.len().min(IMPROVE_BATCH);
        let batch: Vec<_> = q.drain(..n).collect();
        drop(q);
        self.last_improve = Some(Instant::now());
        let args = serde_json::json!({ "p_install": id, "p_samples": batch });
        match self.client().rpc_anon("submit_improve", args) {
            Ok(()) => slog!("sent {n} improve samples"),
            // Refused (limit, bad row): drop them, never retry in a loop.
            Err(NetError::Status(s, m)) if (400..500).contains(&s) => {
                slog!("improve samples refused ({s}: {m}); dropped");
            }
            Err(e) => {
                slog!("improve samples not sent ({e}); kept for later");
                let mut q = lock(&self.ctx.cloud.improve);
                let room = IMPROVE_QUEUE.saturating_sub(q.len());
                q.splice(0..0, batch.into_iter().take(room));
            }
        }
    }

    fn client(&self) -> Client<'_> {
        Client {
            http: &*self.http,
            project: &self.project,
        }
    }

    fn online(&self) -> bool {
        let cfg = self.ctx.config();
        cfg.remote.enabled && self.creds.device_id.is_some() && !self.creds.lost
    }

    fn save(&self) {
        if let Err(e) = save_creds(&self.ctx.data, &Sealer, &self.creds) {
            slog!("cloud.dat: {e}");
        }
    }

    fn set_problem(&self, p: Option<&str>) {
        lock(&self.ctx.cloud.view).problem = p.map(str::to_string);
    }

    fn next_wait(&self) -> u32 {
        if !self.online() {
            return 10 * 60 * 1000;
        }
        let now = Instant::now();
        let mut due = self.next_checkin.min(self.next_poll).min(now + UPLOAD_EVERY);
        if self.rt.alive.load(Ordering::Relaxed) {
            due = due.min(self.rt_next_hb);
        } else {
            due = due.min(self.rt_retry_at);
        }
        due.saturating_duration_since(now).as_millis().clamp(50, 600_000) as u32
    }

    /// A valid access token, refreshing (and storing the rotated refresh
    /// token) when it's within 5 minutes of expiry.
    fn token(&mut self) -> Result<Zeroizing<String>, NetError> {
        if let Some((t, refresh_at)) = &self.session
            && Instant::now() < *refresh_at
        {
            return Ok(t.clone());
        }
        if self.creds.refresh_token.is_empty() {
            return Err(NetError::Bad("not signed in".into()));
        }
        match self.client().refresh(&self.creds.refresh_token) {
            Ok(t) => {
                self.creds.refresh_token = t.refresh_token.clone();
                self.save();
                let at = Instant::now() + Duration::from_secs(t.expires_in.saturating_sub(300).max(60));
                let tok = Zeroizing::new(t.access_token.clone());
                self.session = Some((tok.clone(), at));
                if self.rt.joined.load(Ordering::Relaxed)
                    && let Some(d) = self.creds.device_id
                {
                    self.rt.send(&realtime::access_token(d, &tok, self.rt.next_ref()));
                }
                Ok(tok)
            }
            Err(NetError::Status(s, m)) if (400..500).contains(&s) && s != 429 => {
                slog!("online sign-in refused ({s}: {m}); this device must turn online features on again");
                self.creds.lost = true;
                self.save();
                self.session = None;
                self.set_problem(Some(
                    "This PC's online sign-in was lost. Turn online features off and on again, then pair again.",
                ));
                Err(NetError::Status(s, m))
            }
            Err(e) => Err(e),
        }
    }

    fn tick(&mut self) {
        if !self.online() {
            if self.rt.alive.load(Ordering::Relaxed) {
                self.rt.close();
            }
            return;
        }
        let now = Instant::now();
        if self.rt.change.swap(false, Ordering::Relaxed) {
            self.next_poll = now;
        }
        if self.rt.content_change.swap(false, Ordering::Relaxed) {
            self.next_checkin = now;
        }
        if now >= self.next_checkin {
            self.checkin();
        }
        self.upload_if_due(false);
        if Instant::now() >= self.next_poll {
            self.poll();
        }
        self.realtime();
    }

    fn checkin(&mut self) {
        let res = self.token().and_then(|t| {
            self.client().rpc::<Checkin>(
                &t,
                "device_checkin",
                json!({ "p_app_version": blockit_core::VERSION }),
            )
        });
        let now = Instant::now();
        let heartbeat = Duration::from_secs(self.ctx.config().remote.heartbeat_secs.max(60) as u64);
        let pairing = self.pairing_until.is_some_and(|t| now < t);
        match res {
            Ok(c) => {
                if self.checkin_fails > 0 {
                    slog!("online again");
                }
                self.checkin_fails = 0;
                {
                    let mut v = lock(&self.ctx.cloud.view);
                    v.last_checkin_ms = Some(unix_ms());
                    v.problem = None;
                }
                let changed = self.mirror_partners(&c);
                if c.pending > 0 {
                    self.next_poll = now;
                }
                self.next_checkin = now + if pairing { PAIRING_CHECKIN } else { heartbeat };
                self.upload_if_due(true);
                let moved = c.content_rev.is_some() && c.content_rev != self.content_rev;
                let dirty = self.ctx.config().content.pack_dirty;
                if (changed || moved || dirty || now >= self.next_content) && self.sync_content().is_ok() {
                    self.content_rev = c.content_rev;
                }
                if now >= self.next_push {
                    self.push_settings();
                }
            }
            Err(e) => {
                self.checkin_fails += 1;
                if self.checkin_fails == 1 {
                    slog!("check-in failed: {e}");
                }
                if !self.creds.lost {
                    self.set_problem(Some("Offline: will keep trying."));
                }
                let back = Duration::from_secs(30u64 << self.checkin_fails.min(4)).min(heartbeat);
                self.next_checkin = now + back;
            }
        }
    }

    /// Mirror the partner list; true when it changed.
    fn mirror_partners(&self, c: &Checkin) -> bool {
        let partners: Vec<Partner> = c
            .partners
            .iter()
            .map(|p| Partner {
                user_id: p.partner_id,
                display_name: p.display_name.chars().take(40).collect(),
                role: if p.role == "parent" {
                    PartnerRole::Parent
                } else {
                    PartnerRole::Accountability
                },
                paired_at_ms: p.paired_at_ms,
            })
            .collect();
        if self.ctx.config().remote.partners != partners {
            slog!("partners now: {}", partners.len());
            if let Err(e) = self.ctx.update_config(|c| c.remote.partners = partners) {
                slog!("couldn't store partners: {e}");
            }
            return true;
        }
        false
    }

    /// S15/S15b: send a pack choice made here, then read the person's
    /// partner quotes, verse picks and pack choice into the config cache.
    fn sync_content(&mut self) -> Result<(), NetError> {
        self.next_content = Instant::now() + CONTENT_EVERY;
        let t = self.token()?;
        let cfg = self.ctx.config();
        if cfg.content.pack_dirty {
            let (off, hidden) = (cfg.content.pack_off, cfg.content.pack_hidden.clone());
            let r = self.client().rpc::<Value>(
                &t,
                "device_set_pack",
                json!({ "p_off": off, "p_hidden": hidden }),
            );
            match r {
                Ok(_) => {
                    slog!("quote pack choice sent");
                    // Only if it wasn't changed again meanwhile.
                    if let Err(e) = self.ctx.update_config(|c| {
                        if c.content.pack_off == off && c.content.pack_hidden == hidden {
                            c.content.pack_dirty = false;
                        }
                    }) {
                        slog!("couldn't store the pack choice: {e}");
                    }
                }
                Err(e) => {
                    slog!("couldn't send the quote pack choice: {e}");
                    self.next_content = Instant::now() + Duration::from_secs(5 * 60);
                    return Err(e);
                }
            }
        }
        let res = self
            .client()
            .select::<logic::QuoteRow>(
                &t,
                "quotes",
                "select=partner_id,text,author&order=created_at.asc&limit=1000",
            )
            .and_then(|q| {
                self.client()
                    .select::<logic::VerseRow>(
                        &t,
                        "verse_picks",
                        "select=partner_id,book,chapter,verse_start,verse_end&order=created_at.asc&limit=1000",
                    )
                    .map(|v| (q, v))
            })
            .and_then(|(q, v)| {
                self.client()
                    .select::<logic::PackRow>(&t, "people", "select=pack_off,pack_hidden&limit=1")
                    .map(|p| (q, v, p.into_iter().next()))
            });
        let (quotes, verses, pack) = match res {
            Ok(x) => x,
            Err(e) => {
                slog!("couldn't read partner quotes: {e}");
                self.next_content = Instant::now() + Duration::from_secs(5 * 60);
                return Err(e);
            }
        };
        let cfg = self.ctx.config();
        let (q, v) = logic::content_from_rows(&quotes, &verses, &cfg.remote.partners);
        let pack = pack.as_ref().and_then(logic::PackRow::clean);
        let pack_new = pack
            .as_ref()
            .filter(|(off, h)| !cfg.content.pack_dirty && (*off != cfg.content.pack_off || *h != cfg.content.pack_hidden));
        if cfg.content.partner_quotes != q || cfg.content.partner_verses != v || pack_new.is_some() {
            slog!(
                "partner quotes: {}, verses: {}{}",
                q.len(),
                v.len(),
                if pack_new.is_some() { ", pack choice updated" } else { "" }
            );
            let pack_new = pack_new.cloned();
            if let Err(e) = self.ctx.update_config(|c| {
                c.content.partner_quotes = q;
                c.content.partner_verses = v;
                if let Some((off, h)) = pack_new
                    && !c.content.pack_dirty
                {
                    c.content.pack_off = off;
                    c.content.pack_hidden = h;
                }
            }) {
                slog!("couldn't store partner quotes: {e}");
            }
        }
        Ok(())
    }

    /// S15: tell the server the verse switch and the mode when they change,
    /// and send the weekly summary when it's due.
    fn push_settings(&mut self) {
        let Some(device) = self.creds.device_id else {
            return;
        };
        let cfg = self.ctx.config();
        let mut failed = false;
        if self.creds.verses_synced != Some(cfg.content.verses) {
            let r = self.token().and_then(|t| {
                self.client().patch(
                    &t,
                    "devices",
                    &format!("id=eq.{device}"),
                    &json!({ "verses_enabled": cfg.content.verses }),
                )
            });
            match r {
                Ok(()) => {
                    self.creds.verses_synced = Some(cfg.content.verses);
                    self.save();
                }
                Err(e) => {
                    slog!("couldn't send the verse setting: {e}");
                    failed = true;
                }
            }
        }
        let mode = serde_json::to_value(cfg.mode)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string));
        if mode.is_some() && self.creds.mode_synced != mode {
            let r = self.token().and_then(|t| {
                self.client()
                    .rpc::<Value>(&t, "device_set_mode", json!({ "p_mode": mode }))
            });
            match r {
                Ok(_) => {
                    self.creds.mode_synced = mode;
                    self.save();
                }
                Err(e) => {
                    slog!("couldn't send the mode: {e}");
                    failed = true;
                }
            }
        }
        if let Some((end, summary)) = self.ctx.summary_due() {
            if !cfg.reporting.weekly_summary || cfg.remote.partners.is_empty() {
                self.ctx.summary_sent(end);
            } else {
                let r = self.token().and_then(|t| {
                    self.client().rpc::<Value>(
                        &t,
                        "device_weekly_summary",
                        serde_json::to_value(&summary).unwrap_or(Value::Null),
                    )
                });
                match r {
                    Ok(_) => {
                        slog!("weekly summary sent");
                        self.ctx.summary_sent(end);
                    }
                    Err(e) => {
                        slog!("couldn't send the weekly summary: {e}");
                        failed = true;
                    }
                }
            }
        }
        self.next_push = Instant::now()
            + if failed {
                Duration::from_secs(30 * 60)
            } else {
                Duration::ZERO
            };
    }

    fn log_path(&self) -> std::path::PathBuf {
        self.ctx.data.join("events.jsonl")
    }

    fn upload_if_due(&mut self, force: bool) {
        let len = std::fs::metadata(self.log_path()).map_or(0, |m| m.len());
        let flush = self.ctx.cloud.flush_now.swap(false, Ordering::Relaxed);
        let due = self
            .last_upload
            .is_none_or(|t| t.elapsed() >= UPLOAD_EVERY);
        if len == self.log_len && !force && !flush {
            return;
        }
        if !(due || flush || force) {
            return;
        }
        if self.upload().is_ok() {
            self.log_len = len;
        }
        self.last_upload = Some(Instant::now());
    }

    fn upload(&mut self) -> Result<(), NetError> {
        let Some(device) = self.creds.device_id else {
            return Ok(());
        };
        let recs = logic::records_after(&self.log_path(), self.creds.event_cursor_ms);
        let Some(last) = recs.last().map(Record::at_ms) else {
            return Ok(());
        };
        let cfg = self.ctx.config();
        let rows = fold_blocks(
            recs.iter()
                .filter_map(|r| logic::to_event(r, &cfg, device))
                .collect(),
        );
        if !rows.is_empty() {
            let t = self.token()?;
            for chunk in rows.chunks(200) {
                let body = serde_json::to_value(chunk).unwrap_or(Value::Null);
                match self.client().insert(&t, "device_events", &body) {
                    Ok(()) => {}
                    // A row the server refuses would block every later
                    // upload: log it and move on.
                    Err(NetError::Status(s, m)) if (400..500).contains(&s) && s != 401 && s != 429 => {
                        slog!("events refused ({s}: {m}); skipped");
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        self.creds.event_cursor_ms = last;
        self.save();
        Ok(())
    }

    fn poll(&mut self) {
        let res = self.token().and_then(|t| {
            self.client()
                .rpc::<Pending>(&t, "device_pending_commands", json!({}))
                .map(|p| (t, p))
        });
        let live = self.rt.live();
        let heartbeat = Duration::from_secs(self.ctx.config().remote.heartbeat_secs.max(60) as u64);
        self.next_poll = Instant::now() + if live { heartbeat } else { POLL_FALLBACK };
        let (t, p) = match res {
            Ok(x) => x,
            Err(e) => {
                if self.checkin_fails == 0 {
                    slog!("command poll failed: {e}");
                }
                return;
            }
        };
        let Some(device) = self.creds.device_id else {
            return;
        };
        for c in &p.commands {
            let cfg = self.ctx.config();
            let last = cfg.remote.last_command_seq;
            // Remembered only for a correctly signed command (S14b).
            let nonce = c.nonce.map(|n| (n, c.expires_at_ms));
            let (status, result): (&'static str, String) = match self.decided.get(&c.id) {
                Some(d) => d.clone(),
                None => match decide(c, device, last, p.now_ms, &p.keys, &cfg.remote.used_nonces) {
                    Decision::AckAgain => ("applied", "already applied".into()),
                    Decision::Reject(why) => {
                        slog!("remote command {} ({}) rejected: {why}", c.seq, c.kind);
                        self.ctx.remote_rejected(c.seq, &c.kind, None);
                        ("rejected", why)
                    }
                    Decision::Apply(a) => match self.ctx.apply_remote(c.seq, &c.kind, nonce, a) {
                        Ok(()) => ("applied", "ok".into()),
                        Err(why) => ("rejected", why),
                    },
                },
            };
            self.decided.insert(c.id, (status, result.clone()));
            let ack = self.client().rpc::<Value>(
                &t,
                "ack_command",
                json!({ "p_id": c.id, "p_status": status, "p_result": result }),
            );
            match ack {
                Ok(_) => {
                    self.decided.remove(&c.id);
                }
                Err(e) => slog!("ack for command {} failed: {e}", c.seq),
            }
        }
        if self.decided.len() > 200 {
            self.decided.clear();
        }
    }

    fn realtime(&mut self) {
        let now = Instant::now();
        if self.rt.alive.load(Ordering::Relaxed) {
            if self.rt.joined.load(Ordering::Relaxed)
                && unix_ms() - self.rt.last_rx_ms.load(Ordering::Relaxed) > RT_STALE_MS
            {
                slog!("live updates went quiet; reconnecting");
                self.rt.close();
                return;
            }
            if now >= self.rt_next_hb {
                self.rt.send(&realtime::heartbeat(self.rt.next_ref()));
                self.rt_next_hb = now + Duration::from_secs(realtime::HEARTBEAT_SECS);
            }
            if self.rt.live() {
                self.rt_fails = 0;
            }
            return;
        }
        if now < self.rt_retry_at {
            return;
        }
        let (Some(device), Ok(token)) = (self.creds.device_id, self.token()) else {
            self.rt_retry_at = now + RT_RETRY_MIN;
            return;
        };
        let back = RT_RETRY_MIN
            .saturating_mul(1 << self.rt_fails.min(5))
            .min(RT_RETRY_MAX);
        self.rt_fails += 1;
        self.rt_retry_at = now + back;
        self.rt_next_hb = now + Duration::from_secs(realtime::HEARTBEAT_SECS);
        self.rt.alive.store(true, Ordering::Relaxed);
        let rt = self.rt.clone();
        let ctx = self.ctx.clone();
        let http = self.http.clone();
        let url = self.project.realtime_url();
        let spawned = std::thread::Builder::new()
            .name("realtime".into())
            .stack_size(256 * 1024)
            .spawn(move || realtime_reader(&rt, &ctx, &*http, &url, device, &token));
        if spawned.is_err() {
            self.rt.alive.store(false, Ordering::Relaxed);
        }
    }

    fn handle_ui(&mut self, req: UiToService) -> ServiceToUi {
        match req {
            UiToService::EnableRemote { device_name } => self.enable(&device_name),
            UiToService::DisableRemote => {
                self.ctx.record(&Record::RemoteOff { at_ms: unix_ms() });
                if self.online() && self.upload().is_err() {
                    slog!("couldn't tell partners online features were turned off");
                }
                self.rt.close();
                if let Err(e) = self.ctx.update_config(|c| c.remote.enabled = false) {
                    slog!("couldn't store settings: {e}");
                    return offline_err("Couldn't save the settings.");
                }
                slog!("online features turned off in the app");
                ServiceToUi::Remote(view(&self.ctx))
            }
            UiToService::CreatePairingCode => {
                if !self.online() {
                    return offline_err("Turn online features on first.");
                }
                let res = self.token().and_then(|t| {
                    self.client()
                        .rpc::<Value>(&t, "create_pairing_code", json!({}))
                });
                match res {
                    Ok(v) => {
                        let code = v
                            .get(0)
                            .and_then(|r| r.get("code"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        if code.is_empty() {
                            return offline_err("No pairing code came back.");
                        }
                        self.pairing_until = Some(Instant::now() + Duration::from_secs(600));
                        self.next_checkin = Instant::now() + PAIRING_CHECKIN;
                        ServiceToUi::PairingCode {
                            code,
                            expires_at_ms: unix_ms() + 600_000,
                        }
                    }
                    Err(e) => net_err(&e),
                }
            }
            UiToService::RemovePartner { partner_id } => {
                if !self.online() {
                    return offline_err("Turn online features on first.");
                }
                let res = self.token().and_then(|t| {
                    self.client().rpc::<Value>(
                        &t,
                        "device_remove_partner",
                        json!({ "p_partner": partner_id }),
                    )
                });
                match res {
                    Ok(_) => {
                        slog!("a partner was removed in the app");
                        self.checkin();
                        ServiceToUi::Remote(view(&self.ctx))
                    }
                    Err(e) => net_err(&e),
                }
            }
            UiToService::GetRemote => ServiceToUi::Remote(view(&self.ctx)),
            UiToService::RefreshContent => {
                // Works locked (S15b), so at most one real read per 15 s.
                let recent = self.last_refresh.is_some_and(|t| t.elapsed() < REFRESH_MIN);
                if self.online() && !recent {
                    self.last_refresh = Some(Instant::now());
                    if let Err(e) = self.sync_content() {
                        return net_err(&e);
                    }
                }
                ServiceToUi::Content(Box::new(self.ctx.config().content))
            }
            _ => offline_err("Not an online request."),
        }
    }

    /// Register (first time, or after the sign-in was lost) or just turn
    /// syncing back on.
    fn enable(&mut self, name: &str) -> ServiceToUi {
        let now_ms = unix_ms();
        if self.creds.device_id.is_some() && !self.creds.lost {
            self.creds.event_cursor_ms = self.creds.event_cursor_ms.max(now_ms);
            self.save();
            if let Err(e) = self.ctx.update_config(|c| c.remote.enabled = true) {
                slog!("couldn't store settings: {e}");
                return offline_err("Couldn't save the settings.");
            }
            slog!("online features turned on again");
            self.next_checkin = Instant::now();
            self.checkin();
            return ServiceToUi::Remote(view(&self.ctx));
        }
        let name: String = name.trim().chars().take(64).collect();
        let name = if name.is_empty() { "Windows PC".to_string() } else { name };
        let Some(seed) = random_seed() else {
            return offline_err("Couldn't make a device key.");
        };
        let key = DeviceKey::from_seed(&seed);
        let tokens = match self.client().sign_up_anonymously() {
            Ok(t) => t,
            Err(e) => return net_err(&e),
        };
        // Store the session before registering: its refresh token is the
        // only way back to this user.
        self.creds = Creds {
            user_id: Some(tokens.user.id),
            refresh_token: tokens.refresh_token.clone(),
            device_id: None,
            key_seed: b64_encode(&seed[..]),
            event_cursor_ms: now_ms,
            lost: false,
            verses_synced: None,
            // Registered with the mode in force.
            mode_synced: None,
        };
        self.save();
        self.session = Some((
            Zeroizing::new(tokens.access_token.clone()),
            Instant::now() + Duration::from_secs(tokens.expires_in.saturating_sub(300).max(60)),
        ));
        let cfg = self.ctx.config();
        let mode = serde_json::to_value(cfg.mode).unwrap_or(json!("self"));
        let res = self.token().and_then(|t| {
            self.client().rpc::<Uuid>(
                &t,
                "register_device",
                json!({
                    "p_name": name,
                    "p_platform": PLATFORM,
                    "p_mode": mode,
                    "p_public_key": key.public_b64(),
                    "p_app_version": blockit_core::VERSION,
                }),
            )
        });
        let id = match res {
            Ok(id) => id,
            Err(e) => return net_err(&e),
        };
        self.creds.device_id = Some(id);
        self.creds.mode_synced = mode.as_str().map(str::to_string);
        self.save();
        let user = tokens.user.id;
        let key_id = key.key_id();
        if let Err(e) = self.ctx.update_config(|c| {
            c.remote.enabled = true;
            c.remote.device_id = Some(id);
            c.remote.owner_user_id = Some(user);
            c.remote.device_key_id = Some(key_id);
            c.remote.last_command_seq = 0;
            c.remote.partners.clear();
        }) {
            slog!("couldn't store settings: {e}");
            return offline_err("Couldn't save the settings.");
        }
        slog!("registered online as a new device");
        self.set_problem(None);
        self.next_checkin = Instant::now();
        self.checkin();
        ServiceToUi::Remote(view(&self.ctx))
    }

    /// Last upload as the service stops (short timeouts: Windows gives a
    /// stopping service only seconds at shutdown).
    fn final_flush(&mut self) {
        if !self.online() {
            return;
        }
        if let Ok(h) = OsHttp::with_timeout(3000) {
            self.http = Arc::new(h);
        }
        match self.upload() {
            Ok(()) => slog!("events sent before stopping"),
            Err(e) => slog!("couldn't send events before stopping: {e}"),
        }
    }
}

fn realtime_reader(rt: &Rt, ctx: &Ctx, conn: &dyn WsConnect, url: &str, device: Uuid, token: &str) {
    let ws: Arc<dyn WebSocket> = match conn.connect(url) {
        Ok(w) => Arc::from(w),
        Err(e) => {
            slog!("live updates unavailable ({e}); checking every minute");
            rt.alive.store(false, Ordering::Relaxed);
            return;
        }
    };
    *lock(&rt.ws) = Some(ws.clone());
    rt.last_rx_ms.store(unix_ms(), Ordering::Relaxed);
    let join_ref = rt.next_ref();
    let _ = ws.send_text(&realtime::join(device, token, join_ref));
    let mut was_live = false;
    while let Ok(text) = ws.recv_text() {
        rt.last_rx_ms.store(unix_ms(), Ordering::Relaxed);
        match realtime::parse(&text) {
            Incoming::Reply { r, ok, why } if r == Some(join_ref) => {
                if !ok {
                    slog!("live updates refused ({why}); checking every minute");
                    break;
                }
                rt.joined.store(true, Ordering::Relaxed);
                ctx.cloud.live.store(true, Ordering::Relaxed);
            }
            Incoming::System { ok, why } => {
                if ok && !was_live {
                    was_live = true;
                    slog!("live updates on");
                } else if !ok {
                    slog!("live updates: {why}");
                }
            }
            Incoming::Change { content } => {
                if content {
                    rt.content_change.store(true, Ordering::Relaxed);
                } else {
                    rt.change.store(true, Ordering::Relaxed);
                }
                ctx.cloud_wake.set();
            }
            Incoming::Closed(_) => break,
            Incoming::Reply { .. } | Incoming::Other => {}
        }
    }
    ws.close();
    *lock(&rt.ws) = None;
    rt.joined.store(false, Ordering::Relaxed);
    rt.alive.store(false, Ordering::Relaxed);
    ctx.cloud.live.store(false, Ordering::Relaxed);
    if was_live {
        slog!("live updates off; checking every minute");
    }
    ctx.cloud_wake.set();
}

/// For dev checks of the stored key (never logs the seed).
#[allow(dead_code)]
pub fn device_key(c: &Creds) -> Option<DeviceKey> {
    let seed = Zeroizing::new(<[u8; 32]>::try_from(b64_decode(&c.key_seed)?).ok()?);
    Some(DeviceKey::from_seed(&seed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(session: u32, id: u64) -> Asked {
        Asked { session, id, app: "chrome.exe".into(), domain: Some("tube.example".into()) }
    }

    #[test]
    fn answers_reach_only_waiting_cards_s25() {
        let s = Shared::new();
        let (a, b, c) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        {
            let mut m = lock(&s.asked);
            m.insert(a, asked(1, 10));
            m.insert(b, asked(1, 11));
            m.insert(c, asked(2, 20));
        }
        s.withdraw_due.store(false, Ordering::Relaxed);
        s.set_open(1, Some(vec![10, 11]));
        s.set_open(2, Some(vec![20]));
        assert!(s.withdraw_due.load(Ordering::Relaxed));
        assert_eq!(s.still_waiting(), vec![a, b, c]);
        // Card 11 left its page; agent 2 went.
        s.set_open(1, Some(vec![10]));
        s.set_open(2, None);
        assert_eq!(s.take_asked(&b), None, "its card went");
        assert_eq!(s.take_asked(&c), None, "its agent went");
        assert_eq!(s.still_waiting(), vec![a]);
        assert_eq!(s.take_asked(&a), Some(asked(1, 10)));
        assert_eq!(s.take_asked(&a), None, "answered once");
        assert!(s.still_waiting().is_empty());
    }
}
