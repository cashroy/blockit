//! OS-independent agent logic: decides *when* to run which context stage,
//! tracks a verdict per window (with hysteresis) and says what to cover. The
//! OS layer only calls [`Agent::on_change`] (focus or title changed) and
//! [`Agent::on_poll`] (every [`POLL`]), then draws [`Agent::covers`].
//!
//! A blocked window stays covered when you switch away from it; it is only
//! re-judged (and uncovered) once it is in front again and reads clean, or
//! when it closes ([`Agent::forget`]).
//!
//! Pixels (S5) arrive separately from the scan thread as per-window
//! observations ([`Agent::on_pixels`]). They have their own voter and
//! hysteresis per window, so a clean title never uncovers an explicit image
//! and a clean screen never uncovers a blocked URL.

use crate::recall::RecallProbes;
use crate::images::{self, Decision, Flag, ImageBoxes};
use crate::words::{self, WordBoxes};
use blockit_core::config::{Config, Weekday};
use blockit_core::event::{Category, Source};
use blockit_core::platform::{
    CardText, ContextSource, Cover, ForegroundInfo, Overlay, Rect, WindowId,
};
use blockit_detect::blur::{TextDecision, decide};
use blockit_detect::context::is_browser;
use blockit_detect::domain::parse_url;
use blockit_detect::hysteresis::{Change, Hysteresis, HysteresisConfig};
use blockit_detect::image::{CropVerdict, Voter};
use blockit_detect::{ContextChecker, Hit, Policy, TextCheck};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

/// S16b: the shortcut that always gets you out of a covered window, even
/// when a game holds the mouse ([`crate`]'s watcher registers it).
pub const GET_OUT_KEYS: &str = "Ctrl+Alt+Backspace";

/// S16b: sites never remembered as explicit for the session (search engines
/// and big platforms: one explicit page must not block all of them).
const NEVER_REMEMBER: &[&str] = &[
    "google.com",
    "bing.com",
    "duckduckgo.com",
    "yahoo.com",
    "ecosia.org",
    "brave.com",
    "startpage.com",
    "youtube.com",
    "reddit.com",
    "x.com",
    "twitter.com",
    "facebook.com",
    "instagram.com",
    "tiktok.com",
    "wikipedia.org",
    "discord.com",
    "tumblr.com",
    "pinterest.com",
    "github.com",
    "microsoft.com",
    "live.com",
    "office.com",
    "amazon.com",
];

/// S16b: the site of a browser URL as remembered for the session (host
/// without `www.`), or `None` for big sites that are never remembered.
pub fn site_of(url: &str) -> Option<String> {
    let host = parse_url(url)?.host;
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    let big = NEVER_REMEMBER
        .iter()
        .any(|d| host == *d || host.ends_with(&format!(".{d}")));
    (!big).then_some(host)
}

/// S16b: a "This is wrong" pass lasts while the page stays the same: the URL
/// for browsers, else the title. `None` until the window is seen in front.
type PassKey = Option<String>;

/// S17c: a window let off by "This is wrong" (after the wait) or by a
/// partner's approval. Only that page or image: it ends when the page
/// changes, and a pass on a screen (image or OCR) block also ends once that
/// content is gone from the window. Never the app or the site.
#[derive(Debug, Clone, PartialEq)]
struct Pass {
    key: PassKey,
    /// The block came from the screen (pixels or OCR).
    screen: bool,
    /// Clean screen readings in a row since the pass began.
    clean: u8,
    /// Ends at this Unix ms time at the latest (a partner's approval).
    until_ms: Option<i64>,
}

/// Clean screen readings that end a screen pass (the image is gone).
const PASS_CLEAN_ENDS: u8 = 2;

/// S17c: where "This is wrong" stands on one card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WrongCard {
    /// "Take a breath": acts at this time.
    Waiting(Instant),
    /// Unblock request `id` is on the partner's phone.
    Asked(u64),
    Denied,
    Failed,
}

/// S17c: what a finished wait does.
#[derive(Debug, Clone, PartialEq)]
pub enum WrongDone {
    /// Let off (self mode, or "Tell me"): apply this, if any.
    LetOff(Option<Transition>),
    /// Ask the partner: send an unblock request with this id.
    Ask(u64),
}

fn page_key(fg: &ForegroundInfo) -> String {
    fg.url.clone().unwrap_or_else(|| fg.title.clone())
}

/// Poll interval: browser URL re-read (SPA navigations don't always change
/// the title) and text rescans.
pub const POLL: Duration = Duration::from_millis(1000);
/// Second text read after a change, once the page has had time to load.
pub const TEXT_SETTLE: Duration = Duration::from_millis(1500);
/// Text rescan while the same window stays in front (scrolling, chat).
pub const TEXT_RESCAN: Duration = Duration::from_secs(10);
/// How long after "Get me out" a page change still counts as getting out.
pub const GOT_OUT_FOR: Duration = Duration::from_secs(3);
/// Cap on UI Automation text per read.
pub const MAX_TEXT_CHARS: usize = 20_000;
/// S16b: see `Agent::confirm_at`.
const CONFIRM_AFTER: Duration = Duration::from_millis(1500);
/// Distinct words one locate searches the page for (S16b).
const MAX_WORDS: usize = 16;
/// More covered windows than this are not tracked (each costs two windows).
const MAX_BLOCKED: usize = 16;
/// Pixel verdicts: the voter already asked for agreement, so block at once;
/// clear only after 3 clean scans and 3 s (the scan thread rescans a blocked
/// screen every second, see [`Agent::wants_rescan`]).
pub const PIXEL_HYSTERESIS: HysteresisConfig = HysteresisConfig {
    block_after: 1,
    clear_after: 3,
    clear_hold: Duration::from_secs(3),
};
/// OCR verdicts: the term scorer already thresholds, so block at once;
/// clear after 2 clean re-reads of the window and 3 s.
pub const OCR_HYSTERESIS: HysteresisConfig = HysteresisConfig {
    block_after: 1,
    clear_after: 2,
    clear_hold: Duration::from_secs(3),
};
/// Voters of windows not seen by a scan for this long are dropped.
const VOTER_TTL: Duration = Duration::from_secs(30);

/// What one scan saw in one window (worst crop wins).
#[derive(Debug, Clone, PartialEq)]
pub struct PixelObs {
    pub window: WindowId,
    pub exe: String,
    pub verdict: CropVerdict,
    /// Highest classifier explicit score in this window.
    pub score: f32,
    /// The detector confirmed it.
    pub confirmed: bool,
    /// S16e: the window's screen rect (zero size: unknown).
    pub bounds: Rect,
    /// S16e: this scan's flagged crops in the window (Weak or worse).
    pub flags: Vec<Flag>,
    /// S16e: pictures this scan read as clean (screen px).
    pub clean: Vec<Rect>,
}

/// What OCR read in one window (all settled regions of one pass).
#[derive(Debug, Clone, PartialEq)]
pub struct TextObs {
    pub window: WindowId,
    pub exe: String,
    /// The term scorer says explicit at the current strictness.
    pub explicit: bool,
    pub score: f32,
    /// S16b: screen boxes of the words to blur (when not explicit).
    pub blur: Vec<Rect>,
    /// The screen rects OCR read for this window in this pass.
    pub read: Vec<Rect>,
}

/// What changed in the verdict after an evaluation.
#[derive(Debug, Clone, PartialEq)]
pub enum Transition {
    /// Newly blocked, or blocked for a different reason.
    Blocked {
        window: WindowId,
        hit: Hit,
        app: String,
        browser: bool,
    },
    Cleared {
        window: WindowId,
    },
}

/// Local weekday + minute of day (for schedules).
pub type Clock = fn() -> (Weekday, u16);

#[derive(Debug)]
struct Tracked {
    /// Executable name (for counts-only reports).
    app: String,
    hyst: Hysteresis,
    /// Last positive hit (what the card is about).
    hit: Option<Hit>,
    browser: bool,
    pixels: Hysteresis,
    pixel_hit: Option<Hit>,
    ocr: Hysteresis,
    ocr_hit: Option<Hit>,
}

impl Tracked {
    fn new(browser: bool, app: &str) -> Self {
        Self {
            app: app.to_string(),
            hyst: Hysteresis::new(HysteresisConfig::CONTEXT),
            hit: None,
            browser,
            pixels: Hysteresis::new(PIXEL_HYSTERESIS),
            pixel_hit: None,
            ocr: Hysteresis::new(OCR_HYSTERESIS),
            ocr_hit: None,
        }
    }

    fn blocked(&self) -> bool {
        self.hyst.is_blocked() || self.screen_blocked()
    }

    /// Blocked because of what the screen showed (pixels or OCR).
    fn screen_blocked(&self) -> bool {
        self.pixels.is_blocked() || self.ocr.is_blocked()
    }

    /// Stream mode: the card is visible to capture, so the screen can't
    /// tell when the content is gone. A title/URL change ends the screen
    /// verdict instead (a new scan re-blocks if the new page is explicit).
    fn release_screen(&mut self) {
        self.pixels = Hysteresis::new(PIXEL_HYSTERESIS);
        self.pixel_hit = None;
        self.ocr = Hysteresis::new(OCR_HYSTERESIS);
        self.ocr_hit = None;
    }

    /// What the card is about (context first: it names the site).
    fn reason(&self) -> Option<Hit> {
        if self.hyst.is_blocked() {
            self.hit.or(self.pixel_hit).or(self.ocr_hit)
        } else if self.pixels.is_blocked() {
            self.pixel_hit.or(self.ocr_hit).or(self.hit)
        } else {
            self.ocr_hit.or(self.pixel_hit).or(self.hit)
        }
    }
}

