//! Messages on the service's named pipe (S8), and their framing. The
//! Windows transport (overlapped pipe, ACL, peer checks) is in
//! [`crate::pipe`].
//!
//! Two peers talk to the service:
//! - the **agent** (one per user session): [`AgentToService`] / [`ServiceToAgent`]
//! - the **settings UI**: [`UiToService`] / [`ServiceToUi`]
//!
//! Frames are a little-endian `u32` byte length followed by that many bytes of
//! JSON. Each side opens with a hello carrying [`PROTOCOL_VERSION`]; the service
//! drops peers on a mismatch. Peer identity is checked by the pipe ACL and the
//! client's process/session id, not by anything inside these messages.

use crate::config::{Config, Strictness};
use crate::event::{BlockEvent, Category};
use crate::quotes::CardQuote;
use crate::stats::{DayCounts, RecallCounts};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::io::{self, Read, Write};
use thiserror::Error;

/// 2 (S8): recall samples/import and service-gap reports.
/// 3 (S9): settings UI (unlock state in [`Status`], more error codes).
/// 4 (S11): uninstall approval ([`UiToService::ApproveUninstall`]).
/// 5 (S13): online features (registration, pairing code, partners).
/// 6 (S15): stats, quotes, "I'm struggling", the verse switch, first-run
/// setup before a password exists.
/// 7 (S16d): dev mode (dev frames, `SetDevMode`, `GetDev`, `ClearDev`) and
/// "Help improve block it." samples; the Storage page (`GetStorage`,
/// `ClearStore`, `ListDevFrames`, `DeleteDevFrame`).
/// 8 (S17c): "This is wrong" rework: request ids in
/// [`AgentToService::UnblockRequest`] / [`ServiceToAgent::TemporaryAllow`],
/// [`ServiceToAgent::AskState`] and [`ServiceToAgent::WrongUsed`].
/// 9 (S25): [`AgentToService::AsksOpen`] (a request whose card went is
/// withdrawn from the partner's phone).
pub const PROTOCOL_VERSION: u32 = 9;

/// The service's pipe.
pub const PIPE_NAME: &str = r"\\.\pipe\blockit";
/// Windows service name (SCM).
pub const SERVICE_NAME: &str = "blockit";

/// Agent exit code meaning "start me again now" (a config change needs a
/// fresh process, e.g. pixel scanning switched on). The service restarts it
/// at once and doesn't count it as a crash.
pub const AGENT_EXIT_RESTART: u32 = 3;
/// Agent exit code after the service sent [`ServiceToAgent::Shutdown`].
pub const AGENT_EXIT_SHUTDOWN: u32 = 0;

/// Agent sends a heartbeat this often; the service answers with a ping.
pub const HEARTBEAT_SECS: u64 = 10;
/// Either side treats the other as hung after this long without a message.
pub const PEER_TIMEOUT_SECS: u64 = 45;

/// Longest pause the settings app can ask for.
pub const MAX_PAUSE_MINUTES: u32 = 60;
/// The service locks an unlocked UI connection after this long without a
/// request (the app also locks itself after this much idle time).
pub const UI_IDLE_LOCK_SECS: u64 = 300;

/// An uninstall approval (S11) lasts this long: the MSI's uninstall (or an
/// update) must start within it.
pub const UNINSTALL_APPROVAL_SECS: u64 = 600;
/// Where the MSI records itself (`HKLM`): `InstallDir`, `ProductCode`.
pub const INSTALL_REG_KEY: &str = r"SOFTWARE\blockit";

