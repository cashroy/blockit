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
use crate::win::overlay::{WM_APP_GEOMETRY, WM_APP_INPUT, WinOverlay, post_geometry};
use crate::win::pixels::{PixelThread, WM_APP_PIXELS};
use crate::win::usage::Usage;
use blockit_core::platform::{ContextSource, Overlay, OverlayEvent};
use std::cell::Cell;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, DispatchMessageW, EVENT_OBJECT_NAMECHANGE, EVENT_SYSTEM_FOREGROUND,
    EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MOVESIZEEND,
    EVENT_SYSTEM_MOVESIZESTART, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId,
    KillTimer, MSG, OBJID_WINDOW, SetTimer, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    WM_TIMER,
};

const DEBOUNCE_MS: u32 = 200;
const USAGE_EVERY: Duration = Duration::from_secs(60);

thread_local! {
    static DEBOUNCE: Cell<usize> = const { Cell::new(0) };
    static NAME_HOOK: Cell<Option<HWINEVENTHOOK>> = const { Cell::new(None) };
    static NAME_PID: Cell<u32> = const { Cell::new(0) };
    static EVENTS: Cell<u64> = const { Cell::new(0) };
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

fn handle<C: ContextSource>(agent: &mut Agent<C>, overlay: &mut WinOverlay, t: Option<Transition>) {
    if let Some(t) = t {
        crate::log_transition(&t);
        if agent::apply(agent, overlay, &t) {
            crate::log_event(&OverlayEvent::Closed(match t {
                Transition::Blocked { window, .. } | Transition::Cleared { window } => window,
            }));
        }
    }
}

fn drain<C: ContextSource>(agent: &mut Agent<C>, overlay: &mut WinOverlay) {
    for ev in overlay.take_events() {
        crate::log_event(&ev);
        if let OverlayEvent::WindowGone(w) = ev {
            agent.forget(w);
        }
    }
}

fn save_recall(c: &blockit_core::stats::RecallCounts) {
    if let Some(p) = crate::recall::default_path()
        && let Err(e) = crate::recall::save(&p, c)
    {
        eprintln!("blockit-agent: recall stats: {e}");
    }
}

/// Pixel observations arrived: let the agent vote, then tell the scan
/// thread whether to keep rescanning and at which strictness.
fn pixels<C: ContextSource>(agent: &mut Agent<C>, overlay: &mut WinOverlay, px: &PixelThread) {
    let mut changed = false;
    while let Ok(obs) = px.rx.try_recv() {
        for t in agent.on_pixels(&obs, Instant::now()) {
            changed = true;
            handle(agent, overlay, Some(t));
        }
    }
    sync_pixels(agent, px, changed);
}

fn sync_pixels<C: ContextSource>(agent: &Agent<C>, px: &PixelThread, changed: bool) {
    use std::sync::atomic::Ordering;
    px.shared.set_strictness(agent.strictness());
    px.shared.rescan.store(agent.wants_rescan(), Ordering::Relaxed);
    if changed {
        px.shared.reset.store(true, Ordering::Relaxed);
    }
}

/// Run the watcher forever on the current thread.
pub fn run<C: ContextSource>(
    agent: &mut Agent<C>,
    overlay: &mut WinOverlay,
    px: Option<&PixelThread>,
    verbose: bool,
) {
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
        let poll = SetTimer(None, 0, POLL.as_millis() as u32, None);
        let t = agent.on_change();
        handle(agent, overlay, t);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_TIMER {
                let id = msg.wParam.0;
                if id != 0 && id == DEBOUNCE.get() {
                    let _ = KillTimer(None, id);
                    DEBOUNCE.set(0);
                    let t = agent.on_change();
                    handle(agent, overlay, t);
                } else if id == poll {
                    let t = agent.on_poll();
                    handle(agent, overlay, t);
                    if let Some(px) = px {
                        sync_pixels(agent, px, false);
                    }
                    if overlay.is_active() {
                        let _ = overlay.refresh();
                    }
                    drain(agent, overlay);
                    if agent.recall.dirty {
                        agent.recall.dirty = false;
                        save_recall(&agent.recall.counts);
                    }
                    if verbose && last_usage.elapsed() >= USAGE_EVERY {
                        last_usage = Instant::now();
                        let u = usage.sample();
                        let s = agent.stats;
                        eprintln!(
                            "[usage] cpu {:.3}% rss {:.1} MB private {:.1} MB | evals {} hook events {} text reads {} (avg {:.1} ms) pixel scans {} errors {}",
                            u.cpu_percent,
                            u.rss_mb,
                            u.private_mb,
                            s.evaluations,
                            EVENTS.get(),
                            s.text_reads,
                            s.text_time.as_secs_f64() * 1000.0 / s.text_reads.max(1) as f64,
                            s.pixel_scans,
                            s.errors,
                        );
                        let r = agent.recall.counts.standard;
                        if r.domain_blocks > 0 {
                            eprintln!(
                                "[recall] standard: pixels flagged {} of {} domain blocks ({} weak or more)",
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
            if msg.hwnd.is_invalid() && msg.message == WM_APP_PIXELS {
                if let Some(px) = px {
                    pixels(agent, overlay, px);
                }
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
