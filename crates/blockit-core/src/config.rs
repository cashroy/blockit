//! Configuration schema.
//!
//! The service owns the config and stores it DPAPI-sealed (S9); everything else
//! receives copies over IPC (the settings app edits it through the service). The format is JSON via serde. Every struct uses
//! `#[serde(default)]` so older files load after fields are added; bump
//! [`CONFIG_VERSION`] only for changes that need a migration.

use serde::{Deserialize, Serialize};
use std::fmt;
use thiserror::Error;
use uuid::Uuid;

/// Current schema version. Files with a newer version are rejected (never
/// silently downgraded, which could drop protections).
pub const CONFIG_VERSION: u32 = 1;

/// Heartbeat interval used by tamper detection (ARCHITECTURE: every 5 min).
pub const DEFAULT_HEARTBEAT_SECS: u32 = 300;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub version: u32,
    pub mode: Mode,
    /// Base strictness. Schedules can only raise it, never lower it.
    pub strictness: Strictness,
    pub schedules: Vec<Schedule>,
    pub allowlist: Allowlist,
    pub performance: Performance,
    pub protection: Protection,
    pub reporting: Reporting,
    pub security: Security,
    pub remote: RemotePairing,
    /// S15: quotes and Bible verses for the block card and the "I'm
    /// struggling" screen.
    pub content: Content,
    /// S16d: developer mode (saves frames the user marks as wrong, on this
    /// PC only). Changed only through `SetDevMode` with the password.
    pub dev: DevMode,
    /// S16d: opt-in "Help improve block it." (numbers only).
    pub improve: Improve,
    /// S17c: how "This is wrong" on a block card works.
    pub wrong: WrongPolicy,
}

/// S17c: "This is wrong" can't be a way out of a real block. Every use
/// waits on the card first, counts against a daily limit, and lets off only
/// that page or image. With a partner it is reported (`ask` = false, "Tell
/// me") or asked for (`ask` = true, "Ask me"); Parent mode always asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WrongPolicy {
    /// Seconds the card waits ("Take a breath") before it acts.
    pub wait_secs: u32,
    /// Uses per local day.
    pub daily_limit: u32,
    /// Self mode with a partner: ask them instead of telling them.
    pub ask: bool,
}

pub const WRONG_WAIT_MIN: u32 = 5;
pub const WRONG_WAIT_MAX: u32 = 120;
pub const WRONG_LIMIT_MAX: u32 = 10;

impl Default for WrongPolicy {
    fn default() -> Self {
        Self {
            wait_secs: 20,
            daily_limit: 3,
            ask: false,
        }
    }
}

impl Config {
    /// S17c: "This is wrong" asks the partner (Parent mode, or "Ask me"
    /// with a partner) instead of letting the card go.
    pub fn wrong_asks_partner(&self) -> bool {
        self.mode == Mode::Parent
            || (self.wrong.ask && self.remote.enabled && !self.remote.partners.is_empty())
    }
}

impl WrongPolicy {
    /// Clamped to the allowed range (a hand-edited file can't make it
    /// a free pass).
    pub fn clamped(self) -> Self {
        Self {
            wait_secs: self.wait_secs.clamp(WRONG_WAIT_MIN, WRONG_WAIT_MAX),
            daily_limit: self.daily_limit.min(WRONG_LIMIT_MAX),
            ask: self.ask,
        }
    }
}

/// S16d developer mode. Off by default; needs the settings password to
/// change. When on, "This is wrong" saves that frame (encrypted, admin-only,
/// capped) for `tools/eval`. Never frames of blocks nobody marked as wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DevMode {
    pub enabled: bool,
}

/// S16d "Help improve block it.": scores, which check fired, app name,
/// strictness and the "this was wrong" flag. Never screenshots or text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Improve {
    pub share: bool,
    /// Random id sent with samples (rate limiting only); new each time
    /// sharing is turned on, dropped when it is turned off.
    pub install_id: Option<Uuid>,
}