/// Largest frame we accept. Config + events are a few KB; this stops a bad
/// peer making us allocate gigabytes.
pub const MAX_FRAME_LEN: u32 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentToService {
    Hello {
        protocol: u32,
        agent_version: String,
        /// Windows session id the agent runs in.
        session_id: u32,
    },
    /// Liveness for the mutual watchdog.
    Heartbeat {
        uptime_ms: u64,
    },
    Blocked(BlockEvent),
    /// S17c: "This is wrong" finished its wait and the partner (Parent
    /// mode, or "Ask me") decides. `id` is the agent's own number for it;
    /// the answer comes back as [`ServiceToAgent::AskState`] /
    /// [`ServiceToAgent::TemporaryAllow`] with the same id.
    UnblockRequest {
        id: u64,
        app: String,
        domain: Option<String>,
        /// What the card was about; never screen text.
        category: Category,
    },
    /// S25: the unblock requests whose cards are still waiting (sent when
    /// the set changes). Any other request of this agent is withdrawn from
    /// the partner's phone: its card was let off, closed or left its page.
    AsksOpen {
        ids: Vec<u64>,
    },
    /// "This is wrong" was used (after the wait): counts against the
    /// daily limit. Answered with [`ServiceToAgent::WrongUsed`].
    FalseBlockReport {
        app: String,
        domain: Option<String>,
    },
    /// Agent's own resource use (logged by the service to watch the
    /// budget). CPU in parts per million of the whole machine (all cores),
    /// so 0.03% is 300; permille rounded our real numbers to 0.
    Usage {
        cpu_ppm: u32,
        rss_kib: u32,
    },
    /// One finished in-use recall probe (see [`RecallCounts`]). The service
    /// owns the counts.
    RecallSample {
        strictness: Strictness,
        /// Pixels flagged the domain-blocked window as positive.
        hit: bool,
        /// ... or at least weak.
        weak: bool,
    },
    /// Counts the agent kept itself before S8 (`%LOCALAPPDATA%`), sent once
    /// and then deleted.
    RecallImport(RecallCounts),
    /// The agent couldn't reach the service from `from_ms` to `to_ms` (Unix
    /// ms): the service was stopped, killed or hung. A tamper signal.
    ServiceGap {
        from_ms: i64,
        to_ms: i64,
    },
    /// S16d dev mode: one chunk of a frame the user marked "This is wrong"
    /// ([`crate::dev`] plain form, base64). Saved only while dev mode is on.
    DevFrame {
        id: u64,
        part: u32,
        parts: u32,
        data: String,
    },
    /// S16d "Help improve block it.": numbers only. Sent on only while
    /// sharing is on.
    Improve(crate::dev::ImproveSample),
    /// S24, macOS: whether this user has allowed the agent Screen Recording
    /// and Accessibility (sent on connect and when either changes), so the
    /// app's setup can say what's left.
    Permissions(Permissions),
}

/// S24, macOS: the agent's two permissions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Permissions {
    pub screen: bool,
    pub accessibility: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServiceToAgent {
    Welcome {
        protocol: u32,
        service_version: String,
    },
    /// Full config without secrets (see [`Config::without_secrets`]).
    Config(Box<Config>),
    /// Filtering paused (by password or partner) until this Unix ms time.
    Pause {
        until_ms: i64,
    },
    Resume,
    /// Partner approved unblock request `id`: let that page off (until it
    /// changes, at most until `until_ms`).
    TemporaryAllow {
        id: u64,
        app: String,
        domain: Option<String>,
        until_ms: i64,
    },
    /// S17c: where unblock request `id` stands.
    AskState {
        id: u64,
        state: AskState,
    },
    /// S17c: "This is wrong" uses on local day `day` (days since
    /// 1970-01-01), sent on connect and after each use. The agent counts
    /// a new day from 0 itself.
    WrongUsed {
        day: i32,
        used: u32,
    },
    Ping,
    /// Exit cleanly (service stopping or agent being replaced).
    Shutdown,
}

