//! macOS agent loop (S19), the twin of `crate::win::watcher`.
//!
//! One main thread (AppKit needs it for the overlay). The loop sleeps in
//! [`MacOverlay::wait`], so card clicks wake it at once. It checks for a new
//! front app every [`FRONT_EVERY`]. One pid lookup is cheap, and a switch
//! runs [`Agent::on_change`] at once. [`Agent::on_poll`] runs every [`POLL`]
//! (title and URL changes inside an app, pause expiry). Service messages,
//! overlay events and usage reports ride the same loop.
//!
//! Screen scanning runs on its own thread ([`crate::mac::pixels`]); its
//! observations are drained here every turn of the loop, and the loop
//! tells it the strictness, what to re-read, and the game/battery modes.

use crate::agent::{self, Agent, POLL, Transition};
use crate::mac::link::Link;
use crate::mac::menubar::{self, MenuBar};
use crate::mac::overlay::{MacOverlay, front_pid};
use crate::mac::pixels::{PixelThread, ScanMsg};
use crate::mac::usage::Usage;
use blockit_core::event::{Action, BlockEvent, Category};
use blockit_core::ipc::{AGENT_EXIT_RESTART, AGENT_EXIT_SHUTDOWN, AgentToService, ServiceToAgent};
use blockit_core::platform::{ContextSource, Overlay, OverlayEvent, WindowId};
use blockit_detect::context::is_browser;
use std::time::{Duration, Instant};

/// How often to look for a new front app.
const FRONT_EVERY: Duration = Duration::from_millis(150);
/// While a card is up: follow its window and what other apps put over
/// it this often, so switching apps uncovers them almost at once.
const CARD_EVERY: Duration = Duration::from_millis(50);
/// After "Get me out": look at the window again this soon (the tab has
/// closed or the app hidden), then just past the context clear hold
/// (two clean reads, 1 s after the last hit).
const OUT_RECHECK: [Duration; 2] = [Duration::from_millis(250), Duration::from_millis(1100)];
const USAGE_EVERY: Duration = Duration::from_secs(60);
/// S24: how often to look at Screen Recording and Accessibility.
const PERMS_EVERY: Duration = Duration::from_secs(3);
const BATTERY_EVERY: Duration = Duration::from_secs(30);
/// S19b (Windows S16b): re-locate a browser's words once its window has
/// been still this long after a change (a scroll)...
const RELOCATE_AFTER: Duration = Duration::from_millis(300);
/// ...but at least this often while it keeps changing.
const RELOCATE_MAX_WAIT: Duration = Duration::from_secs(2);

/// A pending browser word re-locate: (due, first asked).
type Relocate = Option<(Instant, Instant)>;

fn schedule_relocate(r: &mut Relocate, now: Instant) {
    let since = r.map_or(now, |(_, s)| s);
    if r.is_some() && now.duration_since(since) >= RELOCATE_MAX_WAIT {
        return; // keep the due time: it fires soon
    }
    *r = Some((now + RELOCATE_AFTER, since));
}

/// Word and picture boxes: locate when due, redraw when they changed,
/// and tell the scan thread what to watch.
fn sync_words<C: ContextSource>(
    agent: &mut Agent<C>,
    overlay: &mut MacOverlay,
    px: Option<&PixelThread>,
    relocate: &mut Relocate,
    verbose: bool,
) {
    let now = Instant::now();
    if agent.take_locate_due() {
        agent.locate_words(false);
    } else if relocate.is_some_and(|(due, _)| now >= due) {
        *relocate = None;
        agent.locate_words(false);
    } else if agent.take_confirm_due(now) {
        agent.locate_words(true);
    }
    if agent.take_words_dirty() {
        let covers = agent.covers();
        if verbose {
            // Counts only: never the words.
            let n = covers
                .iter()
                .filter(|c| matches!(c, blockit_core::platform::Cover::Blur(_)))
                .count();
            eprintln!("[{}] [blur] {n} boxes", crate::now_ms());
        }
        if let Err(e) = overlay.show(&covers) {
            eprintln!("blockit-agent: overlay: {e}");
        }
    }
    if let Some(px) = px {
        use std::sync::atomic::Ordering::Relaxed;
        if let Ok(mut w) = px.shared.blur_watch.lock() {
            *w = agent.blur_watch();
        }
        px.shared.blur_on.store(agent.has_words(), Relaxed);
        px.shared
            .covers_up
            .store(!agent.covers().is_empty(), Relaxed);
    }
}