impl Default for Config {
    fn default() -> Self {
        Self::default_for(Mode::default())
    }
}

impl Config {
    /// Defaults for a fresh install in the given mode. Parent mode starts at
    /// Strict with incognito lockdown on (ARCHITECTURE "Who it's for").
    pub fn default_for(mode: Mode) -> Self {
        let parent = mode == Mode::Parent;
        Self {
            version: CONFIG_VERSION,
            mode,
            strictness: if parent {
                Strictness::Strict
            } else {
                Strictness::Standard
            },
            schedules: Vec::new(),
            allowlist: Allowlist::default(),
            performance: Performance::default(),
            protection: Protection {
                block_incognito: parent,
                phone_pause_only: parent,
                ..Protection::default()
            },
            reporting: Reporting::default(),
            security: Security::default(),
            remote: RemotePairing::default(),
            content: Content::default(),
            dev: DevMode::default(),
            improve: Improve::default(),
            wrong: WrongPolicy::default(),
        }
    }

    /// Strictness in force at a given local weekday + minute of day: the
    /// highest of the base level and every active schedule.
    pub fn effective_strictness(&self, day: Weekday, minute: u16) -> Strictness {
        self.schedules
            .iter()
            .filter(|s| s.is_active(day, minute))
            .map(|s| s.strictness)
            .fold(self.strictness, Ord::max)
    }

    /// Parse and validate a config file.
    pub fn from_json(s: &str) -> Result<Self, ConfigError> {
        let mut cfg: Self = serde_json::from_str(s)?;
        cfg.normalize();
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn to_json(&self) -> Result<String, ConfigError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Lower-case and trim allowlist entries, drop empties and duplicates.
    pub fn normalize(&mut self) {
        fn clean(list: &mut Vec<String>) {
            for e in list.iter_mut() {
                *e = e.trim().trim_end_matches('.').to_ascii_lowercase();
            }
            list.retain(|e| !e.is_empty());
            list.sort();
            list.dedup();
        }
        clean(&mut self.allowlist.apps);
        clean(&mut self.allowlist.domains);
        for q in &mut self.content.own_quotes {
            q.text = q.text.trim().to_string();
            q.author = q.author.trim().to_string();
        }
        self.content.own_quotes.retain(|q| !q.text.is_empty());
        let mut seen = std::collections::HashSet::new();
        self.content.own_verses.retain(|v| seen.insert(v.key()));
        self.wrong = self.wrong.clamped();
        if self.mode != Mode::Parent {
            self.protection.phone_pause_only = false;
        }
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.version == 0 || self.version > CONFIG_VERSION {
            return Err(ConfigError::UnsupportedVersion(self.version));
        }
        for (i, s) in self.schedules.iter().enumerate() {
            if s.days.is_empty() {
                return Err(ConfigError::Invalid(format!("schedule {i} has no days")));
            }
        }
        if let Some(h) = &self.security.password_hash
            && !h.starts_with("$argon2id$")
        {
            return Err(ConfigError::Invalid("password hash is not Argon2id".into()));
        }
        self.content.validate()?;
        if self.remote.heartbeat_secs < 60 {
            return Err(ConfigError::Invalid(
                "heartbeat must be at least 60 s".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("config JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported config version {0} (this build supports up to {CONFIG_VERSION})")]
    UnsupportedVersion(u32),
    #[error("invalid config: {0}")]
    Invalid(String),
}

/// Who the device is protecting, chosen at setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// "I'm protecting myself", optional accountability partner.
    #[default]
    #[serde(rename = "self")]
    SelfMode,
    /// A parent protects a child's device; the child holds no password.
    Parent,
}

/// Detection strictness. Ordered: `Relaxed < Standard < Strict`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Strictness {
    /// Leans toward precision: fewer false blocks.
    Relaxed,
    #[default]
    Standard,
    /// Leans toward recall; also blocks suggestive content.
    Strict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Weekday {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

impl Weekday {
    pub const ALL: [Weekday; 7] = [
        Weekday::Mon,
        Weekday::Tue,
        Weekday::Wed,
        Weekday::Thu,
        Weekday::Fri,
        Weekday::Sat,
        Weekday::Sun,
    ];

    pub fn prev(self) -> Self {
        let i = Self::ALL.iter().position(|d| *d == self).unwrap_or(0);
        Self::ALL[(i + 6) % 7]
    }
}

/// Minute of the day (0..1440), serialised as `"HH:MM"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct TimeOfDay(u16);

impl TimeOfDay {
    pub const MIDNIGHT: TimeOfDay = TimeOfDay(0);

    pub fn new(hour: u8, minute: u8) -> Option<Self> {
        (hour < 24 && minute < 60).then(|| Self(hour as u16 * 60 + minute as u16))
    }

    pub fn minutes(self) -> u16 {
        self.0
    }
}

impl fmt::Display for TimeOfDay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}:{:02}", self.0 / 60, self.0 % 60)
    }
}

impl TryFrom<String> for TimeOfDay {
    type Error = String;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        let bad = || format!("invalid time {s:?}, expected HH:MM");
        let (h, m) = s.split_once(':').ok_or_else(bad)?;
        let h: u8 = h.parse().map_err(|_| bad())?;
        let m: u8 = m.parse().map_err(|_| bad())?;
        TimeOfDay::new(h, m).ok_or_else(bad)
    }
}