/// S17c: an unblock request's state, as the card shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskState {
    /// On the partner's phone.
    Sent,
    /// The partner said no.
    Denied,
    /// Couldn't send (offline, no partner, online features off).
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiToService {
    Hello {
        protocol: u32,
        ui_version: String,
    },
    GetStatus,
    /// Unlock settings for this UI connection.
    Unlock {
        password: String,
    },
    /// First-run: set the password (only allowed when none is set). The
    /// connection is unlocked afterwards.
    SetupPassword {
        password: String,
    },
    ChangePassword {
        old: String,
        new: String,
    },
    /// Requires an unlocked connection. Answered with a config without
    /// secrets.
    GetConfig,
    /// Requires an unlocked connection. The service keeps its own
    /// `security` and `remote` sections (the UI can't change pairing or the
    /// hash this way).
    SetConfig(Box<Config>),
    /// Requires an unlocked connection; at most [`MAX_PAUSE_MINUTES`].
    Pause {
        minutes: u32,
    },
    Resume,
    Lock,
    /// Allow the MSI to uninstall (or update) block it. for
    /// [`UNINSTALL_APPROVAL_SECS`]. Needs the password typed again, or a
    /// partner's one-time token (works while locked: the forgot-password
    /// path).
    ApproveUninstall {
        proof: UninstallProof,
    },
    /// Works while locked: ask the partners to allow the update to `version`
    /// (their signed `approve_update` answers it; [`Status::update_ask`]
    /// shows where it stands).
    RequestUpdate {
        version: String,
    },
    /// S13: online status (works while locked; nothing secret in it).
    GetRemote,
    /// S13, unlocked: register this device online (anonymous sign-in, a
    /// new device key) or turn online features back on.
    EnableRemote {
        device_name: String,
    },
    /// S13, unlocked: stop syncing (partners are told first).
    DisableRemote,
    /// S13, unlocked: a pairing code for a partner (10 min, single use).
    CreatePairingCode,
    /// S13, unlocked: drop a partner (audited; the partner is told).
    RemovePartner {
        partner_id: uuid::Uuid,
    },
    /// S15 (works while locked): streak, counts, recall.
    GetStats,
    /// S15 (works while locked): "I'm struggling" was pressed (`from_card`:
    /// on a block card). Counted, told to partners when the owner allows it,
    /// answered with a quote.
    Struggling {
        #[serde(default)]
        from_card: bool,
    },
    /// S15 (works while locked): another quote for the support screen.
    NextQuote,
    /// S15 (works while locked): Bible verses on or off. A setup choice the
    /// owner wanted outside the password.
    SetVerses {
        on: bool,
    },
    /// S15 (works while locked): the content a partner synced, now (the
    /// Quotes page asks when it opens). Answered with the config's content.
    GetContent,
    /// S15 (S15b: works while locked, rate limited): fetch partner quotes,
    /// verse picks and the pack choice from the server now.
    RefreshContent,
    /// S15b (works while locked): the built-in quote pack choice (off, or
    /// these quotes hidden, by `quotes::key`). The person's own preference,
    /// like the verse switch; synced to the person on the server.
    SetPack {
        off: bool,
        #[serde(default)]
        hidden: Vec<String>,
    },
    /// S16d: developer mode on or off. Needs the password typed again
    /// (throttled like unlocking), even on an unlocked connection.
    SetDevMode {
        password: String,
        on: bool,
    },
    /// S16d, unlocked: dev mode state and the saved frames' count and size.
    GetDev,
    /// S16d, unlocked: delete every saved dev frame.
    ClearDev,
    /// S16d Storage page, unlocked: the service's stores with sizes (worked
    /// out now, never in the background).
    GetStorage,
    /// S16d, unlocked: delete one store (not the needed ones). Answered with
    /// [`ServiceToUi::Storage`].
    ClearStore { store: crate::storage::StoreId },
    /// S16d, unlocked: a page of dev frames (newest first) with small
    /// thumbnails.
    ListDevFrames { offset: u32 },
    /// S16d, unlocked: delete one dev frame (by its file name). Answered
    /// with the page at `offset`.
    DeleteDevFrame { name: String, offset: u32 },
}

/// S16d: what the Developer mode page shows.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DevView {
    pub enabled: bool,
    pub frames: u32,
    pub bytes: u64,
    pub cap_bytes: u64,
}

