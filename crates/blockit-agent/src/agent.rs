//! OS-independent agent logic: decides *when* to run which context stage,
//! tracks a verdict per window (with hysteresis) and says what to cover. The
//! OS layer only calls [`Agent::on_change`] (focus or title changed) and
//! [`Agent::on_poll`] (every [`POLL`]), then draws [`Agent::covers`].
//!
//! A blocked window stays covered when you switch away from it; it is only
//! re-judged (and uncovered) once it is in front again and reads clean, or
//! when it closes ([`Agent::forget`]).

use blockit_core::config::{Config, Weekday};
use blockit_core::event::Category;
use blockit_core::platform::{CardText, ContextSource, Cover, ForegroundInfo, Overlay, WindowId};
use blockit_detect::context::is_browser;
use blockit_detect::hysteresis::{Change, Hysteresis, HysteresisConfig};
use blockit_detect::{ContextChecker, Hit, Policy};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// Poll interval: browser URL re-read (SPA navigations don't always change
/// the title) and text rescans.
pub const POLL: Duration = Duration::from_millis(1000);
/// Second text read after a change, once the page has had time to load.
pub const TEXT_SETTLE: Duration = Duration::from_millis(1500);
/// Text rescan while the same window stays in front (scrolling, chat).
pub const TEXT_RESCAN: Duration = Duration::from_secs(10);
/// Cap on UI Automation text per read.
pub const MAX_TEXT_CHARS: usize = 20_000;
/// More covered windows than this are not tracked (each costs two windows).
const MAX_BLOCKED: usize = 16;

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
    hyst: Hysteresis,
    /// Last positive hit (what the card is about).
    hit: Option<Hit>,
    browser: bool,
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
    /// The foreground window plus every blocked window.
    windows: BTreeMap<WindowId, Tracked>,
    /// Counters for `--verbose` / measurements.
    pub stats: Stats,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Stats {
    pub evaluations: u64,
    pub text_reads: u64,
    pub text_time: Duration,
    pub errors: u64,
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
        body: "It looks explicit, so block it. covered it. Close it and carry on. You've got this."
            .into(),
        close_label: if browser { "Close tab" } else { "Hide window" }.into(),
        show_unblock_request: false,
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
            windows: BTreeMap::new(),
            stats: Stats::default(),
        }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Focus or title changed (debounced by the OS layer).
    pub fn on_change(&mut self) -> Option<Transition> {
        self.evaluate(Instant::now())
    }

    pub fn on_poll(&mut self) -> Option<Transition> {
        self.evaluate(Instant::now())
    }

    /// What should be covered right now.
    pub fn covers(&self) -> Vec<Cover> {
        self.windows
            .iter()
            .filter(|(_, t)| t.hyst.is_blocked())
            .filter_map(|(w, t)| {
                let hit = t.hit?;
                Some(Cover::BlockCard {
                    window: *w,
                    browser: t.browser,
                    text: card_text(hit.category, t.browser),
                })
            })
            .collect()
    }

    /// A covered window closed: drop its state.
    pub fn forget(&mut self, window: WindowId) {
        self.windows.remove(&window);
    }

    fn evaluate(&mut self, now: Instant) -> Option<Transition> {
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
        if changed {
            self.fg_hit = self.checker.check_foreground(&fg, policy);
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
        if self.fg_hit.is_none() && !skip_text && text_due {
            if settle_due {
                self.settle_at = None;
            }
            self.last_text = Some(now);
            let t0 = Instant::now();
            match self.ctx.visible_text(MAX_TEXT_CHARS) {
                Ok(text) => self.text_hit = self.checker.check_text(&fg, &text, policy),
                Err(_) => self.stats.errors += 1,
            }
            self.stats.text_reads += 1;
            self.stats.text_time += t0.elapsed();
        }

        let hit = self.fg_hit.or(self.text_hit);
        let window = fg.window;
        let browser = is_browser(&fg.exe);
        let app = fg.exe.clone();

        // The window we just left keeps its state only if it is covered.
        if let Some(prev) = self.last.as_ref().map(|l| l.window)
            && prev != window
            && self
                .windows
                .get(&prev)
                .is_some_and(|t| !t.hyst.is_blocked())
        {
            self.windows.remove(&prev);
        }
        self.last = Some(fg);

        let blocked_count = self
            .windows
            .values()
            .filter(|t| t.hyst.is_blocked())
            .count();
        let t = self.windows.entry(window).or_insert_with(|| Tracked {
            hyst: Hysteresis::new(HysteresisConfig::CONTEXT),
            hit: None,
            browser,
        });
        t.browser = browser;
        let was_blocked = t.hyst.is_blocked();
        if !was_blocked && hit.is_some() && blocked_count >= MAX_BLOCKED {
            return None;
        }
        let old = t.hit;
        if hit.is_some() {
            t.hit = hit;
        }
        match t.hyst.observe(hit.is_some(), now) {
            Some(Change::Blocked) => Some(Transition::Blocked {
                window,
                hit: hit?,
                app,
                browser,
            }),
            Some(Change::Cleared) => {
                t.hit = None;
                Some(Transition::Cleared { window })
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
                _ => None,
            },
        }
    }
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
    use blockit_core::event::Source;
    use blockit_core::platform::PlatformResult;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Debug, Default)]
    struct Fake {
        fg: ForegroundInfo,
        text: String,
        text_reads: u32,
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
    }

    fn agent() -> (Agent<FakeCtx>, FakeCtx) {
        let ctx = FakeCtx::default();
        let clock: Clock = || (Weekday::Mon, 12 * 60);
        let a = Agent::new(
            ctx.clone(),
            ContextChecker::builtin(),
            Config::default(),
            clock,
        );
        (a, ctx)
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
            matches!(&covers[0], Cover::BlockCard { window: WindowId(1), browser: true, text } if text.close_label == "Close tab")
        );
        // The covered window closes.
        a.forget(WindowId(1));
        assert!(a.covers().is_empty());
    }

    #[test]
    fn card_text_per_app_kind() {
        assert_eq!(
            card_text(Category::AdultDomain, true).heading,
            "This site is blocked."
        );
        assert_eq!(
            card_text(Category::ExplicitText, false).close_label,
            "Hide window"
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
    fn games_skip_text() {
        let (mut a, ctx) = agent();
        set(&ctx, "game.exe", "Game", None, "nude naked pussy cumshot");
        ctx.0.borrow_mut().fg.fullscreen = true;
        assert_eq!(a.on_change(), None);
        assert_eq!(ctx.0.borrow().text_reads, 0);
    }
}