impl From<TimeOfDay> for String {
    fn from(t: TimeOfDay) -> Self {
        t.to_string()
    }
}

/// A recurring window with a (higher) strictness, e.g. "Strict 22:00–06:00".
///
/// If `end <= start` the window runs overnight into the next day; `days`
/// names the day the window *starts*. `start == end` means all day.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Schedule {
    #[serde(default)]
    pub name: String,
    pub days: Vec<Weekday>,
    pub start: TimeOfDay,
    pub end: TimeOfDay,
    pub strictness: Strictness,
}

impl Schedule {
    pub fn is_active(&self, day: Weekday, minute: u16) -> bool {
        let (s, e) = (self.start.minutes(), self.end.minutes());
        if s == e {
            return self.days.contains(&day);
        }
        if s < e {
            self.days.contains(&day) && (s..e).contains(&minute)
        } else {
            (self.days.contains(&day) && minute >= s)
                || (self.days.contains(&day.prev()) && minute < e)
        }
    }
}

/// Things that are never blocked by pixel/text checks (e.g. art or medical
/// apps). Domain allowlisting never overrides the adult-domain blocklist.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Allowlist {
    /// Executable names, case-insensitive, e.g. `blender.exe`.
    pub apps: Vec<String>,
    /// Domains; a subdomain matches its parent (`a.example.com` ⊂ `example.com`).
    pub domains: Vec<String>,
}

impl Allowlist {
    pub fn allows_app(&self, exe: &str) -> bool {
        self.apps.iter().any(|a| a.eq_ignore_ascii_case(exe))
    }

    pub fn allows_domain(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.domains.iter().any(|d| {
            host == *d
                || (host.len() > d.len()
                    && host.ends_with(d.as_str())
                    && host.as_bytes()[host.len() - d.len() - 1] == b'.')
        })
    }
}

/// Off / Auto / On switch used by game and battery modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Toggle {
    Off,
    #[default]
    Auto,
    On,
}