/// S16d: one saved dev frame on the Storage page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DevFrameInfo {
    /// File name (what [`UiToService::DeleteDevFrame`] takes).
    pub name: String,
    pub bytes: u64,
    pub at_ms: i64,
    pub app: String,
    pub source: crate::event::Source,
    pub score: Option<f32>,
    pub strictness: crate::config::Strictness,
    /// Highest classifier explicit score in the fresh scan.
    pub top: Option<f32>,
    /// `data:image/png;base64,…`, `None` for a numbers-only frame.
    pub thumb: Option<String>,
}

/// S16d: a page of dev frames.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DevFramesView {
    pub total: u32,
    pub offset: u32,
    pub frames: Vec<DevFrameInfo>,
}

/// Online state for the settings app (S13).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RemoteView {
    pub enabled: bool,
    pub registered: bool,
    /// Last successful check-in (Unix ms).
    pub last_checkin_ms: Option<i64>,
    /// Commands arrive live (Realtime) rather than by the 60 s poll.
    pub live: bool,
    pub partners: Vec<crate::config::Partner>,
    /// Plain-language problem, e.g. offline or sign-in lost.
    pub problem: Option<String>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "with", rename_all = "snake_case")]
pub enum UninstallProof {
    Password { password: String },
    Token { token: String },
}

impl std::fmt::Debug for UninstallProof {
    // Never print the secret.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Password { .. } => f.write_str("Password(..)"),
            Self::Token { .. } => f.write_str("Token(..)"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServiceToUi {
    Welcome {
        protocol: u32,
        service_version: String,
    },
    Status(Status),
    Unlocked,
    Config(Box<Config>),
    Ok,
    /// The MSI may uninstall or update until then.
    UninstallApproved {
        until_ms: i64,
    },
    Remote(RemoteView),
    PairingCode {
        code: String,
        expires_at_ms: i64,
    },
    /// S15.
    Stats(Box<StatsView>),
    /// S15: `None` only if there is nothing at all to show.
    Quote {
        quote: Option<CardQuote>,
    },
    /// S15: the content section (own + synced quotes and verses).
    Content(Box<crate::config::Content>),
    /// S16d.
    Dev(DevView),
    /// S16d Storage page.
    Storage { items: Vec<crate::storage::StoreItem> },
    DevFrames(DevFramesView),
    Error {
        code: UiErrorCode,
        message: String,
    },
}

/// S15: what the Stats page shows. Counts only.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StatsView {
    /// Whole days since the last block of an adult site or explicit text.
    pub streak_days: u32,
    pub best_days: u32,
    /// Counting since (local day number, days since 1970).
    pub since_day: Option<i32>,
    pub today_day: i32,
    pub today: DayCounts,
    pub week: DayCounts,
    pub month: DayCounts,
    /// The last 14 days, oldest first: (local day, counts).
    pub days: Vec<(i32, DayCounts)>,
    /// In-use pixel recall (S6).
    pub recall: RecallCounts,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub protecting: bool,
    pub paused_until_ms: Option<i64>,
    pub effective_strictness: Strictness,
    pub password_set: bool,
    /// This UI connection is unlocked.
    pub unlocked: bool,
    pub paired: bool,
    pub agents_connected: u32,
    /// S17c: Parent mode, Pause only from the parent's phone.
    #[serde(default)]
    pub pause_phone_only: bool,
    /// S24, macOS: the agent's permissions for the user at the screen
    /// (`None` on Windows or before the agent said).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<Permissions>,
    /// The update a partner was asked to allow, or allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_ask: Option<UpdateAsk>,
}

/// "Ask to update": the version, when it was asked, and until when the
/// installer may run once a partner allowed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateAsk {
    pub version: String,
    pub asked_ms: i64,
    pub approved_until_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiErrorCode {
    Locked,
    WrongPassword,
    /// `SetupPassword` when a password exists already.
    PasswordAlreadySet,
    /// Shorter than [`crate::crypto::MIN_PASSWORD_LEN`].
    WeakPassword,
    /// Too many wrong passwords; try again later.
    RateLimited,
    InvalidConfig,
    /// A remote partner controls this setting.
    ManagedRemotely,
    ProtocolMismatch,
    /// Uninstall token wrong, used or expired.
    BadToken,
    /// S13: the backend couldn't be reached or refused.
    Offline,
    Internal,
}

impl Config {
    /// Copy suitable for the agent/UI: the password hash never leaves the service.
    pub fn without_secrets(&self) -> Config {
        let mut c = self.clone();
        c.security.password_hash = None;
        c.remote.pending_pairing = None;
        c.remote.uninstall_token = None;
        c
    }
}

#[derive(Debug, Error)]
pub enum FrameError {
    #[error("pipe I/O: {0}")]
    Io(#[from] io::Error),
    #[error("frame of {0} bytes exceeds limit")]
    TooLarge(usize),
    #[error("bad message JSON: {0}")]
    Json(#[from] serde_json::Error),
}

/// Serialise `msg` and write it as one frame.
pub fn write_frame<W: Write, T: Serialize>(w: &mut W, msg: &T) -> Result<(), FrameError> {
    let body = serde_json::to_vec(msg)?;
    let len = u32::try_from(body.len())
        .ok()
        .filter(|l| *l <= MAX_FRAME_LEN)
        .ok_or(FrameError::TooLarge(body.len()))?;
    w.write_all(&len.to_le_bytes())?;
    w.write_all(&body)?;
    w.flush()?;
    Ok(())
}

/// Read one frame and deserialise it.
pub fn read_frame<R: Read, T: DeserializeOwned>(r: &mut R) -> Result<T, FrameError> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len);
    if len > MAX_FRAME_LEN {
        return Err(FrameError::TooLarge(len as usize));
    }
    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body)?;
    Ok(serde_json::from_slice(&body)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Action, Category, Source};
    use std::io::Cursor;

