//! Event-driven foreground watcher.
//!
//! No busy polling: `SetWinEventHook` tells us when the foreground window
//! changes, and a second hook scoped to the *foreground process only* tells
//! us when its title changes (re-registered on every focus change, so we never
//! receive name-change events from the rest of the system). Events are
//! debounced, then [`Agent::on_change`] runs. A 1 s thread timer drives
//! [`Agent::on_poll`]. Everything runs on one thread with a message loop.
//!
//! The overlay lives on the same thread. Focus, move/size and minimise
//! events ask it to follow window geometry at once (not debounced), so a
//! covered window brought back to the front is never shown uncovered.

use crate::agent::{self, Agent, POLL, Transition};
use crate::win::game::{Facts, on_battery};
use crate::win::ipc::{Link, WM_APP_IPC};
use crate::win::overlay::{WM_APP_GEOMETRY, WM_APP_INPUT, WinOverlay, post_geometry};
use crate::win::pixels::{PixelThread, ScanMsg, WM_APP_PIXELS};
use crate::win::usage::Usage;
use blockit_core::event::{Action, BlockEvent, Category};
use blockit_core::ipc::{AGENT_EXIT_RESTART, AGENT_EXIT_SHUTDOWN, AgentToService, ServiceToAgent};
use blockit_core::platform::{ContextSource, Overlay, OverlayEvent, Rect, WindowId};
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, DispatchMessageW, EVENT_OBJECT_NAMECHANGE, EVENT_SYSTEM_FOREGROUND,
    EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MOVESIZEEND,
    EVENT_SYSTEM_MOVESIZESTART, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId,
    KillTimer, MSG, OBJID_WINDOW, SetTimer, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    WM_HOTKEY, WM_TIMER,
};

const DEBOUNCE_MS: u32 = 200;
/// S16b: re-locate a browser's words once its window has been still this
/// long after a change (scroll)...
const RELOCATE_MS: u32 = 300;
/// ...but at least this often while it keeps changing (a video on the page).
const RELOCATE_MAX_WAIT: Duration = Duration::from_secs(2);
const USAGE_EVERY: Duration = Duration::from_secs(60);

thread_local! {
    static DEBOUNCE: Cell<usize> = const { Cell::new(0) };
    static NAME_HOOK: Cell<Option<HWINEVENTHOOK>> = const { Cell::new(None) };
    static NAME_PID: Cell<u32> = const { Cell::new(0) };
    static EVENTS: Cell<u64> = const { Cell::new(0) };
    static RELOCATE: Cell<usize> = const { Cell::new(0) };
    static RELOCATE_SINCE: Cell<Option<Instant>> = const { Cell::new(None) };
    /// Box rects last drawn (stream mode: our own changes on screen).
    static DRAWN: RefCell<Vec<Rect>> = const { RefCell::new(Vec::new()) };
    static VERBOSE: Cell<bool> = const { Cell::new(false) };
    /// S16b: Ctrl+Alt+Backspace was pressed; acts once the keys are up.
    static GET_OUT_TIMER: Cell<usize> = const { Cell::new(0) };
    static GET_OUT_SINCE: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// S16b: (re)start the browser re-locate timer, unless it has been put off
/// for [`RELOCATE_MAX_WAIT`] already.
fn schedule_relocate() {
    let since = RELOCATE_SINCE.get();
    if RELOCATE.get() != 0 && since.is_some_and(|t| t.elapsed() >= RELOCATE_MAX_WAIT) {
        return;
    }
    if since.is_none() {
        RELOCATE_SINCE.set(Some(Instant::now()));
    }
    // SAFETY: thread timer (no window); replaces the pending one if any.
    let id = unsafe { SetTimer(None, RELOCATE.get(), RELOCATE_MS, None) };
    RELOCATE.set(id);
}

/// S16b: redraw when the word boxes changed and tell the scan thread what
/// to watch. Runs after every event that can change boxes.
fn sync_words<C: ContextSource>(
    agent: &mut Agent<C>,
    overlay: &mut WinOverlay,
    px: Option<&PixelThread>,
) {
    if agent.take_locate_due() {
        agent.locate_words(false);
    } else if agent.take_confirm_due(Instant::now()) {
        agent.locate_words(true);
    }
    let dirty = agent.take_words_dirty();
    if dirty && let Err(e) = overlay.show(&agent.covers()) {
        eprintln!("blockit-agent: overlay: {e}");
    }
    let Some(px) = px else { return };
    use std::sync::atomic::Ordering;
    if let Ok(mut w) = px.shared.blur_watch.lock() {
        *w = agent.blur_watch();
    }
    px.shared
        .blur_on
        .store(agent.has_words(), Ordering::Relaxed);
    if dirty {
        let now: Vec<Rect> = agent
            .covers()
            .iter()
            .filter_map(|c| match c {
                blockit_core::platform::Cover::Blur(r) => Some(*r),
                _ => None,
            })
            .collect();
        if VERBOSE.get() {
            // Counts only: never the words.
            eprintln!("[{}] [blur] {} word boxes", crate::now_ms(), now.len());
        }
        let before = DRAWN.replace(now.clone());
        // Shown or hidden just now: a change there is our own (stream mode).
        let toggled: Vec<Rect> = before
            .iter()
            .filter(|r| !now.contains(r))
            .chain(now.iter().filter(|r| !before.contains(r)))
            .copied()
            .collect();
        if let Ok(mut t) = px.shared.blur_toggled.lock() {
            *t = (Some(Instant::now()), toggled);
        }
    }
}

fn schedule() {
    // SAFETY: thread timer (no window); replaces the pending one if any.
    let id = unsafe { SetTimer(None, DEBOUNCE.get(), DEBOUNCE_MS, None) };
    DEBOUNCE.set(id);
}

/// Watch title changes of `hwnd`'s process only.
fn rehook_names(hwnd: HWND) {
    let mut pid = 0;
    // SAFETY: out-pointer to a local.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == NAME_PID.get() {
        return;
    }
    // SAFETY: hooks are created and removed on this thread.
    unsafe {
        if let Some(h) = NAME_HOOK.take() {
            let _ = UnhookWinEvent(h);
        }
        if pid != 0 {
            let h = SetWinEventHook(
                EVENT_OBJECT_NAMECHANGE,
                EVENT_OBJECT_NAMECHANGE,
                None,
                Some(on_event),
                pid,
                0,
                WINEVENT_OUTOFCONTEXT,
            );
            NAME_HOOK.set((!h.is_invalid()).then_some(h));
        }
    }
    NAME_PID.set(pid);
}