/// The service side, if any (standalone runs have none).
#[derive(Debug, Clone, Copy)]
pub struct Service<'a> {
    pub link: Option<&'a Link>,
    pub managed: bool,
}

impl Service<'_> {
    fn send(&self, m: AgentToService) {
        if let Some(l) = self.link {
            l.send(m);
        }
    }
}

/// Run until the service tells us to exit (or forever, standalone).
pub fn run<C: ContextSource>(
    agent: &mut Agent<C>,
    overlay: &mut MacOverlay,
    svc: Service<'_>,
    px: Option<&PixelThread>,
    verbose: bool,
) -> ! {
    let mut usage = Usage::new();
    let mut last_usage = Instant::now();
    let mut last_perms = Instant::now() - PERMS_EVERY;
    let mut perms_sent = None;
    let mut last_poll = Instant::now();
    let mut modes = Modes::default();
    let mut front = front_pid();
    let mut relocate: Relocate = None;
    let mut rechecks: Vec<Instant> = Vec::new();
    // The menu bar icon (S19b), when there is a service to talk to.
    let mut bar = svc
        .link
        .and_then(|_| objc2::MainThreadMarker::new())
        .map(MenuBar::new);
    let t = agent.on_change();
    handle(agent, overlay, t, svc);
    if let Some(px) = px {
        update_modes(agent, overlay, px, &mut modes);
    }
    loop {
        let _pool = crate::mac::LoopPool::push();
        overlay.wait(if overlay.has_cards() {
            CARD_EVERY
        } else {
            FRONT_EVERY
        });
        if overlay.has_cards()
            && let Err(e) = overlay.refresh()
        {
            eprintln!("blockit-agent: overlay: {e}");
        }
        if rechecks.first().is_some_and(|t| Instant::now() >= *t) {
            rechecks.remove(0);
            let t = agent.on_change();
            handle(agent, overlay, t, svc);
        }
        let now_front = front_pid();
        if now_front != front {
            front = now_front;
            let t = agent.on_change();
            handle(agent, overlay, t, svc);
        }
        if last_poll.elapsed() >= POLL {
            last_poll = Instant::now();
            let t = agent.on_poll();
            handle(agent, overlay, t, svc);
            if let Err(e) = overlay.refresh() {
                eprintln!("blockit-agent: overlay: {e}");
            }
            wrong_tick(agent, overlay, svc);
            if let Some(px) = px {
                update_modes(agent, overlay, px, &mut modes);
            }
        }
        if let Some(px) = px {
            pixels(agent, overlay, px, svc, &mut relocate);
        }
        sync_words(agent, overlay, px, &mut relocate, verbose);
        if drain(agent, overlay, bar.as_mut()) {
            let now = Instant::now();
            rechecks = OUT_RECHECK.iter().map(|d| now + *d).collect();
        }
        service_msgs(agent, overlay, svc);
        if let Some(b) = &mut bar {
            b.tick(menubar::State {
                paused_until_ms: agent.paused_until(),
                service: svc.link.is_some_and(Link::connected),
                phone_only: agent.config().protection.phone_pause_only,
            });
        }
        if last_perms.elapsed() >= PERMS_EVERY {
            last_perms = Instant::now();
            perms_sent = send_permissions(svc, perms_sent);
        }
        if last_usage.elapsed() >= USAGE_EVERY {
            last_usage = Instant::now();
            let u = usage.sample();
            svc.send(AgentToService::Usage {
                cpu_ppm: (u.cpu_percent * 10_000.0) as u32,
                rss_kib: (u.rss_mb * 1024.0) as u32,
            });
            if verbose {
                eprintln!(
                    "[{}] usage: cpu {:.2}% rss {:.1} MB",
                    crate::now_ms(),
                    u.cpu_percent,
                    u.rss_mb
                );
                if let Some(px) = px {
                    use std::sync::atomic::Ordering::Relaxed;
                    let st = &px.shared.stats;
                    // Counts only: never text or pixels.
                    eprintln!(
                        "[scan] classified {} deferred (motion) {} game checks {} ocr passes {} regions {} throttle {} game {} battery {}",
                        st.classified.load(Relaxed),
                        st.deferred.load(Relaxed),
                        st.game_checks.load(Relaxed),
                        st.ocr_passes.load(Relaxed),
                        st.ocr_regions.load(Relaxed),
                        st.throttle.load(Relaxed),
                        px.shared.game().is_some(),
                        px.shared.battery.load(Relaxed),
                    );
                }
            }
        }
    }
}