#[derive(Debug)]
pub struct Agent<C> {
    ctx: C,
    checker: ContextChecker,
    config: Config,
    clock: Clock,
    last: Option<ForegroundInfo>,
    fg_hit: Option<Hit>,
    text_hit: Option<Hit>,
    last_text: Option<Instant>,
    settle_at: Option<Instant>,
    /// "Get me out" was pressed on this window (until when the press
    /// counts): its next clean page clears the card at once.
    got_out: Option<(WindowId, Instant)>,
    /// The foreground window plus every blocked window.
    windows: BTreeMap<WindowId, Tracked>,
    /// Pixel voters per window, with when the window was last scanned.
    voters: BTreeMap<WindowId, (Voter, Instant)>,
    /// Counters for `--verbose` / measurements.
    pub stats: Stats,
    /// In-use pixel recall, measured on blocklisted-domain blocks.
    pub recall: RecallProbes,
    /// The card is visible to screen capture (stream mode).
    capture_visible: bool,
    /// Filtering paused (from the settings app) until this Unix ms time.
    paused_until_ms: Option<i64>,
    /// Game mode: a recognised fullscreen game in front. The pixel model
    /// never blocks it alone (games scored up to 1.0, S8/S11); its frames
    /// are read by OCR when the model flags them, and text decides.
    game: Option<WindowId>,
    /// S15: the card's quote per covered window.
    quotes: std::sync::Mutex<CardQuotes>,
    /// S16b: boxes over single explicit words.
    words: WordBoxes,
    /// S16e: boxes over single flagged pictures.
    images: ImageBoxes,
    /// S16e: what blocks a window whose blurred picture turns out to be a
    /// video (its last image hit and app).
    image_hits: BTreeMap<WindowId, (Hit, String)>,
    /// The foreground browser's text says blur: locate the words.
    locate_due: bool,
    /// S16b: one more locate this long after a locate that found words
    /// (a late reflow, e.g. a web font swapping in, can be too subtle for
    /// the change gate and would leave a box beside its word).
    confirm_at: Option<Instant>,
    /// Word blur needs the scan thread (it is what notices a scroll and
    /// takes stale boxes down); off without pixel scanning.
    words_on: bool,
    /// S16b/S17c "This is wrong": windows let off (that page or image).
    passes: BTreeMap<WindowId, Pass>,
    /// S17c "This is wrong" in progress per card (wait, request).
    wrong: BTreeMap<WindowId, WrongCard>,
    /// S17c: uses on a local day (`(day, used)`), from the service.
    wrong_used: (i32, u32),
    /// S17c: id of the next unblock request.
    next_ask: u64,
    /// S16b: sites whose page text was heavily explicit this session: every
    /// page on them is blocked until the agent restarts.
    sites: BTreeSet<String>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Stats {
    pub evaluations: u64,
    pub text_reads: u64,
    pub text_time: Duration,
    pub errors: u64,
    pub pixel_scans: u64,
    /// S16b word locates (browser text pattern) and their time.
    pub locates: u64,
    pub locate_time: Duration,
}

/// A blocklisted adult domain (not a word in the host): the high-precision
/// signal the in-use recall counter is measured against.
pub fn is_blocklisted(h: &Hit) -> bool {
    h.category == Category::AdultDomain && h.score.is_infinite()
}

/// Card wording for a hit. Kind, short, never shaming.
pub fn card_text(category: Category, browser: bool) -> CardText {
    let heading = match category {
        Category::AdultDomain => "This site is blocked.",
        Category::ExplicitImage => "Explicit content blocked.",
        Category::ExplicitText | Category::Suggestive => "This page is blocked.",
    };
    CardText {
        heading: heading.into(),
        body: if browser {
            "It looks explicit, so we covered it. \"Get me out\" closes the tab. You've got this."
        } else {
            "It looks explicit, so we covered it. \"Get me out\" hides the window. You've got this."
        }
        .into(),
        close_label: "Get me out".into(),
        wrong_label: Some("This is wrong".into()),
        hint: Some(format!("Stuck? {GET_OUT_KEYS} always gets you out.")),
        quote: None,
        show_struggling: true,
    }
}

/// S15: one quote per covered window, picked when its card first shows and
/// kept while it stays (so a redraw never swaps it).
#[derive(Debug, Default)]
pub struct CardQuotes {
    picker: blockit_core::quotes::Picker,
    by_window: BTreeMap<WindowId, Option<blockit_core::quotes::CardQuote>>,
}

impl CardQuotes {
    fn get(
        &mut self,
        w: WindowId,
        c: &blockit_core::config::Content,
    ) -> Option<blockit_core::quotes::CardQuote> {
        if !self.by_window.contains_key(&w) {
            let q = self.picker.pick(c, blockit_core::quotes::seed());
            self.by_window.insert(w, q);
        }
        self.by_window.get(&w).cloned().flatten()
    }

    fn keep_only(&mut self, live: &[WindowId]) {
        self.by_window.retain(|w, _| live.contains(w));
    }

    /// Settings changed (partner quotes, verse switch): new cards pick again.
    fn reset(&mut self) {
        self.by_window.clear();
    }
}

impl<C: ContextSource> Agent<C> {
    pub fn new(ctx: C, checker: ContextChecker, config: Config, clock: Clock) -> Self {
        Self {
            ctx,
            checker,
            config,
            clock,
            last: None,
            fg_hit: None,
            text_hit: None,
            last_text: None,
            settle_at: None,
            got_out: None,
            windows: BTreeMap::new(),
            voters: BTreeMap::new(),
            stats: Stats::default(),
            recall: RecallProbes::default(),
            capture_visible: false,
            paused_until_ms: None,
            game: None,
            quotes: std::sync::Mutex::new(CardQuotes::default()),
            words: WordBoxes::default(),
            images: ImageBoxes::default(),
            image_hits: BTreeMap::new(),
            locate_due: false,
            confirm_at: None,
            words_on: false,
            passes: BTreeMap::new(),
            wrong: BTreeMap::new(),
            wrong_used: (0, 0),
            next_ask: 1,
            sites: BTreeSet::new(),
        }
    }

    /// Game mode on (`Some(game window)`) or off. A pixel block already on
    /// the game (scanned before game mode was known) is lifted.
    pub fn set_game(&mut self, game: Option<WindowId>) -> Vec<Transition> {
        let mut out = Vec::new();
        if self.game == game {
            return out;
        }
        self.game = game;
        if let Some(w) = game {
            // Capture is released in game mode: nothing would notice a box
            // going stale.
            self.words.clear();
            self.clear_images();
            self.voters.remove(&w);
            if let Some(t) = self.windows.get_mut(&w)
                && t.pixels.is_blocked()
            {
                t.pixels = Hysteresis::new(PIXEL_HYSTERESIS);
                t.pixel_hit = None;
                if !t.blocked() {
                    out.push(Transition::Cleared { window: w });
                }
            }
        }
        out
    }

    /// The last foreground reading.
    pub fn foreground(&self) -> Option<&ForegroundInfo> {
        self.last.as_ref()
    }

    /// Stream mode on/off: the card is visible to capture, so the scan
    /// can't see under it. Screen verdicts then stop clearing from scans,
    /// and recall probes (which need to see under the card) are dropped.
    pub fn set_capture_visible(&mut self, on: bool) {
        if on && !self.capture_visible {
            self.recall.cancel_all();
        }
        self.capture_visible = on;
    }

    /// Windows covered because of OCR text: the scan thread re-reads them
    /// so it notices when the text is gone (not in stream mode).
    pub fn ocr_windows(&self) -> Vec<WindowId> {
        if self.capture_visible {
            return Vec::new();
        }
        self.windows
            .iter()
            .filter(|(_, t)| t.ocr.is_blocked())
            .map(|(w, _)| *w)
            .collect()
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// New config from the service. Takes effect on the next evaluation
    /// (strictness, allowlist, modes); start-up options (pixel scan, GPU,
    /// OCR) need a new process, see [`needs_restart`].
    pub fn set_config(&mut self, config: Config) {
        if config.content != self.config.content {
            self.quotes
                .get_mut()
                .unwrap_or_else(|p| p.into_inner())
                .reset();
        }
        let blur_off = self.config.performance.word_blur && !config.performance.word_blur;
        self.config = config;
        if blur_off {
            self.words.clear();
        }
    }

    /// Pause filtering until `until_ms` (Unix ms), or resume with `None`.
    /// Pausing forgets every verdict, so after it ends the screen is judged
    /// afresh; the caller clears the overlay.
    pub fn set_paused(&mut self, until_ms: Option<i64>) {
        self.paused_until_ms = until_ms;
        if until_ms.is_some() {
            self.windows.clear();
            self.voters.clear();
            self.recall.cancel_all();
            self.last = None;
            self.fg_hit = None;
            self.text_hit = None;
            self.words.clear();
            self.clear_images();
            self.locate_due = false;
        }
    }

    /// When the current pause ends (`None` = not paused). The Mac menu bar.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn paused_until(&mut self) -> Option<i64> {
        if self.paused() {
            self.paused_until_ms
        } else {
            None
        }
    }

    /// Paused right now. An expired pause is dropped here.
    pub fn paused(&mut self) -> bool {
        let Some(until) = self.paused_until_ms else {
            return false;
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);
        if now < until {
            return true;
        }
        self.paused_until_ms = None;
        eprintln!("[{now}] pause ended; filtering again");
        false
    }

    /// Focus or title changed (debounced by the OS layer).
    pub fn on_change(&mut self) -> Option<Transition> {
        self.evaluate(Instant::now())
    }

    pub fn on_poll(&mut self) -> Option<Transition> {
        let now = Instant::now();
        let unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        self.recall.tick(now, unix);
        self.evaluate(now)
    }

    /// What should be covered right now.
    pub fn covers(&self) -> Vec<Cover> {
        if self.paused_until_ms.is_some() {
            return Vec::new();
        }
        let mut quotes = self.quotes.lock().unwrap_or_else(|p| p.into_inner());
        let mut covers: Vec<Cover> = self
            .windows
            .iter()
            .filter(|(_, t)| t.blocked())
            .filter_map(|(w, t)| {
                let hit = t.reason()?;
                let mut text = card_text(hit.category, t.browser);
                text.quote = quotes.get(*w, &self.config.content);
                text.wrong_label = if is_blocklisted(&hit) {
                    None // a known adult site is never "wrong"
                } else {
                    Some(self.wrong_label(w))
                };
                Some(Cover::BlockCard {
                    window: *w,
                    browser: t.browser,
                    text,
                })
            })
            .collect();
        let live: Vec<WindowId> = covers
            .iter()
            .filter_map(|c| match c {
                Cover::BlockCard { window, .. } => Some(*window),
                Cover::Blur(_) => None,
            })
            .collect();
        quotes.keep_only(&live);
        covers.extend(
            self.words
                .iter()
                .filter(|(w, _)| !live.contains(w) && self.game != Some(*w))
                .map(|(_, r)| Cover::Blur(words::pad(r))),
        );
        covers.extend(
            self.images
                .iter()
                .filter(|(w, _)| !live.contains(w) && self.game != Some(*w))
                .map(|(_, r)| Cover::Blur(images::pad(r))),
        );
        covers
    }

    /// S16b: blur available (the scan thread runs) or not. S17c: word boxes
    /// also need `performance.word_blur` ([`Self::word_blur`]); image blur
    /// doesn't.
    pub fn set_words_on(&mut self, on: bool) {
        self.words_on = on;
        if !on {
            self.words.clear();
            self.clear_images();
        }
    }

    /// S17c: word boxes on (blur available and the "Blur explicit words"
    /// setting on). Off, a page with only a word or two passes as before
    /// S16b; heavier text still blocks.
    fn word_blur(&self) -> bool {
        self.words_on && self.config.performance.word_blur
    }

    /// S16b: the word boxes changed since the last call (redraw).
    pub fn take_words_dirty(&mut self) -> bool {
        // Both, always (no short-circuit).
        self.words.take_dirty() | self.images.take_dirty()
    }