/// Scan-budget modes. Text/URL checks always run; these slow the pixel path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Performance {
    /// `Auto` = on while a *recognised* game is fullscreen in front (Game
    /// Bar's known games, Steam/Epic/Xbox/GOG library folders, or
    /// [`Self::games`]). `On` = also any other fullscreen app that isn't a
    /// browser or video/photo app. `Off` = never. Game mode releases screen
    /// capture and checks the game's pixels only every several seconds.
    pub game_mode: Toggle,
    /// Apps the user marked as games (exe names, e.g. `eldenring.exe`).
    pub games: Vec<String>,
    /// `Auto` = on while running on battery.
    pub battery_mode: Toggle,
    /// Block card visible to screen capture: `Auto` = while a streaming or
    /// recording app (OBS, Streamlabs, Game Bar recording...) runs, so a
    /// stream shows the card, not what it covers. While visible, pixels
    /// can't see under the card, so a pixel or OCR block clears when the
    /// window's title/URL changes or it is closed/hidden.
    pub card_in_capture: Toggle,
    /// Allow GPU inference via DirectML (off = CPU only).
    pub use_gpu: bool,
    /// Screen (pixel) scanning with the image models. On by default; this is
    /// the kill-switch. Text/URL checks run either way.
    pub pixel_scan: bool,
    /// Read text in screen regions (Windows OCR) outside browsers.
    pub ocr: bool,
    /// S17c: blur single explicit words on pages that aren't blocked
    /// (needs pixel scanning). The switch for S16b's word blur.
    pub word_blur: bool,
}

impl Default for Performance {
    fn default() -> Self {
        Self {
            game_mode: Toggle::default(),
            games: Vec::new(),
            battery_mode: Toggle::default(),
            card_in_capture: Toggle::default(),
            use_gpu: false,
            pixel_scan: true,
            ocr: true,
            word_blur: true,
        }
    }
}

/// System-level protections the service enforces (S10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Protection {
    pub safe_search: bool,
    /// Leave YouTube out of SafeSearch (its Restricted Mode hides live
    /// streams and chat, your own included). Off by default; changed with
    /// the password or by a partner's signed `set_allow_youtube`.
    pub allow_youtube: bool,
    pub family_dns: bool,
    /// Turn off DNS-over-HTTPS in browsers so DNS filtering holds.
    pub disable_browser_doh: bool,
    pub block_incognito: bool,
    /// Close the browser tab instead of only covering it.
    pub close_tab: bool,
    /// S17c (Parent mode): Pause is hidden on this PC and only the
    /// parent's phone can pause. On by default in Parent mode.
    pub phone_pause_only: bool,
}

impl Default for Protection {
    fn default() -> Self {
        Self {
            safe_search: true,
            allow_youtube: false,
            family_dns: false,
            disable_browser_doh: true,
            block_incognito: false,
            close_tab: false,
            phone_pause_only: false,
        }
    }
}

/// What is reported to partners. Never screenshots or screen text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reporting {
    pub send_block_counts: bool,
    pub include_domains: bool,
    pub weekly_summary: bool,
}