/// Apply a transition and report a block (category, source, action and app
/// only: never a title, URL or text).
fn handle<C: ContextSource>(
    agent: &mut Agent<C>,
    overlay: &mut MacOverlay,
    t: Option<Transition>,
    svc: Service<'_>,
) {
    let Some(t) = t else { return };
    crate::log_transition(&t);
    let closed = agent::apply(agent, overlay, &t);
    if let Transition::Blocked {
        window, hit, app, ..
    } = &t
    {
        if closed {
            crate::log_event(&OverlayEvent::Closed(*window));
        }
        if agent.config().improve.share {
            svc.send(AgentToService::Improve(improve_sample(
                agent, app, *hit, false,
            )));
        }
        svc.send(AgentToService::Blocked(BlockEvent {
            at_ms: crate::now_ms() as i64,
            category: hit.category,
            source: hit.source,
            action: if closed {
                Action::CloseTab
            } else {
                Action::BlockCard
            },
            app: app.clone(),
            domain: None,
        }));
    }
}

fn service_msgs<C: ContextSource>(
    agent: &mut Agent<C>,
    overlay: &mut MacOverlay,
    svc: Service<'_>,
) {
    let Some(link) = svc.link else { return };
    for m in link.take_inbox() {
        match m {
            ServiceToAgent::Config(c) => {
                if *agent.config() == *c {
                    continue;
                }
                if agent::needs_restart(agent.config(), &c) && svc.managed {
                    eprintln!(
                        "[{}] config needs a fresh agent; restarting",
                        crate::now_ms()
                    );
                    std::process::exit(AGENT_EXIT_RESTART as i32);
                }
                agent.set_config(*c);
                eprintln!("[{}] config updated by the service", crate::now_ms());
            }
            ServiceToAgent::Shutdown => {
                eprintln!("[{}] service asked us to exit", crate::now_ms());
                std::process::exit(AGENT_EXIT_SHUTDOWN as i32);
            }
            ServiceToAgent::Pause { until_ms } => {
                agent.set_paused(Some(until_ms));
                if let Err(e) = overlay.clear() {
                    eprintln!("blockit-agent: overlay: {e}");
                }
                eprintln!(
                    "[{}] filtering paused for {} s",
                    crate::now_ms(),
                    (until_ms - crate::now_ms() as i64).max(0) / 1000
                );
            }
            ServiceToAgent::Resume => {
                agent.set_paused(None);
                eprintln!("[{}] filtering resumed", crate::now_ms());
                let t = agent.on_change();
                handle(agent, overlay, t, svc);
            }
            ServiceToAgent::TemporaryAllow { id, until_ms, .. } => {
                // S17c: the partner approved an unblock request.
                if let Some(t) = agent.allow(id, until_ms) {
                    crate::log_transition(&t);
                    agent::apply(agent, overlay, &t);
                }
            }
            ServiceToAgent::AskState { id, state } => {
                eprintln!("[{}] unblock request {id}: {state:?}", crate::now_ms());
                if agent.ask_state(id, state) {
                    redraw(agent, overlay);
                }
            }
            ServiceToAgent::WrongUsed { day, used } => {
                agent.set_wrong_used(day, used);
                redraw(agent, overlay);
            }
            ServiceToAgent::Welcome { .. } | ServiceToAgent::Ping => {}
        }
    }
}

fn drain<C: ContextSource>(
    agent: &mut Agent<C>,
    overlay: &mut MacOverlay,
    bar: Option<&mut MenuBar>,
) -> bool {
    let mut bar = bar;
    let mut out = false;
    for ev in overlay.take_events() {
        crate::log_event(&ev);
        match ev {
            OverlayEvent::WindowGone(w) => agent.forget(w),
            OverlayEvent::Struggling(_) => match bar.as_deref_mut() {
                Some(b) => b.struggling(true),
                None => eprintln!("[{}] support screen: no service to ask", crate::now_ms()),
            },
            OverlayEvent::Wrong(w) => {
                // S17c: "Take a breath" first; `wrong_tick` acts after it.
                if agent.press_wrong(w, Instant::now()) {
                    redraw(agent, overlay);
                }
            }
            OverlayEvent::Closed(w) => {
                agent.press_out(w, Instant::now());
                out = true;
            }
        }
    }
    out
}

fn redraw<C: ContextSource>(agent: &Agent<C>, overlay: &mut MacOverlay) {
    if let Err(e) = overlay.show(&agent.covers()) {
        eprintln!("blockit-agent: overlay: {e}");
    }
}

