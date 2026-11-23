//! Event-driven foreground watcher.
//!
//! No busy polling: `SetWinEventHook` tells us when the foreground window
//! changes, and a second hook scoped to the *foreground process only* tells
//! us when its title changes (re-registered on every focus change, so we never
//! receive name-change events from the rest of the system). Events are
//! debounced, then [`Agent::on_change`] runs. A 1 s thread timer drives
//! [`Agent::on_poll`]. Everything runs on one thread with a message loop.

use crate::agent::{Agent, POLL, Transition};
use crate::win::usage::Usage;
use blockit_core::platform::ContextSource;
use std::cell::Cell;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, DispatchMessageW, EVENT_OBJECT_NAMECHANGE, EVENT_SYSTEM_FOREGROUND,
    GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, KillTimer, MSG, OBJID_WINDOW,
    SetTimer, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_TIMER,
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
    if event == EVENT_OBJECT_NAMECHANGE {
        // Only the top-level foreground window's own title.
        // SAFETY: no arguments.
        let fg = unsafe { GetForegroundWindow() };
        if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 || hwnd != fg {
            return;
        }
    } else if event == EVENT_SYSTEM_FOREGROUND {
        rehook_names(hwnd);
    }
    schedule();
}

/// Run the watcher forever on the current thread.
pub fn run<C: ContextSource>(agent: &mut Agent<C>, verbose: bool) {
    let report = |t: Option<Transition>| {
        if let Some(t) = t {
            crate::log_transition(&t);
        }
    };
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
        rehook_names(GetForegroundWindow());
        let poll = SetTimer(None, 0, POLL.as_millis() as u32, None);
        report(agent.on_change());

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_TIMER {
                let id = msg.wParam.0;
                if id != 0 && id == DEBOUNCE.get() {
                    let _ = KillTimer(None, id);
                    DEBOUNCE.set(0);
                    report(agent.on_change());
                } else if id == poll {
                    report(agent.on_poll());
                    if verbose && last_usage.elapsed() >= USAGE_EVERY {
                        last_usage = Instant::now();
                        let u = usage.sample();
                        let s = agent.stats;
                        eprintln!(
                            "[usage] cpu {:.3}% rss {:.1} MB | evals {} hook events {} text reads {} (avg {:.1} ms) errors {}",
                            u.cpu_percent,
                            u.rss_mb,
                            s.evaluations,
                            EVENTS.get(),
                            s.text_reads,
                            s.text_time.as_secs_f64() * 1000.0 / s.text_reads.max(1) as f64,
                            s.errors,
                        );
                    }
                }
                continue;
            }
            DispatchMessageW(&msg);
        }
    }
}