impl Default for Reporting {
    fn default() -> Self {
        Self {
            send_block_counts: true,
            include_domains: false,
            weekly_summary: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Security {
    /// Argon2id PHC string (`$argon2id$v=19$...`). `None` = not set up yet.
    pub password_hash: Option<String>,
}

/// Link between this device and Supabase accounts (S12+). The device private
/// key is kept in the OS secret store, never in this file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemotePairing {
    pub enabled: bool,
    pub device_id: Option<Uuid>,
    /// Supabase user that owns the device (the protected person or the parent).
    pub owner_user_id: Option<Uuid>,
    pub partners: Vec<Partner>,
    /// Fingerprint of the device public key registered with the backend.
    pub device_key_id: Option<String>,
    /// Highest remote-command sequence number applied (replay protection).
    pub last_command_seq: u64,
    pub heartbeat_secs: u32,
    /// Short-lived code shown on the device while a partner pairs.
    pub pending_pairing: Option<PairingCode>,
    /// One-time uninstall token a partner issued (S13 delivers it; S11
    /// checks it). Only the hash is kept, and it's used up on success.
    pub uninstall_token: Option<UninstallToken>,
    /// S14b: nonces of signed commands already handled, kept until they
    /// expire, so a replayed row (new seq, old signature) is refused.
    pub used_nonces: Vec<UsedNonce>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsedNonce {
    pub nonce: Uuid,
    pub expires_at_ms: i64,
}

/// At most this many remembered nonces (commands expire within 7 days).
pub const MAX_USED_NONCES: usize = 256;

impl RemotePairing {
    /// Remember a handled command's nonce; forget the expired ones.
    pub fn remember_nonce(&mut self, nonce: Uuid, expires_at_ms: i64, now_ms: i64) {
        self.used_nonces.retain(|u| u.expires_at_ms > now_ms && u.nonce != nonce);
        self.used_nonces.push(UsedNonce { nonce, expires_at_ms });
        let extra = self.used_nonces.len().saturating_sub(MAX_USED_NONCES);
        self.used_nonces.drain(..extra);
    }
}

impl Default for RemotePairing {
    fn default() -> Self {
        Self {
            enabled: false,
            device_id: None,
            owner_user_id: None,
            partners: Vec::new(),
            device_key_id: None,
            last_command_seq: 0,
            heartbeat_secs: DEFAULT_HEARTBEAT_SECS,
            pending_pairing: None,
            uninstall_token: None,
            used_nonces: Vec::new(),
        }
    }
}

/// A partner's one-time uninstall token: Argon2id hash + expiry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UninstallToken {
    pub hash: String,
    pub expires_at_ms: i64,
}

/// Longest quote on the block card (the server's `quotes.text` limit too).
pub const QUOTE_MAX_CHARS: usize = 200;
/// Longest quote author.
pub const AUTHOR_MAX_CHARS: usize = 60;
/// Longest verse text the card takes (1 Corinthians 10:13 is 229).
pub const VERSE_MAX_CHARS: usize = 240;
/// At most this many own quotes / own verse picks (the server allows 200
/// per partner).
pub const MAX_OWN_CONTENT: usize = 200;

/// What the block card and the "I'm struggling" screen show (S15).
///
/// The built-in quote pack is always used. Partner quotes and verse picks
/// are synced from the server and cached here, so they work offline; the
/// user's own quotes and verses are edited in the app (Self mode).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Content {
    /// Show Bible verses (World English Bible). Asked in first-run setup
    /// (nothing pre-chosen); changed later in the app **without** the
    /// password. Off by default.
    pub verses: bool,
    pub own_quotes: Vec<Quote>,
    pub own_verses: Vec<VerseRef>,
    /// Synced from partners (the service keeps these; the app can't edit them).
    pub partner_quotes: Vec<Quote>,
    pub partner_verses: Vec<VerseRef>,
    /// Tell partners when "I'm struggling" is pressed (count and time only).
    pub struggling_notice: bool,
    /// S15b: don't use the built-in quote pack at all (only own and
    /// partners' quotes, plus Suggested verses while verses are on).
    pub pack_off: bool,
    /// S15b: built-in quotes not to show, by [`crate::quotes::key`].
    pub pack_hidden: Vec<String>,
    /// S15b: the pack choice was changed on this PC and not yet sent to the
    /// person's record on the server (it wins over the server's copy once).
    pub pack_dirty: bool,
}

impl Default for Content {
    fn default() -> Self {
        Self {
            verses: false,
            own_quotes: Vec::new(),
            own_verses: Vec::new(),
            partner_quotes: Vec::new(),
            partner_verses: Vec::new(),
            struggling_notice: true,
            pack_off: false,
            pack_hidden: Vec::new(),
            pack_dirty: false,
        }
    }
}

impl Content {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.own_quotes.len() > MAX_OWN_CONTENT || self.own_verses.len() > MAX_OWN_CONTENT {
            return Err(ConfigError::Invalid(format!(
                "at most {MAX_OWN_CONTENT} quotes and {MAX_OWN_CONTENT} verses"
            )));
        }
        for q in &self.own_quotes {
            if q.text.chars().count() > QUOTE_MAX_CHARS {
                return Err(ConfigError::Invalid(format!(
                    "a quote is longer than {QUOTE_MAX_CHARS} characters"
                )));
            }
            if q.author.chars().count() > AUTHOR_MAX_CHARS {
                return Err(ConfigError::Invalid(format!(
                    "a quote's author is longer than {AUTHOR_MAX_CHARS} characters"
                )));
            }
        }
        for v in &self.own_verses {
            if !v.valid() {
                return Err(ConfigError::Invalid(format!("not a verse: {}", v.key())));
            }
        }
        if !valid_pack_hidden(&self.pack_hidden) {
            return Err(ConfigError::Invalid("bad built-in quote list".into()));
        }
        Ok(())
    }
}