/// S17c: once a poll. Counts the "Take a breath" waits down and acts on the
/// finished ones; a new local day resets the daily uses.
/// S24: tell the service (for the app's setup) when Screen Recording or
/// Accessibility changes, and again after each reconnect.
fn send_permissions(
    svc: Service<'_>,
    sent: Option<blockit_core::ipc::Permissions>,
) -> Option<blockit_core::ipc::Permissions> {
    if !svc.link.is_some_and(Link::connected) {
        return None;
    }
    let now = blockit_core::ipc::Permissions {
        screen: blockit_capture::mac::screen_access(),
        accessibility: crate::mac::overlay::accessibility_trusted(),
    };
    if sent != Some(now) {
        svc.send(AgentToService::Permissions(now));
    }
    Some(now)
}

fn wrong_tick<C: ContextSource>(agent: &mut Agent<C>, overlay: &mut MacOverlay, svc: Service<'_>) {
    let new_day = agent.roll_day(blockit_core::clock::local_day());
    let waiting = agent.has_waits();
    for w in agent.due_wrong(Instant::now()) {
        this_is_wrong(agent, w, svc);
    }
    if new_day || waiting {
        redraw(agent, overlay);
    }
}

/// "This is wrong" after its wait: counts and the app name go to the
/// service. The card is let off (that page or image only), or the partner
/// is asked and the card stays.
fn this_is_wrong<C: ContextSource>(agent: &mut Agent<C>, w: WindowId, svc: Service<'_>) {
    let app = agent.app_of(w).unwrap_or_default();
    let reason = agent.reason_of(w);
    if let Some(hit) = reason
        && agent.config().improve.share
    {
        svc.send(AgentToService::Improve(improve_sample(
            agent, &app, hit, true,
        )));
    }
    svc.send(AgentToService::FalseBlockReport {
        app: app.clone(),
        domain: None,
    });
    match agent.finish_wrong(w) {
        agent::WrongDone::Ask(id) => svc.send(AgentToService::UnblockRequest {
            id,
            app,
            domain: None,
            category: reason.map_or(Category::ExplicitImage, |h| h.category),
        }),
        agent::WrongDone::LetOff(Some(t)) => crate::log_transition(&t),
        agent::WrongDone::LetOff(None) => {}
    }
}

fn improve_sample<C: ContextSource>(
    agent: &Agent<C>,
    app: &str,
    hit: blockit_detect::context::Hit,
    wrong: bool,
) -> blockit_core::dev::ImproveSample {
    blockit_core::dev::ImproveSample {
        at_ms: crate::now_ms() as i64,
        app: app.to_owned(),
        source: hit.source,
        category: hit.category,
        score: hit.score.is_finite().then_some(hit.score),
        strictness: agent.strictness(),
        wrong,
    }
}

/// Mode state kept by the loop between polls.
#[derive(Debug, Default)]
struct Modes {
    battery_at: Option<Instant>,
    on_battery: bool,
    /// (pid, is a game) for the last fullscreen app looked up.
    game_pid: Option<(u32, bool)>,
}

/// The executable's full path (game folders are matched on it).
fn exe_path(pid: u32) -> Option<String> {
    let app =
        objc2_app_kit::NSRunningApplication::runningApplicationWithProcessIdentifier(pid as i32)?;
    let url = app.executableURL()?;
    url.path().map(|p| p.to_string())
}

/// Folders of Mac game runtimes the store list in [`crate::game`] can't
/// see: Minecraft runs as a plain `java` from its launcher's folder
/// (lowercase, `\` separators as [`game::norm_path`] makes them).
const MAC_GAME_DIRS: &[&str] = &[
    r"\library\application support\minecraft\runtime\",
    r"\library\application support\prismlauncher\",
    r"\library\application support\multimc\",
    r"\multimc.app\",
    r"\library\application support\atlauncher\",
    r"\library\application support\com.modrinth.theseus\",
    r"\curseforge\minecraft\",
];

/// Is the app in front a game? The shared store-folder rules, Mac
/// launcher folders, or the app declaring itself one (Info.plist
/// `LSApplicationCategoryType` `public.app-category.*-games`, the same
/// signal macOS's own Game Mode uses).
fn is_mac_game(pid: u32, user: &[String]) -> bool {
    use crate::game;
    let Some(path) = exe_path(pid) else {
        return false;
    };
    if game::is_game(&path, &[], user) {
        return true;
    }
    let exe = path.rsplit('/').next().unwrap_or(&path);
    if is_browser(exe) {
        return false;
    }
    let p = game::norm_path(&path);
    MAC_GAME_DIRS.iter().any(|d| p.contains(d)) || declares_game(pid)
}

