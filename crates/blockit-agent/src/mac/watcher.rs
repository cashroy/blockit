//! macOS agent loop (S19), the twin of `crate::win::watcher`.
//!
//! One main thread (AppKit needs it for the overlay). The loop sleeps in
//! [`MacOverlay::wait`], so card clicks wake it at once. It checks for a new
//! front app every [`FRONT_EVERY`]. One pid lookup is cheap, and a switch
//! runs [`Agent::on_change`] at once. [`Agent::on_poll`] runs every [`POLL`]
//! (title and URL changes inside an app, pause expiry). Service messages,
//! overlay events and usage reports ride the same loop.
//!
//! Screen scanning (SCK + classifier + Vision OCR) joins this loop as a
//! scan thread; until then the agent protects by title, URL and the
//! window's accessibility text (see `docs/ROADMAP.md` "Still open").

use crate::agent::{self, Agent, POLL, Transition};
use crate::mac::link::Link;
use crate::mac::overlay::{MacOverlay, front_pid};
use crate::mac::usage::Usage;
use blockit_core::event::{Action, BlockEvent};
use blockit_core::ipc::{AGENT_EXIT_RESTART, AGENT_EXIT_SHUTDOWN, AgentToService, ServiceToAgent};
use blockit_core::platform::{ContextSource, Overlay, OverlayEvent, WindowId};
use std::time::{Duration, Instant};

/// How often to look for a new front app.
const FRONT_EVERY: Duration = Duration::from_millis(150);
const USAGE_EVERY: Duration = Duration::from_secs(60);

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
    verbose: bool,
) -> ! {
    let mut usage = Usage::new();
    let mut last_usage = Instant::now();
    let mut last_poll = Instant::now();
    let mut front = front_pid();
    let t = agent.on_change();
    handle(agent, overlay, t, svc);
    loop {
        overlay.wait(FRONT_EVERY);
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
        }
        drain(agent, overlay, svc);
        service_msgs(agent, overlay, svc);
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
            ServiceToAgent::TemporaryAllow { .. }
            | ServiceToAgent::Welcome { .. }
            | ServiceToAgent::Ping => {}
        }
    }
}

fn drain<C: ContextSource>(agent: &mut Agent<C>, overlay: &mut MacOverlay, svc: Service<'_>) {
    for ev in overlay.take_events() {
        crate::log_event(&ev);
        match ev {
            OverlayEvent::WindowGone(w) => agent.forget(w),
            OverlayEvent::Struggling(_) => open_support_screen(),
            OverlayEvent::Wrong(w) => this_is_wrong(agent, overlay, w, svc),
            OverlayEvent::Closed(_) => {}
        }
    }
}

/// "This is wrong": counts and the app name go to the service. Self mode
/// lets the card go; parent mode keeps it and asks the parent.
fn this_is_wrong<C: ContextSource>(
    agent: &mut Agent<C>,
    overlay: &mut MacOverlay,
    w: WindowId,
    svc: Service<'_>,
) {
    let parent = agent.config().mode == blockit_core::config::Mode::Parent;
    if parent && agent.was_asked(w) {
        return;
    }
    let app = agent.app_of(w).unwrap_or_default();
    if let Some(hit) = agent.reason_of(w)
        && agent.config().improve.share
    {
        svc.send(AgentToService::Improve(improve_sample(agent, &app, hit, true)));
    }
    svc.send(AgentToService::FalseBlockReport {
        app: app.clone(),
        domain: None,
    });
    if parent {
        svc.send(AgentToService::UnblockRequest {
            app,
            domain: None,
            reason: "false block".into(),
        });
    }
    if let Some(t) = agent.this_is_wrong(w) {
        crate::log_transition(&t);
    }
    if let Err(e) = overlay.show(&agent.covers()) {
        eprintln!("blockit-agent: overlay: {e}");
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

/// The settings app's support screen, once there is a Mac settings app.
fn open_support_screen() {
    let app = "/Applications/block it.app";
    if std::path::Path::new(app).exists() {
        let _ = std::process::Command::new("/usr/bin/open")
            .args(["-a", app, "--args", "--struggling"])
            .spawn();
    } else {
        eprintln!(
            "[{}] support screen: no Mac settings app yet",
            crate::now_ms()
        );
    }
}