/// At most this many hidden built-in quotes (the server allows 1000).
pub const MAX_PACK_HIDDEN: usize = 1000;

/// Hidden pack keys: at most [`MAX_PACK_HIDDEN`], each 8 lowercase hex.
pub fn valid_pack_hidden(keys: &[String]) -> bool {
    keys.len() <= MAX_PACK_HIDDEN
        && keys
            .iter()
            .all(|k| k.len() == 8 && k.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

/// A quote: `"text" — author`. `by` = the partner who added it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quote {
    pub text: String,
    #[serde(default)]
    pub author: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

/// A verse reference (USFM book code, chapter, verse or a range of at most
/// 6). Only references are stored; the text comes from the built-in WEB pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerseRef {
    pub book: String,
    pub chapter: u16,
    pub start: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

impl VerseRef {
    pub fn key(&self) -> String {
        match self.end {
            Some(e) => format!("{} {}:{}-{e}", self.book, self.chapter, self.start),
            None => format!("{} {}:{}", self.book, self.chapter, self.start),
        }
    }

    /// Book known, chapter in range, range at most 6 verses (server rule).
    pub fn valid(&self) -> bool {
        let Some(chapters) = crate::bible::chapters(&self.book) else {
            return false;
        };
        self.chapter >= 1
            && self.chapter <= chapters
            && (1..=176).contains(&self.start)
            && self
                .end
                .is_none_or(|e| e > self.start && e <= self.start + 5)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Partner {
    pub user_id: Uuid,
    pub display_name: String,
    pub role: PartnerRole,
    pub paired_at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartnerRole {
    Accountability,
    Parent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingCode {
    pub code: String,
    pub expires_at_ms: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(h: u8, m: u8) -> TimeOfDay {
        TimeOfDay::new(h, m).unwrap()
    }

    #[test]
    fn defaults_per_mode() {
        let s = Config::default_for(Mode::SelfMode);
        assert_eq!(s.strictness, Strictness::Standard);
        assert!(!s.protection.block_incognito);
        let p = Config::default_for(Mode::Parent);
        assert_eq!(p.strictness, Strictness::Strict);
        assert!(p.protection.block_incognito);
        assert!(p.protection.phone_pause_only && !s.protection.phone_pause_only);
        assert_eq!(s.wrong, WrongPolicy { wait_secs: 20, daily_limit: 3, ask: false });
        assert_eq!(Config::default(), s);
    }

    #[test]
    fn json_round_trip() {
        let mut cfg = Config::default_for(Mode::Parent);
        cfg.schedules.push(Schedule {
            name: "night".into(),
            days: Weekday::ALL.to_vec(),
            start: t(22, 0),
            end: t(6, 30),
            strictness: Strictness::Strict,
        });
        cfg.allowlist.apps.push("blender.exe".into());
        cfg.remote.partners.push(Partner {
            user_id: Uuid::nil(),
            display_name: "Sam".into(),
            role: PartnerRole::Parent,
            paired_at_ms: 1,
        });
        let json = cfg.to_json().unwrap();
        assert!(json.contains("\"mode\": \"parent\""));
        assert!(json.contains("\"start\": \"22:00\""));
        assert_eq!(Config::from_json(&json).unwrap(), cfg);
    }

    #[test]
    fn mode_self_serialises_as_self() {
        assert_eq!(serde_json::to_string(&Mode::SelfMode).unwrap(), "\"self\"");
    }

    #[test]
    fn missing_fields_take_defaults() {
        let cfg = Config::from_json(r#"{"version":1,"mode":"parent"}"#).unwrap();
        assert_eq!(cfg.mode, Mode::Parent);
        assert_eq!(cfg.strictness, Strictness::Standard); // field default, not mode default
        assert_eq!(cfg.remote.heartbeat_secs, DEFAULT_HEARTBEAT_SECS);
    }

    #[test]
    fn rejects_newer_version_and_bad_hash() {
        let e = Config::from_json(r#"{"version":99}"#).unwrap_err();
        assert!(matches!(e, ConfigError::UnsupportedVersion(99)));
        let e =
            Config::from_json(r#"{"version":1,"security":{"password_hash":"plain"}}"#).unwrap_err();
        assert!(matches!(e, ConfigError::Invalid(_)));
    }

    #[test]
    fn time_of_day_parsing() {
        assert_eq!(TimeOfDay::try_from("07:05".to_string()).unwrap(), t(7, 5));
        assert!(TimeOfDay::try_from("24:00".to_string()).is_err());
        assert!(TimeOfDay::try_from("7".to_string()).is_err());
        assert_eq!(t(9, 3).to_string(), "09:03");
    }

    #[test]
    fn schedules_only_raise_strictness() {
        let cfg = Config {
            schedules: vec![
                Schedule {
                    name: "night".into(),
                    days: vec![Weekday::Fri],
                    start: t(22, 0),
                    end: t(6, 0),
                    strictness: Strictness::Strict,
                },
                Schedule {
                    name: "lower".into(),
                    days: Weekday::ALL.to_vec(),
                    start: TimeOfDay::MIDNIGHT,
                    end: TimeOfDay::MIDNIGHT,
                    strictness: Strictness::Relaxed,
                },
            ],
            ..Config::default()
        };
        let m = |h: u16| h * 60;
        assert_eq!(
            cfg.effective_strictness(Weekday::Fri, m(23)),
            Strictness::Strict
        );
        assert_eq!(
            cfg.effective_strictness(Weekday::Sat, m(3)),
            Strictness::Strict
        );
        assert_eq!(
            cfg.effective_strictness(Weekday::Sat, m(6)),
            Strictness::Standard
        );
        assert_eq!(
            cfg.effective_strictness(Weekday::Fri, m(3)),
            Strictness::Standard
        );
        assert_eq!(
            cfg.effective_strictness(Weekday::Thu, m(23)),
            Strictness::Standard
        );
    }

    #[test]
    fn weekday_prev_wraps() {
        assert_eq!(Weekday::Mon.prev(), Weekday::Sun);
        assert_eq!(Weekday::Sun.prev(), Weekday::Sat);
    }

    #[test]
    fn allowlist_matching() {
        let mut cfg = Config::default();
        cfg.allowlist.apps = vec![" Blender.EXE ".into(), "".into()];
        cfg.allowlist.domains = vec!["Example.com.".into(), "example.com".into()];
        cfg.normalize();
        assert_eq!(cfg.allowlist.apps, vec!["blender.exe"]);
        assert_eq!(cfg.allowlist.domains, vec!["example.com"]);
        let a = &cfg.allowlist;
        assert!(a.allows_app("BLENDER.exe"));
        assert!(!a.allows_app("chrome.exe"));
        assert!(a.allows_domain("example.com"));
        assert!(a.allows_domain("docs.Example.com."));
        assert!(!a.allows_domain("badexample.com"));
        assert!(!a.allows_domain("example.com.evil.net"));
    }
}