fn declares_game(pid: u32) -> bool {
    let Some(app) =
        objc2_app_kit::NSRunningApplication::runningApplicationWithProcessIdentifier(pid as i32)
    else {
        return false;
    };
    let Some(url) = app.bundleURL() else {
        return false;
    };
    let Some(bundle) = objc2_foundation::NSBundle::bundleWithURL(&url) else {
        return false;
    };
    let key = objc2_foundation::NSString::from_str("LSApplicationCategoryType");
    bundle
        .objectForInfoDictionaryKey(&key)
        .and_then(|v| v.downcast::<objc2_foundation::NSString>().ok())
        .is_some_and(|c| c.to_string().ends_with("-games"))
}

/// Game and battery modes from the latest foreground reading, plus what
/// the scan thread needs to know about our covers.
fn update_modes<C: ContextSource>(
    agent: &mut Agent<C>,
    overlay: &mut MacOverlay,
    px: &PixelThread,
    modes: &mut Modes,
) {
    use crate::game;
    use std::sync::atomic::Ordering::Relaxed;
    let perf = agent.config().performance.clone();
    let game_win = agent.foreground().and_then(|fg| {
        // Only look the app up when it could matter (fullscreen).
        let recognised = fg.fullscreen && {
            match modes.game_pid {
                Some((pid, g)) if pid == fg.pid => g,
                _ => {
                    let g = is_mac_game(fg.pid, &perf.games);
                    modes.game_pid = Some((fg.pid, g));
                    g
                }
            }
        };
        game::game_mode(perf.game_mode, fg.fullscreen, &fg.exe, recognised).then_some(fg.window)
    });
    for t in agent.set_game(game_win) {
        crate::log_transition(&t);
        agent::apply(agent, overlay, &t);
    }
    if px.shared.game() != game_win {
        eprintln!(
            "[{}] game mode {}",
            crate::now_ms(),
            if game_win.is_some() { "on" } else { "off" }
        );
    }
    px.shared.set_game(game_win);
    if modes
        .battery_at
        .is_none_or(|at| at.elapsed() >= BATTERY_EVERY)
    {
        modes.battery_at = Some(Instant::now());
        modes.on_battery = crate::mac::pixels::on_battery();
    }
    px.shared.battery.store(
        game::battery_mode(perf.battery_mode, modes.on_battery),
        Relaxed,
    );
    px.shared
        .covers_up
        .store(!agent.covers().is_empty(), Relaxed);
}

/// Scan observations arrived: let the agent vote, then tell the scan
/// thread whether to keep rescanning and at which strictness.
fn pixels<C: ContextSource>(
    agent: &mut Agent<C>,
    overlay: &mut MacOverlay,
    px: &PixelThread,
    svc: Service<'_>,
    relocate: &mut Relocate,
) {
    use std::sync::atomic::Ordering::Relaxed;
    let mut changed = false;
    while let Ok(msg) = px.rx.try_recv() {
        let ts = match msg {
            ScanMsg::Pixels(obs) => agent.on_pixels(&obs, Instant::now()),
            ScanMsg::Text(obs) => agent.on_ocr(&obs, Instant::now()),
            ScanMsg::Moved(regions) => {
                // S16e: a blurred picture that keeps changing (a video)
                // blocks its window; a change in the front browser means
                // its words moved: find them again once it is still.
                let now = Instant::now();
                let (_, blocks) = agent.on_moved(&regions, now);
                if let Some(w) = agent.browser_watch()
                    && regions.iter().any(|r| crate::words::intersects(*r, w))
                {
                    schedule_relocate(relocate, now);
                }
                blocks
            }
        };
        for t in ts {
            changed = true;
            handle(agent, overlay, Some(t), svc);
        }
    }
    px.shared.set_strictness(agent.strictness());
    px.shared.rescan.store(agent.wants_rescan(), Relaxed);
    if let Ok(mut w) = px.shared.ocr_windows.lock() {
        w.clear();
        w.extend(agent.ocr_windows().iter().map(|w| w.0));
    }
    if changed {
        px.shared.reset.store(true, Relaxed);
        px.shared
            .covers_up
            .store(!agent.covers().is_empty(), Relaxed);
    }
}