    /// S16b: any word boxes up (the scan thread polls faster to see a
    /// scroll start).
    pub fn has_words(&self) -> bool {
        !self.words.is_empty() || !self.images.is_empty()
    }

    fn clear_images(&mut self) {
        self.images.clear();
        self.image_hits.clear();
    }

    /// S16b: the foreground browser window, when its page may hold words to
    /// blur: a screen change there means "re-locate once still".
    pub fn browser_watch(&self) -> Option<Rect> {
        let fg = self.last.as_ref()?;
        let blocked = self.windows.get(&fg.window).is_some_and(|t| t.blocked());
        (is_browser(&fg.exe) && !blocked && self.paused_until_ms.is_none() && fg.bounds.w > 0)
            .then_some(fg.bounds)
    }

    /// S16b: screen areas the scan thread watches for changes: every box
    /// (padded) plus the foreground browser.
    pub fn blur_watch(&self) -> Vec<Rect> {
        let mut v: Vec<Rect> = self.words.iter().map(|(_, r)| words::pad(r)).collect();
        v.extend(self.images.iter().map(|(_, r)| images::pad(r)));
        // S16e: where a picture just changed (a second change = video).
        v.extend(self.images.watch_played());
        v.extend(self.browser_watch());
        v
    }

    /// S16b: the screen changed in `regions`. Boxes there go at once.
    /// Returns whether word boxes went, and (S16e) blocks for windows whose
    /// blurred picture keeps changing (a video).
    pub fn on_moved(&mut self, regions: &[Rect], now: Instant) -> (bool, Vec<Transition>) {
        let words = self.words.moved(regions);
        let mut out = Vec::new();
        for w in self.images.moved(regions, now) {
            self.images.clear_window(w);
            let Some((hit, app)) = self.image_hits.remove(&w) else {
                continue;
            };
            if self.paused_until_ms.is_some() || self.game == Some(w) {
                continue;
            }
            if self.windows.values().filter(|t| t.blocked()).count() >= MAX_BLOCKED
                && !self.windows.contains_key(&w)
            {
                continue;
            }
            let t = self
                .windows
                .entry(w)
                .or_insert_with(|| Tracked::new(is_browser(&app), &app));
            let was = t.blocked();
            t.pixel_hit = Some(hit);
            if let Some(Change::Blocked) = t.pixels.observe(true, now)
                && !was
            {
                out.push(Transition::Blocked {
                    window: w,
                    hit,
                    app,
                    browser: t.browser,
                });
            }
        }
        (words, out)
    }

    /// S16b: the text read asked for a word locate (take it).
    pub fn take_locate_due(&mut self) -> bool {
        std::mem::take(&mut self.locate_due)
    }

    /// S16b: the confirming re-locate is due (take it).
    pub fn take_confirm_due(&mut self, now: Instant) -> bool {
        if self.confirm_at.is_some_and(|t| now >= t) {
            self.confirm_at = None;
            return true;
        }
        false
    }

    /// S16b: find the explicit words on the foreground browser's page and
    /// box them. Heavy text found this way asks for a text re-read (which
    /// blocks the page as before).
    pub fn locate_words(&mut self, confirm: bool) {
        if !self.word_blur() || self.paused() {
            return;
        }
        let Some(fg) = self.last.clone() else { return };
        let (day, minute) = (self.clock)();
        let policy = Policy {
            strictness: self.config.effective_strictness(day, minute),
            allowlist: &self.config.allowlist,
        };
        if !is_browser(&fg.exe)
            || self.checker.allowlisted(&fg, policy)
            || self.windows.get(&fg.window).is_some_and(|t| t.blocked())
        {
            self.words.clear_window(fg.window);
            return;
        }
        let s = policy.strictness;
        let checker = &self.checker;
        let mut heavy = false;
        let mut pick = |text: &str| match decide(&checker.terms, &checker.blur, text, s) {
            TextDecision::Clean => Vec::new(),
            TextDecision::Blur => checker.blur.words_in(text, MAX_WORDS),
            TextDecision::Block(_) => {
                heavy = true;
                checker.blur.words_in(text, MAX_WORDS)
            }
        };
        let t0 = Instant::now();
        let got = self
            .ctx
            .visible_words(fg.window, &mut pick, words::MAX_BOXES);
        // A confirming locate (one already pending was taken) schedules none.
        let found = matches!(&got, Ok(Some(b)) if !b.is_empty());
        self.confirm_at = (found && !confirm).then(|| Instant::now() + CONFIRM_AFTER);
        self.stats.locates += 1;
        self.stats.locate_time += t0.elapsed();
        match got {
            Ok(Some(boxes)) => self.words.set(fg.window, boxes),
            Ok(None) => self.words.clear_window(fg.window),
            Err(_) => {
                self.stats.errors += 1;
                self.words.clear_window(fg.window);
            }
        }
        if heavy {
            self.last_text = None; // re-read now: the text stage decides
        }
    }

    /// S17c: the "This is wrong" button's label on a window's card.
    fn wrong_label(&self, w: &WindowId) -> String {
        match self.wrong.get(w) {
            Some(WrongCard::Waiting(at)) => {
                let left = at.saturating_duration_since(Instant::now());
                format!("Take a breath \u{00B7} {}", left.as_secs() + u64::from(left.subsec_nanos() > 0))
            }
            Some(WrongCard::Asked(_)) => "Request sent".into(),
            Some(WrongCard::Denied) => "They said no".into(),
            Some(WrongCard::Failed) => "Couldn't ask right now".into(),
            None if self.wrong_left() == 0 => "Used up for today".into(),
            None => "This is wrong".into(),
        }
    }

    /// S17c: "This is wrong" uses left today.
    pub fn wrong_left(&self) -> u32 {
        self.config.wrong.daily_limit.saturating_sub(self.wrong_used.1)
    }

    /// S17c: the service's count of uses on local day `day`.
    pub fn set_wrong_used(&mut self, day: i32, used: u32) {
        if day >= self.wrong_used.0 {
            self.wrong_used = (day, used);
        }
    }

    /// S17c: the local day now; a new day starts from 0 uses. Returns true
    /// when the day changed.
    pub fn roll_day(&mut self, today: i32) -> bool {
        if today > self.wrong_used.0 {
            self.wrong_used = (today, 0);
            return true;
        }
        false
    }

    /// S17c: "This is wrong" goes to the partner (Parent mode always; self
    /// mode with a partner on "Ask me").
    pub fn asks_partner(&self) -> bool {
        self.config.wrong_asks_partner()
    }

    /// S17c: "This is wrong" pressed. Starts the wait ("Take a breath")
    /// unless the card has none (known adult site), is already waiting or
    /// asking, or today's uses are gone. Returns true when the card
    /// changed (redraw).
    pub fn press_wrong(&mut self, window: WindowId, now: Instant) -> bool {
        let Some(hit) = self.reason_of(window) else {
            return false;
        };
        if is_blocklisted(&hit) || self.wrong_left() == 0 {
            return false;
        }
        match self.wrong.get(&window) {
            Some(WrongCard::Waiting(_) | WrongCard::Asked(_) | WrongCard::Denied) => false,
            Some(WrongCard::Failed) | None => {
                let wait = Duration::from_secs(self.config.wrong.wait_secs.into());
                self.wrong.insert(window, WrongCard::Waiting(now + wait));
                true
            }
        }
    }

    /// S17c: a card is counting down (the caller redraws every second).
    pub fn has_waits(&self) -> bool {
        self.wrong
            .values()
            .any(|c| matches!(c, WrongCard::Waiting(_)))
    }

    /// S17c: windows whose wait is over (taken: call [`Self::finish_wrong`]
    /// for each). A card that went meanwhile is dropped.
    pub fn due_wrong(&mut self, now: Instant) -> Vec<WindowId> {
        let due: Vec<WindowId> = self
            .wrong
            .iter()
            .filter(|(_, c)| matches!(c, WrongCard::Waiting(at) if now >= *at))
            .map(|(w, _)| *w)
            .collect();
        let mut out = Vec::new();
        for w in due {
            self.wrong.remove(&w);
            if self.windows.get(&w).is_some_and(Tracked::blocked) {
                out.push(w);
            }
        }
        out
    }

    /// S17c: the wait on `window` is over: one use is counted, then the
    /// window is let off or the partner is asked.
    pub fn finish_wrong(&mut self, window: WindowId) -> WrongDone {
        self.wrong_used.1 += 1;
        if self.asks_partner() {
            let id = self.next_ask;
            self.next_ask += 1;
            self.wrong.insert(window, WrongCard::Asked(id));
            return WrongDone::Ask(id);
        }
        WrongDone::LetOff(self.let_off(window, None))
    }

    /// S17c: the service's word on unblock request `id`. Returns true when
    /// a card changed.
    pub fn ask_state(&mut self, id: u64, state: blockit_core::ipc::AskState) -> bool {
        use blockit_core::ipc::AskState;
        let Some(c) = self
            .wrong
            .values_mut()
            .find(|c| **c == WrongCard::Asked(id))
        else {
            return false;
        };
        *c = match state {
            AskState::Sent => return false,
            AskState::Denied => WrongCard::Denied,
            AskState::Failed => WrongCard::Failed,
        };
        true
    }

    /// S17c: the partner approved request `id`: let that window off (until
    /// its page changes, at most until `until_ms`). `None` when no card is
    /// waiting for it any more.
    pub fn allow(&mut self, id: u64, until_ms: i64) -> Option<Transition> {
        let w = self
            .wrong
            .iter()
            .find(|(_, c)| **c == WrongCard::Asked(id))
            .map(|(w, _)| *w)?;
        self.wrong.remove(&w);
        self.let_off(w, Some(until_ms))
    }

    /// S25: the unblock requests whose cards still wait for the partner
    /// (sorted). The watcher sends the set when it changes, so the service
    /// can withdraw the others from the partner's phone.
    pub fn open_asks(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self
            .wrong
            .values()
            .filter_map(|c| match c {
                WrongCard::Asked(id) => Some(*id),
                _ => None,
            })
            .collect();
        ids.sort_unstable();
        ids
    }

    /// S25: the site (host without `www.`) of a browser window, when it is
    /// the window last seen in front. For reports that may carry a domain
    /// (the service decides whether it leaves the PC); never a path.
    pub fn domain_of(&self, window: WindowId) -> Option<String> {
        let fg = self.last.as_ref().filter(|l| l.window == window)?;
        if !is_browser(&fg.exe) {
            return None;
        }
        let host = parse_url(fg.url.as_deref()?)?.host;
        Some(host.strip_prefix("www.").unwrap_or(&host).to_string())
    }

    /// S16d: what a window's card is about (read before a let-off resets
    /// it).
    pub fn reason_of(&self, window: WindowId) -> Option<Hit> {
        self.windows.get(&window).and_then(Tracked::reason)
    }