    #[test]
    fn frames_round_trip() {
        let msgs = vec![
            AgentToService::Hello {
                protocol: PROTOCOL_VERSION,
                agent_version: "0.1.0".into(),
                session_id: 1,
            },
            AgentToService::Blocked(BlockEvent {
                at_ms: 1_700_000_000_000,
                category: Category::ExplicitImage,
                source: Source::Classifier,
                action: Action::Blur,
                app: "chrome.exe".into(),
                domain: None,
            }),
            AgentToService::Usage {
                cpu_ppm: 400,
                rss_kib: 30_000,
            },
        ];
        let mut buf = Vec::new();
        for m in &msgs {
            write_frame(&mut buf, m).unwrap();
        }
        let mut r = Cursor::new(buf);
        for m in &msgs {
            let got: AgentToService = read_frame(&mut r).unwrap();
            assert_eq!(&got, m);
        }
        assert!(matches!(
            read_frame::<_, AgentToService>(&mut r),
            Err(FrameError::Io(_))
        ));
    }

    #[test]
    fn tagged_json_shape() {
        let j = serde_json::to_string(&ServiceToAgent::Pause { until_ms: 5 }).unwrap();
        assert_eq!(j, r#"{"type":"pause","until_ms":5}"#);
        let j = serde_json::to_string(&UiToService::GetStatus).unwrap();
        assert_eq!(j, r#"{"type":"get_status"}"#);
    }

    #[test]
    fn oversized_frame_rejected() {
        let mut buf = (MAX_FRAME_LEN + 1).to_le_bytes().to_vec();
        buf.extend_from_slice(b"{}");
        let e = read_frame::<_, ServiceToUi>(&mut Cursor::new(buf)).unwrap_err();
        assert!(matches!(e, FrameError::TooLarge(_)));
    }

    #[test]
    fn config_sent_to_peers_has_no_secrets() {
        let mut c = Config::default();
        c.security.password_hash = Some("$argon2id$x".into());
        let msg = ServiceToAgent::Config(Box::new(c.without_secrets()));
        assert!(!serde_json::to_string(&msg).unwrap().contains("argon2id"));
    }
}
