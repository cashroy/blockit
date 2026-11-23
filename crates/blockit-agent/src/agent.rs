//! OS-independent agent logic: decides *when* to run which context stage and
//! tracks the current verdict. The OS layer only calls [`Agent::on_change`]
//! (focus or title changed) and [`Agent::on_poll`] (every [`POLL`]).

use blockit_core::config::{Config, Weekday};
use blockit_core::platform::{ContextSource, ForegroundInfo};
use blockit_detect::context::is_browser;
use blockit_detect::{ContextChecker, Hit, Policy};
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

/// What changed in the verdict after an evaluation.
#[derive(Debug, Clone, PartialEq)]
pub enum Transition {
    Blocked { hit: Hit, app: String },
    Cleared,
}

/// Local weekday + minute of day (for schedules).
pub type Clock = fn() -> (Weekday, u16);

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
    current: Option<Hit>,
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
            current: None,
            stats: Stats::default(),
        }
    }

    /// Focus or title changed (debounced by the OS layer).
    pub fn on_change(&mut self) -> Option<Transition> {
        self.evaluate(Instant::now())
    }

    pub fn on_poll(&mut self) -> Option<Transition> {
        self.evaluate(Instant::now())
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
            l.pid != fg.pid || l.exe != fg.exe || l.title != fg.title || l.url != fg.url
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
        let app = fg.exe.clone();
        self.last = Some(fg);
        let transition = match (self.current, hit) {
            (None, Some(h)) => Some(Transition::Blocked { hit: h, app }),
            (Some(old), Some(h)) if old.category != h.category || old.source != h.source => {
                Some(Transition::Blocked { hit: h, app })
            }
            (Some(_), None) => Some(Transition::Cleared),
            _ => None,
        };
        self.current = hit;
        transition
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blockit_core::event::{Category, Source};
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
            pid: 1,
            exe: exe.into(),
            title: title.into(),
            url: url.map(Into::into),
            ..ForegroundInfo::default()
        };
        f.text = text.into();
    }

    #[test]
    fn blocks_then_clears() {
        let (mut a, ctx) = agent();
        set(&ctx, "chrome.exe", "Pornhub", Some("pornhub.com"), "");
        let t = a.on_change().unwrap();
        assert!(matches!(
            t,
            Transition::Blocked { hit: Hit { category: Category::AdultDomain, .. }, ref app } if app == "chrome.exe"
        ));
        assert_eq!(a.on_poll(), None); // unchanged: no repeat transition
        set(
            &ctx,
            "chrome.exe",
            "Weather",
            Some("bbc.co.uk/weather"),
            "sunny",
        );
        assert_eq!(a.on_change(), Some(Transition::Cleared));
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
        assert!(a.current.is_some());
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