unsafe extern "system" fn on_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    EVENTS.set(EVENTS.get() + 1);
    if (EVENT_SYSTEM_MOVESIZESTART..=EVENT_SYSTEM_MINIMIZEEND).contains(&event) {
        post_geometry();
        return;
    }
    if event == EVENT_OBJECT_NAMECHANGE {
        // Only the top-level foreground window's own title.
        // SAFETY: no arguments.
        let fg = unsafe { GetForegroundWindow() };
        if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 || hwnd != fg {
            return;
        }
    } else if event == EVENT_SYSTEM_FOREGROUND {
        rehook_names(hwnd);
        post_geometry();
    }
    schedule();
}

/// The service link and whether the service started us (`--managed`).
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

/// Apply a transition and report a block to the service. A game blocked in
/// game mode by its title/process is minimised (the card can't be drawn over
/// an exclusive-fullscreen game); a screen-only block isn't
/// ([`crate::game::minimise_blocked_game`]). Returns whether anything changed.
fn handle<C: ContextSource>(
    agent: &mut Agent<C>,
    overlay: &mut WinOverlay,
    t: Option<Transition>,
    game: Option<WindowId>,
    svc: Service<'_>,
) -> bool {
    let Some(t) = t else {
        return false;
    };
    crate::log_transition(&t);
    let closed = agent::apply(agent, overlay, &t);
    if let Transition::Blocked {
        window, hit, app, ..
    } = &t
    {
        if closed {
            crate::log_event(&OverlayEvent::Closed(*window));
        } else if game == Some(*window) {
            if !crate::game::minimise_blocked_game(hit.source) {
                eprintln!(
                    "[{}] game not minimised (screen-only block in game mode)",
                    crate::now_ms()
                );
            } else if overlay.close(*window, false).is_ok() {
                eprintln!(
                    "[{}] game minimised (blocked in game mode)",
                    crate::now_ms()
                );
            }
        }
        // Category, source, action, app and the site's host only: never a
        // title, path or text. (The service sends the host on only with
        // `reporting.include_domains`.)
        if agent.config().improve.share {
            svc.send(AgentToService::Improve(improve_sample(agent, app, *hit, false)));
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
            domain: agent.domain_of(*window),
        }));
    }
    true
}