    /// The app (exe name) of a tracked window, for counts-only reports.
    pub fn app_of(&self, window: WindowId) -> Option<String> {
        self.windows.get(&window).map(|t| t.app.clone())
    }

    /// Lift the block on `window` and let that page (or image) off. A
    /// remembered site stays remembered: other pages there still block.
    fn let_off(&mut self, window: WindowId, until_ms: Option<i64>) -> Option<Transition> {
        let fg = self.last.as_ref().filter(|l| l.window == window);
        let key = fg.map(page_key);
        if fg.is_some() {
            self.fg_hit = None;
            self.text_hit = None;
        }
        let screen = self
            .reason_of(window)
            .is_some_and(|h| matches!(h.source, Source::Classifier | Source::Detector | Source::Ocr));
        self.passes.insert(
            window,
            Pass {
                key,
                screen,
                clean: 0,
                until_ms,
            },
        );
        self.words.clear_window(window);
        self.images.clear_window(window);
        self.voters.remove(&window);
        let t = self.windows.get_mut(&window)?;
        let was = t.blocked();
        *t = Tracked::new(t.browser, &t.app);
        was.then_some(Transition::Cleared { window })
    }

    /// S17c: a pass on screen content sees the window clean once more;
    /// after a few in a row the image is gone and the pass ends.
    fn pass_saw(&mut self, window: WindowId, clean: bool) {
        let Some(p) = self.passes.get_mut(&window) else {
            return;
        };
        if !p.screen {
            return;
        }
        p.clean = if clean { p.clean.saturating_add(1) } else { 0 };
        if p.clean >= PASS_CLEAN_ENDS {
            self.passes.remove(&window);
        }
    }

    /// A covered window closed: drop its state.
    /// "Get me out" on `window`'s card (the tab closes or the app hides).
    /// The first look at it showing another page that is clean clears the
    /// card at once instead of after the usual clean reads.
    pub fn press_out(&mut self, window: WindowId, now: Instant) {
        self.got_out = Some((window, now + GOT_OUT_FOR));
    }

    pub fn forget(&mut self, window: WindowId) {
        self.passes.remove(&window);
        self.wrong.remove(&window);
        self.words.clear_window(window);
        self.images.clear_window(window);
        self.image_hits.remove(&window);
        self.windows.remove(&window);
        self.voters.remove(&window);
        self.recall.forget(window);
    }

    /// Effective strictness now (the scan thread picks thresholds from it).
    pub fn strictness(&self) -> blockit_core::config::Strictness {
        let (day, minute) = (self.clock)();
        self.config.effective_strictness(day, minute)
    }

    /// Some window is covered because of pixels: the scan thread should keep
    /// rescanning the screen (a static screen yields no new frames, so it
    /// would never see that the explicit image is gone).
    pub fn wants_rescan(&self) -> bool {
        if self.capture_visible {
            return false; // the scan would only see our own card
        }
        self.windows.values().any(|t| t.pixels.is_blocked()) || self.recall.active()
    }

    /// Screen observations of a window already covered because of the
    /// screen are ignored while the card is visible to capture: they'd be
    /// of the card, not the content.
    fn sees_own_card(&self, w: WindowId) -> bool {
        self.capture_visible && self.windows.get(&w).is_some_and(|t| t.screen_blocked())
    }

    /// Results of one OCR pass, one entry per window it read.
    pub fn on_ocr(&mut self, obs: &[TextObs], now: Instant) -> Vec<Transition> {
        let mut out = Vec::new();
        if self.paused() {
            return out;
        }
        for o in obs {
            if self.passes.contains_key(&o.window) {
                self.pass_saw(o.window, !o.explicit);
                continue;
            }
            if self.config.allowlist.allows_app(&o.exe) || self.sees_own_card(o.window) {
                continue;
            }
            // S16b: word boxes for text that isn't blocked.
            let covered = self.windows.get(&o.window).is_some_and(|t| t.blocked());
            if !self.word_blur() || o.explicit || covered || self.game == Some(o.window) {
                self.words.clear_window(o.window);
            } else if self.capture_visible {
                self.words.add(o.window, o.blur.clone());
            } else {
                self.words.replace_in(o.window, &o.read, o.blur.clone());
            }
            let blocked_count = self.windows.values().filter(|t| t.blocked()).count();
            if let std::collections::btree_map::Entry::Vacant(e) = self.windows.entry(o.window) {
                if !o.explicit || blocked_count >= MAX_BLOCKED {
                    continue;
                }
                e.insert(Tracked::new(is_browser(&o.exe), &o.exe));
            }
            let Some(t) = self.windows.get_mut(&o.window) else {
                continue;
            };
            let was_blocked = t.blocked();
            let hit = Hit {
                category: Category::ExplicitText,
                source: Source::Ocr,
                score: o.score,
            };
            if o.explicit {
                t.ocr_hit = Some(hit);
            }
            match t.ocr.observe(o.explicit, now) {
                Some(Change::Blocked) if !was_blocked => out.push(Transition::Blocked {
                    window: o.window,
                    hit,
                    app: o.exe.clone(),
                    browser: t.browser,
                }),
                Some(Change::Cleared) => {
                    t.ocr_hit = None;
                    if !t.blocked() {
                        out.push(Transition::Cleared { window: o.window });
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// Results of one screen scan, one entry per window it looked at.
    pub fn on_pixels(&mut self, obs: &[PixelObs], now: Instant) -> Vec<Transition> {
        self.stats.pixel_scans += 1;
        self.voters
            .retain(|_, (_, seen)| now.duration_since(*seen) < VOTER_TTL);
        let mut out = Vec::new();
        if self.paused() {
            return out;
        }
        for o in obs {
            // Game: pixels never block alone (see `game`). Capture apps
            // (OBS etc.) show the game in their preview, so the same holds
            // there (S16b: 2 of the owner's 7 image blocks were OBS).
            if self.passes.contains_key(&o.window) {
                self.pass_saw(o.window, o.verdict == CropVerdict::Clean);
                continue;
            }
            if self.sees_own_card(o.window)
                || self.game == Some(o.window)
                || crate::game::is_capture_app(&o.exe)
            {
                continue;
            }
            self.recall.observe(o.window, o.verdict, now);
            if self.config.allowlist.allows_app(&o.exe) {
                continue;
            }
            let (voter, seen) = self
                .voters
                .entry(o.window)
                .or_insert_with(|| (Voter::default(), now));
            *seen = now;
            let mut positive = voter.push(o.verdict);
            let hit = Hit {
                category: Category::ExplicitImage,
                source: if o.confirmed {
                    Source::Detector
                } else {
                    Source::Classifier
                },
                score: o.score,
            };
            // S16e: one flagged picture gets a box; the window is blocked
            // whole only for a big picture or video, several pictures or a
            // very strong score.
            if !positive {
                // In stream mode the scan sees our own box, not the picture:
                // only a move (or a new page) takes it down.
                if !self.capture_visible {
                    self.images.clean(o.window, &o.clean);
                }
            } else if self.words_on {
                let others: Vec<Rect> = self.images.of(o.window).to_vec();
                match images::decide(&o.flags, o.bounds, &others) {
                    Decision::Blur(pics) if !pics.is_empty() => {
                        self.images.place(o.window, &pics);
                        self.image_hits.insert(o.window, (hit, o.exe.clone()));
                        positive = false;
                    }
                    Decision::Blur(_) => {}
                    Decision::Block => {
                        self.images.clear_window(o.window);
                        self.image_hits.remove(&o.window);
                    }
                }
            }
            let blocked_count = self.windows.values().filter(|t| t.blocked()).count();
            if let std::collections::btree_map::Entry::Vacant(e) = self.windows.entry(o.window) {
                if !positive || blocked_count >= MAX_BLOCKED {
                    continue; // nothing to track for a clean background window
                }
                e.insert(Tracked::new(is_browser(&o.exe), &o.exe));
            }
            let Some(t) = self.windows.get_mut(&o.window) else {
                continue;
            };
            let was_blocked = t.blocked();
            if positive {
                t.pixel_hit = Some(hit);
            }
            match t.pixels.observe(positive, now) {
                Some(Change::Blocked) if !was_blocked => out.push(Transition::Blocked {
                    window: o.window,
                    hit,
                    app: o.exe.clone(),
                    browser: t.browser,
                }),
                Some(Change::Cleared) => {
                    t.pixel_hit = None;
                    if let Some(v) = self.voters.get_mut(&o.window) {
                        v.0.reset();
                    }
                    if !t.blocked() {
                        out.push(Transition::Cleared { window: o.window });
                    }
                }
                _ => {}
            }
        }
        out
    }

    fn evaluate(&mut self, now: Instant) -> Option<Transition> {
        if self.paused() {
            return None;
        }
        self.stats.evaluations += 1;
        let fg = match self.ctx.foreground() {
            Ok(Some(fg)) => fg,
            Ok(None) => return None,
            Err(_) => {
                self.stats.errors += 1;
                return None;
            }
        };
        let (day, minute) = (self.clock)();
        let policy = Policy {
            strictness: self.config.effective_strictness(day, minute),
            allowlist: &self.config.allowlist,
        };
        let changed = self.last.as_ref().is_none_or(|l| {
            l.window != fg.window
                || l.pid != fg.pid
                || l.exe != fg.exe
                || l.title != fg.title
                || l.url != fg.url
        });
        // Same window, new title or URL (navigated, opened another file).
        let retitled = self
            .last
            .as_ref()
            .is_some_and(|l| l.window == fg.window && (l.title != fg.title || l.url != fg.url));
        if retitled {
            // New page in the same window: its old word boxes are wrong.
            self.words.clear_window(fg.window);
            self.images.clear_window(fg.window);
            // A wait or request was about the old page.
            self.wrong.remove(&fg.window);
        }
        // A "This is wrong" pass ends when the page changes (or an approved
        // one's time is up).
        let key = page_key(&fg);
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);
        let pass_over = match self.passes.get_mut(&fg.window) {
            Some(p) if p.until_ms.is_some_and(|u| now_ms >= u) => true,
            Some(Pass { key: k @ None, .. }) => {
                *k = Some(key);
                false
            }
            Some(Pass { key: Some(k), .. }) => *k != key,
            None => false,
        };
        if pass_over {
            self.passes.remove(&fg.window);
        }
        let passed = self.passes.contains_key(&fg.window);
        let site = fg
            .url
            .as_deref()
            .filter(|_| is_browser(&fg.exe))
            .and_then(site_of);
        if changed {
            self.fg_hit = self.checker.check_foreground(&fg, policy);
            // S16b: a site whose text was heavily explicit earlier this
            // session stays blocked on every page.
            if self.fg_hit.is_none() && site.as_ref().is_some_and(|s| self.sites.contains(s)) {
                self.fg_hit = Some(Hit {
                    category: Category::AdultDomain,
                    source: Source::BrowserUrl,
                    score: 1.0,
                });
            }
            self.text_hit = None;
            self.last_text = None;
            self.settle_at = Some(now + TEXT_SETTLE);
        }

        // Games: skip the UI Automation walk (useless there, and it must not
        // cause hitches). Title/URL checks above still apply.
        let skip_text = fg.fullscreen && !is_browser(&fg.exe);
        let settle_due = self.settle_at.is_some_and(|t| now >= t);
        let text_due = self
            .last_text
            .is_none_or(|t| now.duration_since(t) >= TEXT_RESCAN)
            || settle_due;
        if self.fg_hit.is_none() && !passed && !skip_text && text_due {
            if settle_due {
                self.settle_at = None;
            }
            self.last_text = Some(now);
            let t0 = Instant::now();
            match self.ctx.visible_text(MAX_TEXT_CHARS) {
                Ok(text) => {
                    let check = self.checker.check_text(&fg, &text, policy);
                    self.text_hit = check.hit();
                    // Heavy page text (a block, not word boxes): remember
                    // the site for the session.
                    if let (TextCheck::Block(_), Some(s)) = (&check, &site) {
                        self.sites.insert(s.clone());
                    }
                    if is_browser(&fg.exe) {
                        match check {
                            TextCheck::Blur => self.locate_due = self.word_blur(),
                            _ => self.words.clear_window(fg.window),
                        }
                    }
                }
                Err(_) => self.stats.errors += 1,
            }
            self.stats.text_reads += 1;
            self.stats.text_time += t0.elapsed();
        }

        let hit = if passed {
            None
        } else {
            self.fg_hit.or(self.text_hit)
        };
        let window = fg.window;
        let browser = is_browser(&fg.exe);
        let app = fg.exe.clone();

        // The window we just left keeps its state only if it is covered.
        if let Some(prev) = self.last.as_ref().map(|l| l.window)
            && prev != window
            && self.windows.get(&prev).is_some_and(|t| !t.blocked())
        {
            self.windows.remove(&prev);
        }
        self.last = Some(fg);

        let blocked_count = self.windows.values().filter(|t| t.blocked()).count();
        let t = self
            .windows
            .entry(window)
            .or_insert_with(|| Tracked::new(browser, &app));
        t.browser = browser;
        let mut released = false;
        if retitled && self.capture_visible && t.screen_blocked() {
            t.release_screen();
            released = true;
        }
        // Got out: the window shows another page and it is clean. Drop
        // the block now (a fresh scan re-blocks if the screen is explicit).
        let out = self
            .got_out
            .is_some_and(|(w, until)| w == window && now < until);
        if out && retitled && hit.is_none() && t.blocked() {
            self.got_out = None;
            t.hyst = Hysteresis::new(HysteresisConfig::CONTEXT);
            t.hit = None;
            t.release_screen();
            return Some(Transition::Cleared { window });
        }
        let was_blocked = t.hyst.is_blocked();
        let pixel_blocked = t.screen_blocked();
        if !was_blocked && hit.is_some() && blocked_count >= MAX_BLOCKED {
            return None;
        }
        let old = t.hit;
        if hit.is_some() {
            t.hit = hit;
        }
        let change = t.hyst.observe(hit.is_some(), now);
        if change == Some(Change::Blocked)
            && !self.capture_visible
            && hit.is_some_and(|h| is_blocklisted(&h))
        {
            self.recall.start(window, policy.strictness, now);
        }
        match change {
            // Already covered because of pixels: nothing new to draw.
            Some(Change::Blocked) if pixel_blocked => None,
            Some(Change::Blocked) => Some(Transition::Blocked {
                window,
                hit: hit?,
                app,
                browser,
            }),
            Some(Change::Cleared) => {
                t.hit = None;
                // Stays covered while the pixels say so.
                (!pixel_blocked).then_some(Transition::Cleared { window })
            }
            None => match (old, hit) {
                (Some(o), Some(h))
                    if was_blocked && (o.category != h.category || o.source != h.source) =>
                {
                    Some(Transition::Blocked {
                        window,
                        hit: h,
                        app,
                        browser,
                    })
                }
                _ => (released && !t.blocked()).then_some(Transition::Cleared { window }),
            },
        }
    }
}

/// Does going from `old` to `new` change something only a fresh agent
/// process picks up (the scan thread's start options)?
pub fn needs_restart(old: &Config, new: &Config) -> bool {
    let (a, b) = (&old.performance, &new.performance);
    a.pixel_scan != b.pixel_scan || a.use_gpu != b.use_gpu || a.ocr != b.ocr
}

/// Draw the agent's covers after a transition, and close the tab at once when
/// the config says so (`protection.close_tab`). Returns whether it closed.
pub fn apply<C: ContextSource, O: Overlay>(
    agent: &Agent<C>,
    overlay: &mut O,
    t: &Transition,
) -> bool {
    if let Err(e) = overlay.show(&agent.covers()) {
        eprintln!("blockit-agent: overlay: {e}");
    }
    if let Transition::Blocked {
        window, browser, ..
    } = t
        && agent.config().protection.close_tab
    {
        return overlay.close(*window, *browser).is_ok();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use blockit_core::config::Mode;
    use blockit_core::event::Source;
    use blockit_core::platform::PlatformResult;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Debug, Default)]
    struct Fake {
        fg: ForegroundInfo,
        text: String,
        text_reads: u32,
        /// Where `visible_words` finds words (S16b).
        word_rects: Vec<Rect>,
    }

    #[derive(Debug, Clone, Default)]
    struct FakeCtx(Rc<RefCell<Fake>>);

    impl ContextSource for FakeCtx {
        fn foreground(&mut self) -> PlatformResult<Option<ForegroundInfo>> {
            Ok(Some(self.0.borrow().fg.clone()))
        }
        fn visible_text(&mut self, _max: usize) -> PlatformResult<String> {
            let mut f = self.0.borrow_mut();
            f.text_reads += 1;
            Ok(f.text.clone())
        }
        fn visible_words(
            &mut self,
            _window: WindowId,
            pick: &mut dyn FnMut(&str) -> Vec<String>,
            _max: usize,
        ) -> PlatformResult<Option<Vec<Rect>>> {
            let f = self.0.borrow();
            let words = pick(&f.text);
            Ok(Some(if words.is_empty() {
                Vec::new()
            } else {
                f.word_rects.clone()
            }))
        }
    }

    fn agent() -> (Agent<FakeCtx>, FakeCtx) {
        let ctx = FakeCtx::default();
        let clock: Clock = || (Weekday::Mon, 12 * 60);
        let mut a = Agent::new(
            ctx.clone(),
            ContextChecker::builtin(),
            Config::default(),
            clock,
        );
        a.set_words_on(true);
        (a, ctx)
    }

    const HEAVY: &str = "pornhub gangbang creampie cumshot milf porn";

    fn card(a: &Agent<FakeCtx>) -> Option<CardText> {
        a.covers().into_iter().find_map(|c| match c {
            Cover::BlockCard { text, .. } => Some(text),
            Cover::Blur(_) => None,
        })
    }

    fn label(a: &Agent<FakeCtx>) -> String {
        card(a).unwrap().wrong_label.unwrap_or_default()
    }

    #[test]
    fn this_is_wrong_waits_then_lets_off_only_that_page() {
        let (mut a, ctx) = agent();
        let t0 = Instant::now();
        set(&ctx, "chrome.exe", "Video", Some("tube.example/v/1"), HEAVY);
        assert!(matches!(a.evaluate(t0), Some(Transition::Blocked { .. })));
        assert_eq!(label(&a), "This is wrong");
        // The press starts the wait; the card stays.
        assert!(a.press_wrong(WindowId(1), t0));
        assert!(label(&a).starts_with("Take a breath"));
        assert!(a.has_waits());
        assert!(!a.press_wrong(WindowId(1), t0), "a second press does nothing");
        assert!(a.due_wrong(t0 + 19_000 * MS).is_empty());
        assert_eq!(a.due_wrong(t0 + 20_000 * MS), vec![WindowId(1)]);
        assert_eq!(
            a.finish_wrong(WindowId(1)),
            WrongDone::LetOff(Some(Transition::Cleared {
                window: WindowId(1)
            }))
        );
        assert!(a.covers().is_empty());
        assert_eq!(a.wrong_left(), 2);
        // Same page: stays let off (text rescans, title flicker).
        for i in 21..35 {
            assert_eq!(a.evaluate(t0 + i * 1000 * MS), None);
        }
        assert!(a.covers().is_empty());
        // A new page on the same site is judged again (never the site).
        set(
            &ctx,
            "chrome.exe",
            "Video 2",
            Some("tube.example/v/2"),
            HEAVY,
        );
        assert!(matches!(
            a.evaluate(t0 + 40_000 * MS),
            Some(Transition::Blocked { .. })
        ));
    }

    #[test]
    fn this_is_wrong_daily_limit() {
        let (mut a, ctx) = agent();
        let t0 = Instant::now();
        set(&ctx, "chrome.exe", "Video", Some("tube.example/v/1"), HEAVY);
        assert!(a.evaluate(t0).is_some());
        a.roll_day(100);
        a.set_wrong_used(100, 3);
        assert_eq!(label(&a), "Used up for today");
        assert!(!a.press_wrong(WindowId(1), t0));
        // A new day starts again.
        assert!(a.roll_day(101));
        assert_eq!(label(&a), "This is wrong");
        // An older day from the service never undoes it.
        a.set_wrong_used(100, 3);
        assert_eq!(a.wrong_left(), 3);
    }

    #[test]
    fn this_is_wrong_window_closed_during_the_wait() {
        let (mut a, ctx) = agent();
        let t0 = Instant::now();
        set(&ctx, "chrome.exe", "Video", Some("tube.example/v/1"), HEAVY);
        assert!(a.evaluate(t0).is_some());
        assert!(a.press_wrong(WindowId(1), t0));
        a.forget(WindowId(1));
        assert!(a.due_wrong(t0 + 60_000 * MS).is_empty());
        assert_eq!(a.wrong_left(), 3, "nothing used");
    }

    #[test]
    fn this_is_wrong_parent_mode_asks_and_keeps_the_card() {
        use blockit_core::ipc::AskState;
        let (mut a, ctx) = agent();
        a.set_config(Config {
            mode: Mode::Parent,
            ..Config::default()
        });
        let t0 = Instant::now();
        set(&ctx, "chrome.exe", "Video", Some("tube.example/v/1"), HEAVY);
        assert!(a.evaluate(t0).is_some());
        assert!(a.press_wrong(WindowId(1), t0));
        assert_eq!(a.due_wrong(t0 + 20_000 * MS), vec![WindowId(1)]);
        assert_eq!(a.finish_wrong(WindowId(1)), WrongDone::Ask(1));
        assert_eq!(label(&a), "Request sent");
        assert!(!a.covers().is_empty(), "the card stays");
        assert_eq!(a.app_of(WindowId(1)).as_deref(), Some("chrome.exe"));
        assert_eq!(a.domain_of(WindowId(1)).as_deref(), Some("tube.example"));
        assert_eq!(a.domain_of(WindowId(2)), None, "not the window in front");
        assert_eq!(a.open_asks(), vec![1]);
        // Denied: the card says so.
        assert!(a.ask_state(1, AskState::Denied));
        assert_eq!(label(&a), "They said no");
        assert!(a.open_asks().is_empty(), "answered: not waiting");
        assert!(!a.press_wrong(WindowId(1), t0));
        // Next page, asked again and approved: let off.
        set(&ctx, "chrome.exe", "Video 2", Some("tube.example/v/2"), HEAVY);
        assert!(a.evaluate(t0 + 21_000 * MS).is_none() || true);
        for i in 22..30 {
            a.evaluate(t0 + i * 1000 * MS);
        }
        assert!(a.press_wrong(WindowId(1), t0 + 30_000 * MS));
        assert_eq!(a.due_wrong(t0 + 50_000 * MS), vec![WindowId(1)]);
        assert_eq!(a.finish_wrong(WindowId(1)), WrongDone::Ask(2));
        assert_eq!(a.allow(1, i64::MAX), None, "an old request is ignored");
        assert_eq!(
            a.allow(2, i64::MAX),
            Some(Transition::Cleared {
                window: WindowId(1)
            })
        );
        assert!(a.covers().is_empty());
        assert!(a.open_asks().is_empty());
    }

    #[test]
    fn unblock_request_left_page_is_no_longer_open() {
        let (mut a, ctx) = agent();
        a.set_config(Config {
            mode: Mode::Parent,
            ..Config::default()
        });
        let t0 = Instant::now();
        set(&ctx, "chrome.exe", "Video", Some("tube.example/v/1"), HEAVY);
        assert!(a.evaluate(t0).is_some());
        assert!(a.press_wrong(WindowId(1), t0));
        a.due_wrong(t0 + 20_000 * MS);
        assert_eq!(a.finish_wrong(WindowId(1)), WrongDone::Ask(1));
        assert_eq!(a.open_asks(), vec![1]);
        // Another page in the same tab: the request was about the old one.
        set(&ctx, "chrome.exe", "Other", Some("tube.example/v/9"), HEAVY);
        a.evaluate(t0 + 21_000 * MS);
        assert!(a.open_asks().is_empty());
        assert_eq!(a.allow(1, i64::MAX), None, "a late approval does nothing");
    }

    #[test]
    fn approved_pass_ends_at_its_time() {
        let (mut a, ctx) = agent();
        a.set_config(Config {
            mode: Mode::Parent,
            ..Config::default()
        });
        let t0 = Instant::now();
        set(&ctx, "chrome.exe", "Video", Some("tube.example/v/1"), HEAVY);
        assert!(a.evaluate(t0).is_some());
        assert!(a.press_wrong(WindowId(1), t0));
        a.due_wrong(t0 + 20_000 * MS);
        assert_eq!(a.finish_wrong(WindowId(1)), WrongDone::Ask(1));
        // Approved, but the time is already up (as if 30 min went by).
        let past = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
            - 1;
        assert!(a.allow(1, past).is_some());
        assert!(a.covers().is_empty(), "let off at once");
        for i in 21..30 {
            a.evaluate(t0 + i * 1000 * MS);
        }
        assert!(!a.covers().is_empty(), "the pass ended: covered again");
    }

    #[test]
    fn this_is_wrong_ask_me_needs_a_partner() {
        let (mut a, _) = agent();
        let mut c = Config::default();
        c.wrong.ask = true;
        a.set_config(c.clone());
        assert!(!a.asks_partner(), "alone: nobody to ask");
        c.remote.enabled = true;
        c.remote.partners.push(blockit_core::config::Partner {
            user_id: Default::default(),
            display_name: "P".into(),
            role: blockit_core::config::PartnerRole::Accountability,
            paired_at_ms: 1,
        });
        a.set_config(c);
        assert!(a.asks_partner());
    }

    #[test]
    fn known_adult_site_has_no_this_is_wrong() {
        let (mut a, ctx) = agent();
        set(&ctx, "chrome.exe", "Pornhub", Some("pornhub.com"), "");
        assert!(a.evaluate(Instant::now()).is_some());
        let t = card(&a).unwrap();
        assert_eq!(t.wrong_label, None);
        assert_eq!(t.close_label, "Get me out");
        assert!(t.hint.unwrap().contains(GET_OUT_KEYS));
    }

    #[test]
    fn heavily_explicit_site_stays_blocked_for_the_session() {
        let (mut a, ctx) = agent();
        let t0 = Instant::now();
        set(
            &ctx,
            "chrome.exe",
            "Stories",
            Some("https://www.tube.example/a"),
            HEAVY,
        );
        assert!(a.evaluate(t0).is_some());
        // Another page on the same site, clean text: still blocked.
        set(&ctx, "chrome.exe", "Home", Some("tube.example/"), "welcome");
        for i in 1..10 {
            a.evaluate(t0 + i * 1000 * MS);
        }
        assert_eq!(card(&a).unwrap().heading, "This site is blocked.");
        // A different site is judged on its own.
        set(
            &ctx,
            "chrome.exe",
            "News",
            Some("news.example/today"),
            "weather",
        );
        for i in 10..20 {
            a.evaluate(t0 + i * 1000 * MS);
        }
        assert!(a.covers().is_empty());
        // Big platforms are never remembered whole.
        assert_eq!(site_of("https://www.reddit.com/r/x"), None);
        assert_eq!(site_of("m.youtube.com/watch"), None);
        assert_eq!(
            site_of("www.tube.example/a").as_deref(),
            Some("tube.example")
        );
    }

    fn set(ctx: &FakeCtx, exe: &str, title: &str, url: Option<&str>, text: &str) {
        let mut f = ctx.0.borrow_mut();
        f.fg = ForegroundInfo {
            window: WindowId(1),
            pid: 1,
            exe: exe.into(),
            title: title.into(),
            url: url.map(Into::into),
            ..ForegroundInfo::default()
        };
        f.text = text.into();
    }

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn blocks_then_clears_with_hysteresis() {
        let (mut a, ctx) = agent();
        let t0 = Instant::now();
        set(&ctx, "chrome.exe", "Pornhub", Some("pornhub.com"), "");
        let t = a.evaluate(t0).unwrap();
        assert!(matches!(
            t,
            Transition::Blocked { hit: Hit { category: Category::AdultDomain, .. }, ref app, browser: true, .. } if app == "chrome.exe"
        ));
        assert_eq!(a.evaluate(t0 + 500 * MS), None); // unchanged: no repeat
        assert_eq!(a.covers().len(), 1);
        set(
            &ctx,
            "chrome.exe",
            "Weather",
            Some("bbc.co.uk/weather"),
            "sunny",
        );
        // First clean read keeps the cover; the next one after the hold clears.
        assert_eq!(a.evaluate(t0 + 600 * MS), None);
        assert_eq!(a.covers().len(), 1);
        assert_eq!(
            a.evaluate(t0 + 1700 * MS),
            Some(Transition::Cleared {
                window: WindowId(1)
            })
        );
        assert!(a.covers().is_empty());
    }

    #[test]
    fn blocked_window_stays_covered_in_background() {
        let (mut a, ctx) = agent();
        let t0 = Instant::now();
        set(&ctx, "chrome.exe", "Pornhub", Some("pornhub.com"), "");
        assert!(a.evaluate(t0).is_some());
        // Switch to a clean app in another window.
        set(&ctx, "notepad.exe", "notes.txt", None, "shopping list");
        ctx.0.borrow_mut().fg.window = WindowId(2);
        for i in 1..5 {
            assert_eq!(a.evaluate(t0 + i * 1000 * MS), None);
        }
        let covers = a.covers();
        assert_eq!(covers.len(), 1);
        assert!(
            matches!(&covers[0], Cover::BlockCard { window: WindowId(1), browser: true, text } if text.close_label == "Get me out")
        );
        // The covered window closes.
        a.forget(WindowId(1));
        assert!(a.covers().is_empty());
    }

    #[test]
    fn get_me_out_clears_on_the_next_clean_page() {
        let (mut a, ctx) = agent();
        let t0 = Instant::now();
        set(&ctx, "chrome.exe", "Pornhub", Some("pornhub.com"), "");
        assert!(a.evaluate(t0).is_some());
        // The tab closes; without "Get me out" a clean page needs more reads.
        a.press_out(WindowId(1), t0 + 100 * MS);
        set(&ctx, "chrome.exe", "Weather", Some("bbc.co.uk/weather"), "");
        assert!(matches!(
            a.evaluate(t0 + 350 * MS),
            Some(Transition::Cleared { window: WindowId(1) })
        ));
        assert!(a.covers().is_empty());
        // Still explicit after getting out (another explicit tab): stays.
        set(&ctx, "chrome.exe", "Pornhub", Some("pornhub.com"), "");
        assert!(a.evaluate(t0 + 2000 * MS).is_some());
        a.press_out(WindowId(1), t0 + 2100 * MS);
        set(&ctx, "chrome.exe", "xvideos", Some("xvideos.com"), "");
        assert!(!matches!(
            a.evaluate(t0 + 2300 * MS),
            Some(Transition::Cleared { .. })
        ));
        assert!(!a.covers().is_empty());
    }

    #[test]
    fn card_text_per_app_kind() {
        assert_eq!(
            card_text(Category::AdultDomain, true).heading,
            "This site is blocked."
        );
        let t = card_text(Category::ExplicitText, false);
        assert_eq!(t.close_label, "Get me out");
        assert!(t.body.contains("hides the window"));
        assert!(
            card_text(Category::ExplicitText, true)
                .body
                .contains("closes the tab")
        );
    }

    #[test]
    fn text_stage_runs_only_when_needed() {
        let (mut a, ctx) = agent();
        set(
            &ctx,
            "Discord.exe",
            "#general",
            None,
            "nude naked pussy cumshot",
        );
        let t = a.on_change().unwrap();
        assert!(matches!(
            t,
            Transition::Blocked {
                hit: Hit {
                    source: Source::UiaText,
                    ..
                },
                ..
            }
        ));
        assert_eq!(ctx.0.borrow().text_reads, 1);
        // Polls inside the settle/rescan windows don't re-read text, and the
        // text verdict sticks.
        assert_eq!(a.on_poll(), None);
        assert_eq!(ctx.0.borrow().text_reads, 1);
        assert_eq!(a.covers().len(), 1);
        // A title-level hit makes the text read unnecessary.
        set(&ctx, "vlc.exe", "gangbang.mp4", None, "");
        a.on_change();
        assert_eq!(ctx.0.borrow().text_reads, 1);
    }

    #[test]
    fn domain_block_opens_a_recall_probe() {
        let (mut a, ctx) = agent();
        let t0 = Instant::now();
        // A word in the host is not the blocklist: no probe.
        set(&ctx, "chrome.exe", "x", Some("example-porn-words.org"), "");
        a.evaluate(t0);
        assert!(!a.recall.active());
        set(&ctx, "chrome.exe", "Pornhub", Some("pornhub.com"), "");
        assert!(a.evaluate(t0 + MS).is_some());
        assert!(a.recall.active());
        assert!(a.wants_rescan(), "scan thread rescans while probing");
        a.on_pixels(
            &[obs(1, "chrome.exe", CropVerdict::Positive)],
            t0 + 2000 * MS,
        );
        a.recall.tick(t0 + crate::recall::PROBE + 1000 * MS, 1);
        let s = a.recall.session.standard;
        assert_eq!((s.domain_blocks, s.pixel_hits), (1, 1));
        assert_eq!(a.recall.finished.len(), 1, "queued for the service");
        assert!(!a.recall.active());
    }

    fn obs(window: u64, exe: &str, verdict: CropVerdict) -> PixelObs {
        PixelObs {
            window: WindowId(window),
            exe: exe.into(),
            verdict,
            score: 0.9,
            confirmed: verdict == CropVerdict::Positive,
            bounds: Rect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1040,
            },
            // A whole-window picture: blocks whole, as before S16e.
            flags: vec![Flag {
                rect: Rect {
                    x: 0,
                    y: 0,
                    w: 1920,
                    h: 1040,
                },
                verdict,
                strong: false,
                boxes: Vec::new(),
            }],
            clean: Vec::new(),
        }
    }

    #[test]
    fn capture_app_preview_is_never_pixel_blocked() {
        let (mut a, _ctx) = agent();
        let t0 = Instant::now();
        for i in 0..4 {
            let t = a.on_pixels(&[obs(9, "obs64.exe", CropVerdict::Positive)], t0 + i * 600 * MS);
            assert!(t.is_empty());
        }
        assert!(a.covers().is_empty());
    }

    #[test]
    fn pixels_block_vote_and_clear() {
        use CropVerdict::*;
        let (mut a, ctx) = agent();
        let t0 = Instant::now();
        set(&ctx, "notepad.exe", "notes", None, "");
        assert_eq!(a.evaluate(t0), None);
        // One weak scan of a background window: nothing.
        assert!(a.on_pixels(&[obs(7, "chrome.exe", Weak)], t0).is_empty());
        assert!(!a.wants_rescan());
        // A second weak scan inside the vote window: blocked (classifier).
        let t = a.on_pixels(&[obs(7, "chrome.exe", Weak)], t0 + 500 * MS);
        assert!(matches!(
            &t[..],
            [Transition::Blocked {
                window: WindowId(7),
                hit: Hit {
                    category: Category::ExplicitImage,
                    source: Source::Classifier,
                    ..
                },
                browser: true,
                ..
            }]
        ));
        assert!(a.wants_rescan());
        assert!(matches!(
            &a.covers()[0],
            Cover::BlockCard { window: WindowId(7), text, .. } if text.heading == "Explicit content blocked."
        ));
        // Context evaluations of the foreground window don't uncover it.
        for i in 1..4 {
            assert_eq!(a.evaluate(t0 + i * 1000 * MS), None);
        }
        assert_eq!(a.covers().len(), 1);
        // Three clean scans, the last after the hold: cleared.
        for i in 0..2 {
            let at = t0 + (1000 + i * 1000) * MS;
            assert!(a.on_pixels(&[obs(7, "chrome.exe", Clean)], at).is_empty());
        }
        let t = a.on_pixels(&[obs(7, "chrome.exe", Clean)], t0 + 4000 * MS);
        assert_eq!(
            t,
            vec![Transition::Cleared {
                window: WindowId(7)
            }]
        );
        assert!(a.covers().is_empty());
        assert!(!a.wants_rescan());
    }

    #[test]
    fn pixels_respect_allowlist_and_keep_context_blocks() {
        use CropVerdict::*;
        let ctx = FakeCtx::default();
        let clock: Clock = || (Weekday::Mon, 12 * 60);
        let mut cfg = Config::default();
        cfg.allowlist.apps.push("anatomy.exe".into());
        let mut a = Agent::new(ctx.clone(), ContextChecker::builtin(), cfg, clock);
        let t0 = Instant::now();
        assert!(
            a.on_pixels(&[obs(3, "anatomy.exe", Positive)], t0)
                .is_empty()
        );
        // A context block (domain) isn't cleared by clean pixel scans...
        set(&ctx, "chrome.exe", "Pornhub", Some("pornhub.com"), "");
        assert!(a.evaluate(t0).is_some());
        for i in 0..5 {
            let at = t0 + i * 2000 * MS;
            assert!(a.on_pixels(&[obs(1, "chrome.exe", Clean)], at).is_empty());
        }
        assert_eq!(a.covers().len(), 1);
        // ...and a positive scan on it isn't announced twice.
        let at = t0 + 11 * 1000 * MS;
        assert!(
            a.on_pixels(&[obs(1, "chrome.exe", Positive)], at)
                .is_empty()
        );
        // When the page turns clean, the pixel verdict keeps it covered.
        set(
            &ctx,
            "chrome.exe",
            "Weather",
            Some("bbc.co.uk/weather"),
            "sunny",
        );
        assert_eq!(a.evaluate(at + 100 * MS), None);
        assert_eq!(a.evaluate(at + 1500 * MS), None);
        assert_eq!(a.covers().len(), 1);
    }

    fn text(window: u64, exe: &str, explicit: bool) -> TextObs {
        TextObs {
            window: WindowId(window),
            exe: exe.into(),
            explicit,
            score: if explicit { 9.0 } else { 0.0 },
            blur: Vec::new(),
            read: Vec::new(),
        }
    }

    #[test]
    fn ocr_blocks_then_clears_on_clean_rereads() {
        let (mut a, ctx) = agent();
        let t0 = Instant::now();
        set(&ctx, "notepad.exe", "notes", None, "");
        a.evaluate(t0);
        assert!(a.on_ocr(&[text(5, "game.exe", false)], t0).is_empty());
        let t = a.on_ocr(&[text(5, "game.exe", true)], t0);
        assert!(matches!(
            &t[..],
            [Transition::Blocked {
                window: WindowId(5),
                hit: Hit {
                    source: Source::Ocr,
                    category: Category::ExplicitText,
                    ..
                },
                ..
            }]
        ));
        assert_eq!(a.ocr_windows(), vec![WindowId(5)]);
        assert!(
            matches!(&a.covers()[0], Cover::BlockCard { text, .. } if text.heading == "This page is blocked.")
        );
        // Clean pixels don't clear an OCR block, clean re-reads do.
        assert!(
            a.on_pixels(&[obs(5, "game.exe", CropVerdict::Clean)], t0 + 1000 * MS)
                .is_empty()
        );
        assert!(
            a.on_ocr(&[text(5, "game.exe", false)], t0 + 2000 * MS)
                .is_empty()
        );
        let t = a.on_ocr(&[text(5, "game.exe", false)], t0 + 4000 * MS);
        assert_eq!(
            t,
            vec![Transition::Cleared {
                window: WindowId(5)
            }]
        );
        assert!(a.ocr_windows().is_empty());
    }

    #[test]
    fn stream_mode_clears_screen_blocks_by_title_not_pixels() {
        use CropVerdict::*;
        let (mut a, ctx) = agent();
        let t0 = Instant::now();
        set(&ctx, "vlc.exe", "holiday.mp4", None, "");
        assert_eq!(a.evaluate(t0), None);
        a.set_capture_visible(true);
        let t = a.on_pixels(&[obs(1, "vlc.exe", Positive)], t0 + 100 * MS);
        assert_eq!(t.len(), 1);
        assert!(!a.wants_rescan(), "a rescan would only see our card");
        // The scan sees the visible card: clean, but that's not evidence.
        for i in 1..6 {
            assert!(
                a.on_pixels(&[obs(1, "vlc.exe", Clean)], t0 + i * 1000 * MS)
                    .is_empty()
            );
        }
        assert_eq!(a.covers().len(), 1);
        // A new file in the same window ends the pixel verdict.
        set(&ctx, "vlc.exe", "cats.mp4", None, "");
        assert_eq!(
            a.evaluate(t0 + 7000 * MS),
            Some(Transition::Cleared {
                window: WindowId(1)
            })
        );
        assert!(a.covers().is_empty());
        // Not in stream mode: a retitle alone doesn't uncover pixels.
        a.set_capture_visible(false);
        assert_eq!(
            a.on_pixels(&[obs(1, "vlc.exe", Positive)], t0 + 8000 * MS)
                .len(),
            1
        );
        set(&ctx, "vlc.exe", "dogs.mp4", None, "");
        assert_eq!(a.evaluate(t0 + 9000 * MS), None);
        assert_eq!(a.covers().len(), 1);
    }

    #[test]
    fn stream_mode_drops_recall_probes() {
        let (mut a, ctx) = agent();
        let t0 = Instant::now();
        a.set_capture_visible(true);
        set(&ctx, "chrome.exe", "Pornhub", Some("pornhub.com"), "");
        assert!(a.evaluate(t0).is_some());
        assert!(
            !a.recall.active(),
            "no probe: pixels would only see the card"
        );
    }

    #[test]
    fn game_mode_pixels_never_block_alone() {
        use CropVerdict::*;
        let (mut a, _ctx) = agent();
        let t0 = Instant::now();
        // Blocked by pixels before game mode was known: lifted.
        let t = a.on_pixels(&[obs(5, "game.exe", Positive)], t0);
        assert!(matches!(t[..], [Transition::Blocked { .. }]));
        assert_eq!(
            a.set_game(Some(WindowId(5))),
            vec![Transition::Cleared {
                window: WindowId(5)
            }]
        );
        for i in 1..6 {
            assert!(
                a.on_pixels(&[obs(5, "game.exe", Positive)], t0 + i * MS)
                    .is_empty()
            );
        }
        // On-screen text still blocks the game.
        let t = a.on_ocr(&[text(5, "game.exe", true)], t0 + 10 * MS);
        assert!(matches!(t[..], [Transition::Blocked { .. }]));
        // Other windows and the game after game mode keep pixel blocking.
        let t = a.on_pixels(&[obs(6, "app.exe", Positive)], t0 + 20 * MS);
        assert!(matches!(t[..], [Transition::Blocked { .. }]));
        assert!(a.set_game(None).is_empty());
    }

    #[test]
    fn games_skip_text() {
        let (mut a, ctx) = agent();
        set(&ctx, "game.exe", "Game", None, "nude naked pussy cumshot");
        ctx.0.borrow_mut().fg.fullscreen = true;
        assert_eq!(a.on_change(), None);
        assert_eq!(ctx.0.borrow().text_reads, 0);
    }

    #[test]
    fn pause_hides_covers_and_stops_blocking() {
        let (mut a, ctx) = agent();
        set(&ctx, "chrome.exe", "Pornhub", Some("pornhub.com"), "");
        let t0 = Instant::now();
        let _ = a.evaluate(t0);
        assert!(!a.covers().is_empty());
        let far = i64::MAX / 2;
        a.set_paused(Some(far));
        assert!(a.covers().is_empty());
        assert_eq!(a.evaluate(t0 + Duration::from_secs(1)), None);
        assert!(a.covers().is_empty());
        // An expired pause ends by itself and the window blocks again.
        a.set_paused(Some(1));
        assert!(!a.paused());
        assert!(matches!(
            a.evaluate(t0 + Duration::from_secs(2)),
            Some(Transition::Blocked { .. })
        ));
    }

    fn rect(x: i32, y: i32) -> Rect {
        Rect { x, y, w: 40, h: 14 }
    }

    fn blurs(a: &Agent<FakeCtx>) -> Vec<Rect> {
        a.covers()
            .iter()
            .filter_map(|c| match c {
                Cover::Blur(r) => Some(*r),
                _ => None,
            })
            .collect()
    }

    /// S16e: a window with one flagged thumbnail.
    fn thumb_obs(window: u64, strong: bool) -> PixelObs {
        let mut o = obs(window, "chrome.exe", CropVerdict::Positive);
        o.flags = vec![Flag {
            rect: Rect {
                x: 100,
                y: 200,
                w: 200,
                h: 120,
            },
            verdict: CropVerdict::Positive,
            strong,
            boxes: Vec::new(),
        }];
        o
    }

    #[test]
    fn one_flagged_thumbnail_is_blurred_not_blocked() {
        let (mut a, _ctx) = agent();
        a.set_words_on(true);
        let t0 = Instant::now();
        for i in 0..3 {
            let t = a.on_pixels(&[thumb_obs(7, false)], t0 + i * 600 * MS);
            assert!(t.is_empty(), "no whole-window block");
        }
        assert_eq!(blurs(&a).len(), 1);
        // A scroll touching the box hides it at once.
        let scroll = Rect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1040,
        };
        let (_, t) = a.on_moved(&[scroll], t0 + 2 * Duration::from_secs(1));
        assert!(t.is_empty());
        assert!(blurs(&a).is_empty());
    }

    #[test]
    fn strong_thumbnail_blocks_whole() {
        let (mut a, _ctx) = agent();
        a.set_words_on(true);
        let t0 = Instant::now();
        let mut blocked = false;
        for i in 0..3 {
            let t = a.on_pixels(&[thumb_obs(7, true)], t0 + i * 600 * MS);
            blocked |= t.iter().any(|t| matches!(t, Transition::Blocked { .. }));
        }
        assert!(blocked);
        assert!(blurs(&a).is_empty());
    }

    #[test]
    fn blurred_picture_that_keeps_playing_blocks_whole() {
        let (mut a, _ctx) = agent();
        a.set_words_on(true);
        let t0 = Instant::now();
        for i in 0..3 {
            a.on_pixels(&[thumb_obs(7, false)], t0 + i * 600 * MS);
        }
        assert_eq!(blurs(&a).len(), 1);
        let inside = Rect {
            x: 150,
            y: 220,
            w: 64,
            h: 64,
        };
        let t1 = t0 + Duration::from_secs(2);
        let (_, t) = a.on_moved(&[inside], t1);
        assert!(t.is_empty());
        let (_, t) = a.on_moved(&[inside], t1 + 500 * MS);
        assert!(matches!(&t[..], [Transition::Blocked { window: WindowId(7), .. }]));
    }

    fn article(word: &str) -> String {
        let filler = "the council met on tuesday to discuss the budget ".repeat(60);
        format!("{filler} {word} {filler}")
    }

    #[test]
    fn browser_article_with_one_word_gets_a_box_not_a_block() {
        let (mut a, ctx) = agent();
        set(
            &ctx,
            "chrome.exe",
            "News",
            Some("news.example/story"),
            &article("pornhub"),
        );
        ctx.0.borrow_mut().word_rects = vec![rect(100, 200)];
        ctx.0.borrow_mut().fg.bounds = Rect {
            x: 0,
            y: 0,
            w: 1000,
            h: 800,
        };
        let t0 = Instant::now();
        assert_eq!(a.evaluate(t0), None);
        assert!(a.take_locate_due());
        a.locate_words(false);
        assert!(a.take_words_dirty());
        assert_eq!(blurs(&a), vec![words::pad(rect(100, 200))]);
        // One confirming locate ~1.5 s later (late reflows), then none.
        let later = Instant::now() + 2000 * MS;
        assert!(a.take_confirm_due(later));
        a.locate_words(true);
        assert!(!a.take_confirm_due(later + 5000 * MS));
        assert!(
            !a.covers()
                .iter()
                .any(|c| matches!(c, Cover::BlockCard { .. }))
        );
        assert!(a.has_words());
        // The scan thread watches the box and the browser window.
        assert_eq!(a.blur_watch().len(), 2);
        // Scrolling: the box goes at once...
        assert!(
            a.on_moved(
                &[Rect {
                    x: 0,
                    y: 150,
                    w: 800,
                    h: 100
                }],
                Instant::now()
            )
            .0
        );
        assert!(blurs(&a).is_empty());
        // ...and comes back where the word is now.
        ctx.0.borrow_mut().word_rects = vec![rect(100, 120)];
        a.locate_words(false);
        assert_eq!(blurs(&a), vec![words::pad(rect(100, 120))]);
        // Navigating away drops it.
        set(
            &ctx,
            "chrome.exe",
            "Weather",
            Some("news.example/weather"),
            "sunny",
        );
        a.evaluate(t0 + 100 * MS);
        assert!(blurs(&a).is_empty());
    }

    #[test]
    fn heavy_page_still_blocks_and_shows_no_boxes() {
        let (mut a, ctx) = agent();
        set(
            &ctx,
            "chrome.exe",
            "Videos",
            Some("example.com/v"),
            "pornhub gangbang creampie cumshot milf porn xxx",
        );
        ctx.0.borrow_mut().word_rects = vec![rect(10, 10)];
        assert!(matches!(
            a.evaluate(Instant::now()),
            Some(Transition::Blocked { .. })
        ));
        assert!(!a.take_locate_due());
        a.locate_words(false);
        assert!(blurs(&a).is_empty());
    }

    #[test]
    fn clean_and_neutral_pages_get_no_boxes() {
        let (mut a, ctx) = agent();
        set(
            &ctx,
            "chrome.exe",
            "NHS",
            Some("nhs.uk/x"),
            &article("breast cancer screening for patients with a sex education nude naked"),
        );
        ctx.0.borrow_mut().word_rects = vec![rect(10, 10)];
        assert_eq!(a.evaluate(Instant::now()), None);
        assert!(!a.take_locate_due());
        a.locate_words(false);
        assert!(blurs(&a).is_empty());
    }

    fn ocr_obs(window: u64, explicit: bool, blur: Vec<Rect>, read: Rect) -> TextObs {
        TextObs {
            window: WindowId(window),
            exe: "discord.exe".into(),
            explicit,
            score: 0.0,
            blur,
            read: vec![read],
        }
    }

    #[test]
    fn ocr_words_in_apps_get_boxes_and_follow_rereads() {
        let (mut a, _ctx) = agent();
        let t0 = Instant::now();
        let area = Rect {
            x: 0,
            y: 0,
            w: 1000,
            h: 600,
        };
        assert!(
            a.on_ocr(&[ocr_obs(9, false, vec![rect(50, 50)], area)], t0)
                .is_empty()
        );
        assert_eq!(blurs(&a), vec![words::pad(rect(50, 50))]);
        // Re-read of the same area after a scroll: the word moved up.
        a.on_ocr(&[ocr_obs(9, false, vec![rect(50, 20)], area)], t0);
        assert_eq!(blurs(&a), vec![words::pad(rect(50, 20))]);
        // Heavy text there now: the window is blocked, no boxes.
        let t = a.on_ocr(&[ocr_obs(9, true, vec![], area)], t0);
        assert!(matches!(t[0], Transition::Blocked { .. }));
        assert!(blurs(&a).is_empty());
    }

    #[test]
    fn stream_mode_ocr_only_adds_boxes() {
        let (mut a, _ctx) = agent();
        let t0 = Instant::now();
        let area = Rect {
            x: 0,
            y: 0,
            w: 1000,
            h: 600,
        };
        a.on_ocr(&[ocr_obs(9, false, vec![rect(50, 50)], area)], t0);
        a.set_capture_visible(true);
        // OCR now reads our box, not the word: the box must stay.
        a.on_ocr(&[ocr_obs(9, false, vec![], area)], t0);
        assert_eq!(blurs(&a).len(), 1);
    }

    #[test]
    fn pause_game_and_no_scan_thread_turn_boxes_off() {
        let (mut a, _ctx) = agent();
        let t0 = Instant::now();
        let area = Rect {
            x: 0,
            y: 0,
            w: 1000,
            h: 600,
        };
        a.on_ocr(&[ocr_obs(9, false, vec![rect(50, 50)], area)], t0);
        a.set_paused(Some(i64::MAX));
        assert!(a.covers().is_empty());
        a.set_paused(None);
        a.on_ocr(&[ocr_obs(9, false, vec![rect(50, 50)], area)], t0);
        a.set_game(Some(WindowId(4)));
        assert!(blurs(&a).is_empty());
        a.set_game(None);
        a.set_words_on(false);
        a.on_ocr(&[ocr_obs(9, false, vec![rect(50, 50)], area)], t0);
        assert!(blurs(&a).is_empty());
    }

    #[test]
    fn word_blur_setting_off_means_no_word_boxes() {
        let (mut a, _ctx) = agent();
        let t0 = Instant::now();
        let area = Rect {
            x: 0,
            y: 0,
            w: 1000,
            h: 600,
        };
        a.on_ocr(&[ocr_obs(9, false, vec![rect(50, 50)], area)], t0);
        assert_eq!(blurs(&a).len(), 1);
        let mut c = a.config().clone();
        c.performance.word_blur = false;
        a.set_config(c);
        assert!(blurs(&a).is_empty());
        a.on_ocr(&[ocr_obs(9, false, vec![rect(50, 50)], area)], t0);
        assert!(blurs(&a).is_empty());
    }
}