/// Messages from the service.
fn service_msgs<C: ContextSource>(
    agent: &mut Agent<C>,
    overlay: &mut WinOverlay,
    svc: Service<'_>,
) {
    let Some(link) = svc.link else {
        return;
    };
    for m in link.take_inbox() {
        match m {
            ServiceToAgent::Config(c) => {
                if *agent.config() == *c {
                    continue;
                }
                if agent::needs_restart(agent.config(), &c) {
                    if svc.managed {
                        eprintln!(
                            "[{}] config needs a fresh agent; restarting",
                            crate::now_ms()
                        );
                        std::process::exit(AGENT_EXIT_RESTART as i32);
                    }
                    eprintln!(
                        "[{}] config changes scan options; restart the agent to apply them",
                        crate::now_ms()
                    );
                }
                agent.set_config(*c);
                eprintln!("[{}] config updated by the service", crate::now_ms());
            }
            ServiceToAgent::Shutdown => {
                eprintln!("[{}] service asked us to exit", crate::now_ms());
                // Uninstall or update: the installer must find the tray's
                // exe free too.
                blockit_core::tray::close();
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
                if let Some(t) = agent.on_change() {
                    crate::log_transition(&t);
                    agent::apply(agent, overlay, &t);
                }
            }
            ServiceToAgent::TemporaryAllow { id, until_ms, .. } => {
                // S17c: the partner approved an unblock request.
                match agent.allow(id, until_ms) {
                    Some(t) => {
                        crate::log_transition(&t);
                        agent::apply(agent, overlay, &t);
                    }
                    None => eprintln!(
                        "[{}] approval for request {id}: that card is gone",
                        crate::now_ms()
                    ),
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

/// Game / stream / battery modes from the latest foreground reading.
/// Returns the game window when game mode is on.
fn update_modes<C: ContextSource>(
    agent: &mut Agent<C>,
    overlay: &mut WinOverlay,
    px: Option<&PixelThread>,
    facts: &mut Facts,
) -> Option<WindowId> {
    use crate::game;
    let perf = agent.config().performance.clone();
    let game_win = agent.foreground().and_then(|fg| {
        // Only look the process up when it could matter (fullscreen).
        let recognised = fg.fullscreen && facts.is_game(fg.pid, &perf.games);
        game::game_mode(perf.game_mode, fg.fullscreen, &fg.exe, recognised).then_some(fg.window)
    });
    for t in agent.set_game(game_win) {
        crate::log_transition(&t);
        agent::apply(agent, overlay, &t);
    }
    let visible = game::card_in_capture(perf.card_in_capture, facts.capture_app());
    if let Some(px) = px {
        px.shared
            .stream
            .store(visible, std::sync::atomic::Ordering::Relaxed);
    }
    if visible != !overlay.excludes_from_capture() {
        agent.set_capture_visible(visible);
        overlay.set_exclude_from_capture(!visible);
        eprintln!(
            "[{}] stream mode {}",
            crate::now_ms(),
            if visible {
                "on: card visible to capture"
            } else {
                "off"
            }
        );
    }
    if let Some(px) = px {
        use std::sync::atomic::Ordering;
        if px.shared.game() != game_win {
            eprintln!(
                "[{}] game mode {}",
                crate::now_ms(),
                if game_win.is_some() { "on" } else { "off" }
            );
        }
        px.shared.set_game(game_win);
        let battery = game::battery_mode(perf.battery_mode, on_battery());
        px.shared.battery.store(battery, Ordering::Relaxed);
    }
    game_win
}

fn drain<C: ContextSource>(
    agent: &mut Agent<C>,
    overlay: &mut WinOverlay,
) {
    for ev in overlay.take_events() {
        crate::log_event(&ev);
        match ev {
            OverlayEvent::WindowGone(w) => agent.forget(w),
            OverlayEvent::Struggling(_) => open_support_screen(),
            OverlayEvent::Wrong(w) => {
                // S17c: "Take a breath" first; `wrong_tick` acts after it.
                if agent.press_wrong(w, Instant::now()) {
                    redraw(agent, overlay);
                }
            }
            OverlayEvent::Closed(_) => {}
        }
    }
}

fn redraw<C: ContextSource>(agent: &Agent<C>, overlay: &mut WinOverlay) {
    if let Err(e) = overlay.show(&agent.covers()) {
        eprintln!("blockit-agent: overlay: {e}");
    }
}

/// S17c: once a second. Counts the "Take a breath" waits down and acts on
/// the finished ones; a new local day resets the daily uses.
fn wrong_tick<C: ContextSource>(
    agent: &mut Agent<C>,
    overlay: &mut WinOverlay,
    px: Option<&PixelThread>,
    svc: Service<'_>,
) {
    let new_day = agent.roll_day(crate::win::usage::local_day());
    let waiting = agent.has_waits();
    for w in agent.due_wrong(Instant::now()) {
        this_is_wrong(agent, overlay, w, px, svc);
    }
    if new_day || waiting {
        redraw(agent, overlay);
    }
    // S25: requests whose card went (let off, closed, another page) are
    // withdrawn from the partner's phone by the service.
    let open = agent.open_asks();
    ASKS_SENT.with_borrow_mut(|sent| {
        if *sent != open {
            svc.send(AgentToService::AsksOpen { ids: open.clone() });
            *sent = open;
        }
    });
}

thread_local! {
    /// S25: the open unblock requests last told to the service.
    static ASKS_SENT: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// S16b/S17c: "This is wrong" on a card, after the wait. Counts only go to
/// the service (the app's name, never a title, URL or text). The card is
/// let off (that page or image only), or the partner is asked and the card
/// stays until they approve.
fn this_is_wrong<C: ContextSource>(
    agent: &mut Agent<C>,
    overlay: &mut WinOverlay,
    w: WindowId,
    px: Option<&PixelThread>,
    svc: Service<'_>,
) {
    let ask = agent.asks_partner();
    let app = agent.app_of(w).unwrap_or_default();
    // S16d: read what blocked before the let-off below.
    let reason = agent.reason_of(w);
    // S25: the site goes with a request (the service decides if it leaves).
    let domain = agent.domain_of(w);
    if let Some(hit) = reason {
        if agent.config().improve.share {
            svc.send(AgentToService::Improve(improve_sample(agent, &app, hit, true)));
        }
        if agent.config().dev.enabled {
            dev_grab(agent, px, w, &app, hit, ask);
        }
    }
    svc.send(AgentToService::FalseBlockReport {
        app: app.clone(),
        domain: None,
    });
    match agent.finish_wrong(w) {
        agent::WrongDone::Ask(id) => svc.send(AgentToService::UnblockRequest {
            id,
            app,
            domain,
            category: reason.map_or(Category::ExplicitImage, |h| h.category),
        }),
        agent::WrongDone::LetOff(Some(t)) => crate::log_transition(&t),
        agent::WrongDone::LetOff(None) => {}
    }
    redraw(agent, overlay);
}

/// S16d "Help improve block it.": numbers and the app name only.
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

/// S16d dev mode: ask the scan thread to save this screen (the user said
/// the block is wrong). Nothing is taken without that click.
fn dev_grab<C: ContextSource>(
    agent: &Agent<C>,
    px: Option<&PixelThread>,
    w: WindowId,
    app: &str,
    hit: blockit_detect::context::Hit,
    parent: bool,
) {
    use std::sync::atomic::Ordering::Relaxed;
    let Some(px) = px else {
        eprintln!("[{}] dev frame skipped: no screen scanning", crate::now_ms());
        return;
    };
    // Parent mode keeps the card up; in stream mode capture would see it.
    if parent && px.shared.stream.load(Relaxed) {
        eprintln!("[{}] dev frame skipped: the card is visible to capture", crate::now_ms());
        return;
    }
    let mut r = windows::Win32::Foundation::RECT::default();
    // SAFETY: plain query on a window handle (fails harmlessly if gone).
    if unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(HWND(w.0 as *mut _), &mut r) }.is_err() {
        return;
    }
    let window = Rect {
        x: r.left,
        y: r.top,
        w: (r.right - r.left).max(0) as u32,
        h: (r.bottom - r.top).max(0) as u32,
    };
    let grab = crate::win::pixels::DevGrab {
        at: Instant::now(),
        window,
        meta: blockit_core::dev::DevMeta {
            at_ms: crate::now_ms() as i64,
            app: app.to_owned(),
            source: hit.source,
            category: hit.category,
            score: hit.score.is_finite().then_some(hit.score),
            strictness: agent.strictness(),
            width: 0,
            height: 0,
            window: None,
            crops: Vec::new(),
        },
    };
    if let Ok(mut g) = px.shared.dev_grab.lock() {
        *g = Some(grab);
    }
}

/// S16d: send a saved frame to the service in pipe-sized chunks.
fn send_dev_frame(svc: Service<'_>, plain: &[u8]) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let chunks: Vec<&[u8]> = plain.chunks(blockit_core::dev::DEV_CHUNK).collect();
    let parts = chunks.len() as u32;
    for (i, c) in chunks.into_iter().enumerate() {
        svc.send(AgentToService::DevFrame {
            id,
            part: i as u32,
            parts,
            data: blockit_core::dev::b64_encode(c),
        });
    }
    eprintln!(
        "[{}] dev frame sent ({:.0} KB, {parts} parts)",
        crate::now_ms(),
        plain.len() as f64 / 1024.0
    );
}

/// Ctrl, Alt, Shift, Win or Backspace still held down.
fn keys_held() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_BACK, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    };
    [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN, VK_BACK]
        .iter()
        // SAFETY: plain key state query.
        .any(|k| unsafe { GetAsyncKeyState(k.0 as i32) } as u16 & 0x8000 != 0)
}

/// How long "Get me out" waits for the shortcut's keys to be let go before
/// it minimises instead of closing the tab.
const GET_OUT_WAIT: Duration = Duration::from_millis(1500);

/// S16b: id of the always-works "Get me out" shortcut
/// ([`agent::GET_OUT_KEYS`]).
const GET_OUT_HOTKEY: i32 = 0xB10C;

fn register_get_out() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, VK_BACK,
    };
    // SAFETY: thread hotkey (no window); messages arrive in this thread's
    // queue.
    let ok = unsafe {
        RegisterHotKey(
            None,
            GET_OUT_HOTKEY,
            MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
            VK_BACK.0 as u32,
        )
    };
    if ok.is_err() {
        eprintln!(
            "blockit-agent: couldn't register {} (another app has it)",
            agent::GET_OUT_KEYS
        );
    }
}

/// S15: the card's "I'm struggling" opens the app's calm support screen
/// (`blockit.exe --struggling`, next to the agent). The app tells the
/// service (counted, and partners told if the owner allows it).
fn open_support_screen() {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::HSTRING;
    let Some(app) = std::env::current_exe()
        .ok()
        .map(|e| e.with_file_name("blockit.exe"))
        .filter(|p| p.is_file())
    else {
        eprintln!(
            "[{}] blockit.exe not found next to the agent",
            crate::now_ms()
        );
        return;
    };
    let file = HSTRING::from(app.as_os_str());
    let args = HSTRING::from("--struggling");
    // SAFETY: valid, nul-terminated strings that outlive the call.
    let r = unsafe { ShellExecuteW(None, None, &file, &args, None, SW_SHOWNORMAL) };
    if (r.0 as isize) <= 32 {
        eprintln!(
            "[{}] couldn't open the support screen ({})",
            crate::now_ms(),
            r.0 as isize
        );
    }
}

/// Pixel observations arrived: let the agent vote, then tell the scan
/// thread whether to keep rescanning and at which strictness.
fn pixels<C: ContextSource>(
    agent: &mut Agent<C>,
    overlay: &mut WinOverlay,
    px: &PixelThread,
    svc: Service<'_>,
) {
    let mut changed = false;
    let game = px.shared.game();
    while let Ok(msg) = px.rx.try_recv() {
        let ts = match msg {
            ScanMsg::Pixels(obs) => agent.on_pixels(&obs, Instant::now()),
            ScanMsg::Text(obs) => agent.on_ocr(&obs, Instant::now()),
            ScanMsg::DevFrame(plain) => {
                send_dev_frame(svc, &plain);
                Vec::new()
            }
            ScanMsg::Moved(regions) => {
                // S16e: a blurred picture that keeps changing (a video)
                // blocks its window.
                let (_, blocks) = agent.on_moved(&regions, Instant::now());
                if let Some(w) = agent.browser_watch()
                    && regions.iter().any(|r| crate::words::intersects(*r, w))
                {
                    schedule_relocate();
                }
                blocks
            }
        };
        for t in ts {
            changed |= handle(agent, overlay, Some(t), game, svc);
        }
    }
    sync_pixels(agent, px, changed);
    sync_words(agent, overlay, Some(px));
}

fn sync_pixels<C: ContextSource>(agent: &Agent<C>, px: &PixelThread, changed: bool) {
    use std::sync::atomic::Ordering;
    px.shared.set_strictness(agent.strictness());
    px.shared
        .rescan
        .store(agent.wants_rescan(), Ordering::Relaxed);
    if let Ok(mut w) = px.shared.ocr_windows.lock() {
        w.clear();
        w.extend(agent.ocr_windows().iter().map(|w| w.0));
    }
    if changed {
        px.shared.reset.store(true, Ordering::Relaxed);
    }
}

/// Run the watcher forever on the current thread.
pub fn run<C: ContextSource>(
    agent: &mut Agent<C>,
    overlay: &mut WinOverlay,
    px: Option<&PixelThread>,
    svc: Service<'_>,
    verbose: bool,
) {
    VERBOSE.set(verbose);
    let mut usage = Usage::new();
    let mut last_usage = Instant::now();
    // SAFETY: hook/timer setup on this thread, which runs the message loop.
    unsafe {
        let fg_hook = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(on_event),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        if fg_hook.is_invalid() {
            eprintln!("blockit-agent: SetWinEventHook failed; falling back to polling only");
        }
        // Rare system-wide events (start/end of a drag, minimise/restore).
        let geo_hooks = [
            (EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZEEND),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
        ]
        .map(|(a, b)| {
            SetWinEventHook(
                a,
                b,
                None,
                Some(on_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        });
        rehook_names(GetForegroundWindow());
        register_get_out();
        // S17: the tray icon lives in the user's session too; the agent is
        // what the service starts at sign-in, so it starts the tray.
        if svc.managed
            && let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            blockit_core::tray::ensure(dir, true);
        }
        let poll = SetTimer(None, 0, POLL.as_millis() as u32, None);
        let mut facts = Facts::new();
        let t = agent.on_change();
        let game = update_modes(agent, overlay, px, &mut facts);
        handle(agent, overlay, t, game, svc);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_TIMER {
                let id = msg.wParam.0;
                if id != 0 && id == DEBOUNCE.get() {
                    let _ = KillTimer(None, id);
                    DEBOUNCE.set(0);
                    let t = agent.on_change();
                    let game = update_modes(agent, overlay, px, &mut facts);
                    let changed = handle(agent, overlay, t, game, svc);
                    if let Some(px) = px {
                        sync_pixels(agent, px, changed);
                    }
                    sync_words(agent, overlay, px);
                } else if id != 0 && id == GET_OUT_TIMER.get() {
                    let held = keys_held();
                    let waited = GET_OUT_SINCE.get().is_none_or(|t| t.elapsed() >= GET_OUT_WAIT);
                    if !held || waited {
                        let _ = KillTimer(None, id);
                        GET_OUT_TIMER.set(0);
                        // Still held after the wait: minimise (always works).
                        if overlay.get_out(held).is_none() {
                            eprintln!(
                                "[{}] {} pressed: nothing covered",
                                crate::now_ms(),
                                agent::GET_OUT_KEYS
                            );
                        }
                        drain(agent, overlay);
                    }
                } else if id != 0 && id == RELOCATE.get() {
                    let _ = KillTimer(None, id);
                    RELOCATE.set(0);
                    RELOCATE_SINCE.set(None);
                    agent.locate_words(false);
                    sync_words(agent, overlay, px);
                } else if id == poll {
                    let t = agent.on_poll();
                    let game = update_modes(agent, overlay, px, &mut facts);
                    let changed = handle(agent, overlay, t, game, svc);
                    if let Some(px) = px {
                        sync_pixels(agent, px, changed);
                    }
                    sync_words(agent, overlay, px);
                    if overlay.is_active() {
                        let _ = overlay.refresh();
                    }
                    drain(agent, overlay);
                    wrong_tick(agent, overlay, px, svc);
                    // The inbox too, in case a wake-up message was lost.
                    service_msgs(agent, overlay, svc);
                    for s in std::mem::take(&mut agent.recall.finished) {
                        svc.send(s.message());
                    }
                    if last_usage.elapsed() >= USAGE_EVERY {
                        last_usage = Instant::now();
                        crate::win::cap_log();
                        let u = usage.sample();
                        svc.send(AgentToService::Usage {
                            cpu_ppm: (u.cpu_percent * 10_000.0).round() as u32,
                            rss_kib: (u.rss_mb * 1024.0).round() as u32,
                        });
                        if !verbose {
                            continue;
                        }
                        if let Some(l) = svc.link {
                            eprintln!(
                                "[service] {}",
                                if l.connected() {
                                    "connected"
                                } else {
                                    "not connected"
                                }
                            );
                        }
                        let s = agent.stats;
                        eprintln!(
                            "[usage] cpu {:.3}% rss {:.1} MB private {:.1} MB | evals {} hook events {} text reads {} (avg {:.1} ms) word locates {} (avg {:.1} ms) pixel scans {} errors {}",
                            u.cpu_percent,
                            u.rss_mb,
                            u.private_mb,
                            s.evaluations,
                            EVENTS.get(),
                            s.text_reads,
                            s.text_time.as_secs_f64() * 1000.0 / s.text_reads.max(1) as f64,
                            s.locates,
                            s.locate_time.as_secs_f64() * 1000.0 / s.locates.max(1) as f64,
                            s.pixel_scans,
                            s.errors,
                        );
                        if let Some(px) = px {
                            use std::sync::atomic::Ordering::Relaxed;
                            let st = &px.shared.stats;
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
                        let r = agent.recall.session.standard;
                        if r.domain_blocks > 0 {
                            eprintln!(
                                "[recall] this run, standard: pixels flagged {} of {} domain blocks ({} weak or more)",
                                r.pixel_hits, r.domain_blocks, r.pixel_weak
                            );
                        }
                    }
                }
                continue;
            }
            if msg.hwnd.is_invalid() && msg.message == WM_APP_GEOMETRY {
                let _ = overlay.refresh();
                drain(agent, overlay);
                continue;
            }
            if msg.hwnd.is_invalid() && msg.message == WM_APP_INPUT {
                overlay.handle_input();
                drain(agent, overlay);
                continue;
            }
            if msg.message == WM_HOTKEY && msg.wParam.0 == GET_OUT_HOTKEY as usize {
                // Ctrl+Alt are usually still held: Ctrl+W sent now would
                // reach the browser as Ctrl+Alt+W and do nothing. Act once
                // the keys are up (checked every 30 ms).
                if GET_OUT_TIMER.get() == 0 {
                    GET_OUT_TIMER.set(SetTimer(None, 0, 30, None));
                    GET_OUT_SINCE.set(Some(Instant::now()));
                }
                continue;
            }
            if msg.hwnd.is_invalid() && msg.message == WM_APP_PIXELS {
                if let Some(px) = px {
                    pixels(agent, overlay, px, svc);
                }
                continue;
            }
            if msg.hwnd.is_invalid() && msg.message == WM_APP_IPC {
                service_msgs(agent, overlay, svc);
                continue;
            }
            DispatchMessageW(&msg);
        }
        for h in geo_hooks {
            if !h.is_invalid() {
                let _ = UnhookWinEvent(h);
            }
        }
    }
}

/// `--demo`: show `covers` for `secs` seconds, following geometry and
/// handling clicks, then exit. For checking the overlay by eye.
pub fn demo(overlay: &mut WinOverlay, covers: &[blockit_core::platform::Cover], secs: u32) {
    if let Err(e) = overlay.show(covers) {
        eprintln!("blockit-agent: overlay: {e}");
    }
    // SAFETY: hook/timer setup on this thread, which runs the message loop.
    unsafe {
        let hooks = [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZEEND),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
        ]
        .map(|(a, b)| {
            SetWinEventHook(
                a,
                b,
                None,
                Some(on_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        });
        let end = SetTimer(None, 0, secs.saturating_mul(1000), None);
        let poll = SetTimer(None, 0, POLL.as_millis() as u32, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_TIMER && msg.wParam.0 == end {
                break;
            }
            let geometry = msg.hwnd.is_invalid()
                && (msg.message == WM_APP_GEOMETRY
                    || (msg.message == WM_TIMER && msg.wParam.0 == poll));
            if geometry {
                let _ = overlay.refresh();
            } else if msg.hwnd.is_invalid() && msg.message == WM_APP_INPUT {
                overlay.handle_input();
            } else if msg.message != WM_TIMER {
                DispatchMessageW(&msg);
            }
            for ev in overlay.take_events() {
                crate::log_event(&ev);
            }
        }
        for h in hooks {
            if !h.is_invalid() {
                let _ = UnhookWinEvent(h);
            }
        }
    }
}
