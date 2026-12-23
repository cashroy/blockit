//! macOS settings window (S19d): set or change the block it. password,
//! allow an uninstall, and see the counts. Opened from the menu bar's
//! "Settings…". It lives in the agent (AppKit is already running there for
//! the card and the menu bar), so there is no settings app process and no
//! web view: the window's views exist only while it is open.
//!
//! Every action is one short connection to the service on a request thread
//! ([`super::menubar::exchange`]): the same `UiToService` requests the
//! Windows app sends, checked by the service the same way (the password is
//! hashed and checked there, never here). Once a password exists, the menu
//! bar's Pause asks for it and `uninstall.sh` needs an approval from here.

use super::menubar::{self, MenuTarget, label_in, view};
use crate::mac::overlay::{INK, RED, SOFT, rgb, wordmark};
use blockit_core::clock::local_hhmm;
use blockit_core::crypto::MIN_PASSWORD_LEN;
use blockit_core::ipc::{ServiceToUi, StatsView, Status, UiToService, UninstallProof};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly, sel};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSApplication,
    NSBackingStoreType, NSBox, NSBoxType, NSButton, NSFont, NSPanel, NSPasteboard,
    NSPasteboardTypeString, NSSecureTextField, NSTextField, NSView, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::NSString;
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// Where `uninstall.sh` is installed (see `installer/mac/build-pkg.sh`).
pub const UNINSTALL_CMD: &str = "sudo \"/Library/Application Support/blockit/uninstall.sh\"";

const W: f64 = 440.0;
const PAD: f64 = 24.0;
const GAP: f64 = 8.0;
const FIELD_H: f64 = 24.0;

fn label(
    mtm: MainThreadMarker,
    text: &str,
    size: f64,
    bold: bool,
    color: (f64, f64, f64),
) -> Retained<NSTextField> {
    label_in(mtm, text, size, bold, color, W - 2.0 * PAD)
}

// Button tags (the menu bar's own tags are below 20).
pub const T_SET: isize = 20;
pub const T_CHANGE: isize = 21;
pub const T_ALLOW: isize = 22;
pub const T_COPY: isize = 23;
pub const T_CLOSE: isize = 24;

/// What a request thread sends back.
type Replies = Result<Vec<ServiceToUi>, String>;

/// What a request thread is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Job {
    Load,
    Setup,
    Change,
    Allow,
}

/// Which part of the window a message belongs under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Password,
    Remove,
}

/// A line under a part: an error (red) or a confirmation (ink).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Msg {
    pub part: Part,
    pub text: String,
    pub error: bool,
}

impl Msg {
    fn err(part: Part, text: impl Into<String>) -> Self {
        Self {
            part,
            text: text.into(),
            error: true,
        }
    }
    fn ok(part: Part, text: impl Into<String>) -> Self {
        Self {
            part,
            text: text.into(),
            error: false,
        }
    }
}

/// The new password typed twice: the requests to send, or what's wrong.
/// The service checks the length again (and hashes it); this only saves a
/// round trip and catches a typo in the second box.
pub fn new_password(new: &str, again: &str) -> Result<(), &'static str> {
    if new.is_empty() {
        return Err("Type a new password.");
    }
    if new.chars().count() < MIN_PASSWORD_LEN {
        return Err(TOO_SHORT);
    }
    if new != again {
        return Err("The two new passwords don't match.");
    }
    Ok(())
}

const TOO_SHORT: &str = "Use at least 6 characters.";
const _: () = assert!(MIN_PASSWORD_LEN == 6, "update TOO_SHORT");

pub fn setup_requests(new: &str, again: &str) -> Result<Vec<UiToService>, &'static str> {
    new_password(new, again)?;
    Ok(vec![
        UiToService::SetupPassword {
            password: new.to_owned(),
        },
        UiToService::GetStatus,
    ])
}

pub fn change_requests(
    old: &str,
    new: &str,
    again: &str,
) -> Result<Vec<UiToService>, &'static str> {
    if old.is_empty() {
        return Err("Type your current password.");
    }
    new_password(new, again)?;
    Ok(vec![
        UiToService::ChangePassword {
            old: old.to_owned(),
            new: new.to_owned(),
        },
        UiToService::GetStatus,
    ])
}

pub fn allow_requests(password: &str) -> Result<Vec<UiToService>, &'static str> {
    if password.is_empty() {
        return Err("Type your block it. password.");
    }
    Ok(vec![UiToService::ApproveUninstall {
        proof: UninstallProof::Password {
            password: password.to_owned(),
        },
    }])
}

/// What the window keeps between redraws (no secrets: fields are read
/// when a button is pressed and never stored).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Model {
    pub status: Option<Status>,
    pub stats: Option<StatsView>,
    /// Uninstall allowed until (Unix ms).
    pub approved_until_ms: Option<i64>,
    pub msg: Option<Msg>,
    /// The service couldn't be reached on the last try.
    pub away: Option<String>,
}

impl Model {
    pub fn password_set(&self) -> bool {
        self.status.as_ref().is_some_and(|s| s.password_set)
    }

    /// Take in a finished job's replies.
    pub fn apply(&mut self, job: Job, r: Result<Vec<ServiceToUi>, String>, now_ms: i64) {
        let replies = match r {
            Ok(v) => {
                self.away = None;
                v
            }
            Err(e) => {
                match job {
                    Job::Load => self.away = Some(e),
                    Job::Setup | Job::Change => self.msg = Some(Msg::err(Part::Password, e)),
                    Job::Allow => self.msg = Some(Msg::err(Part::Remove, e)),
                }
                return;
            }
        };
        let part = if job == Job::Allow {
            Part::Remove
        } else {
            Part::Password
        };
        let mut failed = false;
        for reply in replies {
            match reply {
                ServiceToUi::Status(s) => self.status = Some(s),
                ServiceToUi::Stats(s) => self.stats = Some(*s),
                ServiceToUi::UninstallApproved { until_ms } => {
                    self.approved_until_ms = Some(until_ms)
                }
                ServiceToUi::Error { message, .. } => {
                    failed = true;
                    if job != Job::Load {
                        self.msg = Some(Msg::err(part, message));
                    }
                }
                _ => {}
            }
        }
        if failed {
            return;
        }
        self.msg = match job {
            // A refresh keeps the last confirmation.
            Job::Load => self.msg.take(),
            Job::Setup => Some(Msg::ok(
                Part::Password,
                "Password set. Pausing and removing block it. now need it.",
            )),
            Job::Change => Some(Msg::ok(Part::Password, "Password changed.")),
            Job::Allow => None,
        };
        if self.approved_until_ms.is_some_and(|t| t <= now_ms) {
            self.approved_until_ms = None;
        }
    }

    /// The approval still runs (the window shows the command then).
    pub fn approved(&self, now_ms: i64) -> Option<i64> {
        self.approved_until_ms.filter(|t| *t > now_ms)
    }

    /// What the window shows, to skip redraws that change nothing (a
    /// redraw empties the password boxes).
    pub fn shown(&self, now_ms: i64) -> String {
        format!(
            "{}|{}|{:?}|{:?}|{:?}|{:?}",
            self.headline(),
            self.password_set(),
            self.stats.as_ref().map(stats_lines),
            self.approved(now_ms).map(|t| t / 60_000),
            self.away,
            self.msg,
        )
    }

    pub fn headline(&self) -> String {
        if self.away.is_some() {
            return "Service not reachable".into();
        }
        match &self.status {
            None => "Loading\u{2026}".into(),
            Some(s) => match s.paused_until_ms {
                Some(t) => format!("Paused until {}", local_hhmm(t)),
                None => "Protecting".into(),
            },
        }
    }
}

/// "12-day streak (best 20)" and the block counts.
pub fn stats_lines(s: &StatsView) -> (String, String) {
    let days = |n: u32| {
        if n == 1 {
            "1 day".into()
        } else {
            format!("{n} days")
        }
    };
    let streak = if s.streak_days == s.best_days {
        format!("{} without a block. Your best so far.", days(s.streak_days))
    } else {
        format!(
            "{} without a block. Best: {}.",
            days(s.streak_days),
            days(s.best_days)
        )
    };
    let counts = format!(
        "Blocked today {}, this week {}, last 30 days {}.",
        s.today.blocks, s.week.blocks, s.month.blocks
    );
    (streak, counts)
}

/// The settings window and its request thread. Main thread only.
#[derive(Debug)]
pub struct Settings {
    mtm: MainThreadMarker,
    target: Retained<MenuTarget>,
    model: Model,
    win: Option<Win>,
    job: Option<(Job, Receiver<Replies>)>,
    drawn_minute: i64,
}

/// The open window and the views read when a button is pressed.
#[derive(Debug)]
struct Win {
    panel: Retained<NSPanel>,
    fields: Vec<Retained<NSSecureTextField>>,
    remove_field: Option<Retained<NSSecureTextField>>,
    msgs: Vec<(Part, Retained<NSTextField>)>,
}

impl Settings {
    pub fn new(mtm: MainThreadMarker, target: Retained<MenuTarget>) -> Self {
        Self {
            mtm,
            target,
            model: Model::default(),
            win: None,
            job: None,
            drawn_minute: 0,
        }
    }

    pub fn is_open(&self) -> bool {
        self.win.is_some()
    }

    /// Open (or bring forward) the window and load the state.
    pub fn open(&mut self) {
        if let Some(w) = &self.win {
            NSApplication::sharedApplication(self.mtm).activate();
            w.panel.makeKeyAndOrderFront(None);
            self.start(
                Job::Load,
                vec![UiToService::GetStatus, UiToService::GetStats],
            );
            return;
        }
        self.model.msg = None;
        self.redraw();
        self.start(
            Job::Load,
            vec![UiToService::GetStatus, UiToService::GetStats],
        );
    }

    /// Once a loop turn while open: a finished request, a closed window,
    /// the approval running out.
    pub fn tick(&mut self) {
        if self.win.as_ref().is_some_and(|w| !w.panel.isVisible()) {
            // Closed: drop the views (memory back), forget any message.
            self.win = None;
            self.model.msg = None;
        }
        if let Some((job, rx)) = &self.job {
            match rx.try_recv() {
                Ok(r) => {
                    let job = *job;
                    self.job = None;
                    let now = crate::now_ms() as i64;
                    let before = self.model.shown(now);
                    self.model.apply(job, r, now);
                    if self.win.is_some() && (job != Job::Load || self.model.shown(now) != before) {
                        self.redraw();
                    }
                }
                Err(TryRecvError::Disconnected) => self.job = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        // The headline's "Paused until" and the approval end by the clock.
        if self.win.is_some() {
            let minute = crate::now_ms() as i64 / 60_000;
            if minute != self.drawn_minute && self.job.is_none() {
                self.start(
                    Job::Load,
                    vec![UiToService::GetStatus, UiToService::GetStats],
                );
                self.drawn_minute = minute;
            }
        }
    }

    pub fn pressed(&mut self, tag: isize) {
        let Some(w) = &self.win else { return };
        let text = |i: usize| -> String {
            w.fields
                .get(i)
                .map(|f| f.stringValue().to_string())
                .unwrap_or_default()
        };
        match tag {
            T_SET => match setup_requests(&text(0), &text(1)) {
                Ok(r) => self.busy(Job::Setup, Part::Password, r),
                Err(e) => self.say(Part::Password, e, true),
            },
            T_CHANGE => match change_requests(&text(0), &text(1), &text(2)) {
                Ok(r) => self.busy(Job::Change, Part::Password, r),
                Err(e) => self.say(Part::Password, e, true),
            },
            T_ALLOW => {
                let pw = w
                    .remove_field
                    .as_ref()
                    .map(|f| f.stringValue().to_string())
                    .unwrap_or_default();
                match allow_requests(&pw) {
                    Ok(r) => self.busy(Job::Allow, Part::Remove, r),
                    Err(e) => self.say(Part::Remove, e, true),
                }
            }
            T_COPY => {
                let pb = NSPasteboard::generalPasteboard();
                pb.clearContents();
                // SAFETY: extern static from AppKit.
                pb.setString_forType(&NSString::from_str(UNINSTALL_CMD), unsafe {
                    NSPasteboardTypeString
                });
                self.say(Part::Remove, "Copied. Paste it into Terminal.", false);
            }
            T_CLOSE => {
                if let Some(w) = self.win.take() {
                    w.panel.close();
                }
                self.model.msg = None;
            }
            _ => {}
        }
    }

    fn busy(&mut self, job: Job, part: Part, reqs: Vec<UiToService>) {
        if self.job.is_some() {
            return;
        }
        self.say(part, "Checking\u{2026}", false);
        self.start(job, reqs);
    }

    fn start(&mut self, job: Job, reqs: Vec<UiToService>) {
        if self.job.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("settings-request".into())
            .spawn(move || {
                let _ = tx.send(menubar::exchange(&reqs));
            });
        if spawned.is_ok() {
            self.job = Some((job, rx));
        }
    }

    /// Set a part's message line without redrawing (keeps typed text).
    fn say(&mut self, part: Part, text: &str, error: bool) {
        self.model.msg = Some(Msg {
            part,
            text: text.into(),
            error,
        });
        if let Some(w) = &self.win {
            for (p, l) in &w.msgs {
                if *p == part {
                    l.setStringValue(&NSString::from_str(text));
                    l.setTextColor(Some(&rgb(if error { RED } else { INK })));
                } else {
                    l.setStringValue(&NSString::from_str(""));
                }
            }
        }
    }

    /// Build the window's content from the model, in place of the old one
    /// (same top-left corner). Typed fields start empty.
    fn redraw(&mut self) {
        let now_ms = crate::now_ms() as i64;
        self.drawn_minute = now_ms / 60_000;
        let built = build(self.mtm, &self.target, &self.model, now_ms);
        match self.win.take() {
            Some(old) => {
                let f = old.panel.frame();
                let top = CGPoint::new(f.origin.x, f.origin.y + f.size.height);
                old.panel
                    .setContentView(built.panel.contentView().as_deref());
                let size = built.panel.frame().size;
                old.panel.setFrame_display(
                    CGRect::new(CGPoint::new(top.x, top.y - size.height), size),
                    true,
                );
                built.panel.close();
                self.win = Some(Win {
                    panel: old.panel,
                    ..built
                });
            }
            None => {
                built.panel.center();
                NSApplication::sharedApplication(self.mtm).activate();
                built.panel.makeKeyAndOrderFront(None);
                self.win = Some(built);
            }
        }
        if let Some(w) = &self.win
            && let Some(f) = w.fields.first().or(w.remove_field.as_ref())
        {
            w.panel.makeFirstResponder(Some(f));
        }
    }
}

/// One line of the layout, top to bottom.
enum Item {
    View(Retained<NSView>, f64),
    Field(Retained<NSSecureTextField>),
    Buttons(Vec<Retained<NSButton>>),
    Rule,
    Space(f64),
}

fn build(mtm: MainThreadMarker, target: &MenuTarget, m: &Model, now_ms: i64) -> Win {
    let inner = W - 2.0 * PAD;
    let mut items: Vec<Item> = Vec::new();
    let mut fields = Vec::new();
    let mut remove_field = None;
    let mut msgs = Vec::new();
    let text =
        |t: &str, size: f64, bold: bool, c| Item::View(view(label(mtm, t, size, bold, c)), 0.0);
    let field = |placeholder: &str| {
        let f = NSSecureTextField::initWithFrame(
            NSSecureTextField::alloc(mtm),
            CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(inner, FIELD_H)),
        );
        f.setPlaceholderString(Some(&NSString::from_str(placeholder)));
        f
    };
    let button = |title: &str, tag: isize, primary: bool| {
        // SAFETY: `target` is our MenuTarget, `button:` its action.
        let b = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str(title),
                Some(target),
                Some(sel!(button:)),
                mtm,
            )
        };
        b.setTag(tag);
        if primary {
            b.setBezelColor(Some(&rgb(RED)));
        }
        b
    };
    let mut msg_line = |part: Part, items: &mut Vec<Item>| {
        let (t, c) = match &m.msg {
            Some(x) if x.part == part => (x.text.as_str(), if x.error { RED } else { INK }),
            _ => (" ", INK),
        };
        let l = label(mtm, t, 12.0, false, c);
        msgs.push((part, l.clone()));
        items.push(Item::View(view(l), 0.0));
    };

    items.push(Item::View(view(wordmark(18.0, mtm)), 0.0));
    items.push(text("Settings", 12.0, true, RED));
    items.push(text(&m.headline(), 22.0, true, INK));
    if let Some(why) = &m.away {
        items.push(text(why, 12.0, false, SOFT));
    } else if m.status.is_some() && !m.password_set() {
        items.push(text(
            "No password yet: anyone at this Mac can pause block it. from the menu bar \
             or remove it. Set one below.",
            12.0,
            false,
            RED,
        ));
    }

    // Counts.
    if let Some(s) = &m.stats {
        items.push(Item::Rule);
        items.push(text("Your progress", 15.0, true, INK));
        let (streak, counts) = stats_lines(s);
        items.push(text(&streak, 13.0, false, INK));
        items.push(text(&counts, 13.0, false, INK));
        items.push(text(
            "Counts only. They never leave this Mac.",
            11.0,
            false,
            SOFT,
        ));
    }

    // Password.
    if m.status.is_some() {
        items.push(Item::Rule);
        if m.password_set() {
            items.push(text("Change password", 15.0, true, INK));
            for p in ["Current password", "New password", "New password again"] {
                let f = field(p);
                fields.push(f.clone());
                items.push(Item::Field(f));
            }
            msg_line(Part::Password, &mut items);
            items.push(Item::Buttons(vec![button(
                "Change password",
                T_CHANGE,
                true,
            )]));
        } else {
            items.push(text("Set a password", 15.0, true, INK));
            items.push(text(
                "Pausing and removing block it. will need it. Pick one you'll remember \
                 (at least 6 characters): on the Mac there is no partner reset yet.",
                12.0,
                false,
                SOFT,
            ));
            for p in ["New password", "New password again"] {
                let f = field(p);
                fields.push(f.clone());
                items.push(Item::Field(f));
            }
            msg_line(Part::Password, &mut items);
            items.push(Item::Buttons(vec![button("Set password", T_SET, true)]));
        }

        // Removing it.
        items.push(Item::Rule);
        items.push(text("Remove block it.", 15.0, true, INK));
        let approved = m.approved(now_ms);
        let body = match (m.password_set(), approved) {
            (_, Some(t)) => format!(
                "Removal is allowed until {}. Run this in Terminal before then:",
                local_hhmm(t)
            ),
            (true, None) => "Type your password to allow removal for 10 minutes. Then run \
                             this in Terminal:"
                .to_owned(),
            (false, None) => "With no password set, removal needs no approval. Run this in \
                              Terminal:"
                .to_owned(),
        };
        items.push(text(&body, 12.0, false, SOFT));
        let cmd = label(mtm, UNINSTALL_CMD, 11.0, false, INK);
        cmd.setFont(Some(&NSFont::monospacedSystemFontOfSize_weight(11.0, 0.0)));
        cmd.setSelectable(true);
        items.push(Item::View(view(cmd), 0.0));
        let mut row = vec![button("Copy command", T_COPY, false)];
        if m.password_set() && approved.is_none() {
            let f = field("Password");
            remove_field = Some(f.clone());
            items.push(Item::Field(f));
            row.push(button("Allow removal", T_ALLOW, true));
        }
        msg_line(Part::Remove, &mut items);
        items.push(Item::Buttons(row));
    }
    items.push(Item::Space(GAP));
    items.push(Item::Buttons(vec![{
        let b = button("Close", T_CLOSE, false);
        b.setKeyEquivalent(&NSString::from_str("\u{1b}"));
        b
    }]));

    // Measure, then place top-down.
    let height = |it: &Item| -> f64 {
        match it {
            Item::View(v, _) => v.fittingSize().height.ceil(),
            Item::Field(_) => FIELD_H,
            Item::Buttons(b) => b.iter().map(|b| b.fittingSize().height).fold(0.0, f64::max),
            Item::Rule => 9.0,
            Item::Space(h) => *h,
        }
    };
    let total = PAD + items.iter().map(|i| height(i) + GAP).sum::<f64>() - GAP + PAD;
    let size = CGSize::new(W, total.ceil());
    let content = NSView::initWithFrame(
        NSView::alloc(mtm),
        CGRect::new(CGPoint::new(0.0, 0.0), size),
    );
    let mut y = size.height - PAD;
    for it in &items {
        let h = height(it);
        y -= h;
        match it {
            Item::View(v, _) => {
                v.setFrame(CGRect::new(CGPoint::new(PAD, y), CGSize::new(inner, h)));
                content.addSubview(v);
            }
            Item::Field(f) => {
                f.setFrame(CGRect::new(CGPoint::new(PAD, y), CGSize::new(inner, h)));
                content.addSubview(f);
            }
            Item::Buttons(bs) => {
                let mut x = W - PAD;
                for b in bs.iter().rev() {
                    let w = b.fittingSize().width.max(96.0);
                    x -= w;
                    b.setFrame(CGRect::new(CGPoint::new(x, y), CGSize::new(w, h)));
                    content.addSubview(b);
                    x -= 8.0;
                }
            }
            Item::Rule => {
                let r = NSBox::initWithFrame(
                    NSBox::alloc(mtm),
                    CGRect::new(CGPoint::new(PAD, y + 4.0), CGSize::new(inner, 1.0)),
                );
                r.setBoxType(NSBoxType::Separator);
                content.addSubview(&r);
            }
            Item::Space(_) => {}
        }
        y -= GAP;
    }
    // Enter presses the first primary button (the password part's).
    if let Some(Item::Buttons(bs)) = items.iter().find(|i| matches!(i, Item::Buttons(_))) {
        bs.last()
            .filter(|b| b.tag() != T_COPY && b.tag() != T_CLOSE)
            .inspect(|b| b.setKeyEquivalent(&NSString::from_str("\r")));
    }

    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        CGRect::new(CGPoint::new(0.0, 0.0), size),
        NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable,
        NSBackingStoreType::Buffered,
        true,
    );
    panel.setTitle(&NSString::from_str("block it. Settings"));
    panel.setHidesOnDeactivate(false);
    // SAFETY: extern static from AppKit.
    let aqua = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameAqua });
    panel.setAppearance(aqua.as_deref());
    // SAFETY: we keep our own Retained; AppKit must not free on close.
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setContentView(Some(&content));
    Win {
        panel,
        fields,
        remove_field,
        msgs,
    }
}

/// Dev: `--settings-png DIR` draws the window in its main states into PNG
/// files (the window's own pixels, offscreen: never the screen) to check
/// the layout without opening it.
pub fn render_png(dir: &std::path::Path) -> std::io::Result<()> {
    let Some(mtm) = MainThreadMarker::new() else {
        return Err(std::io::Error::other("not on the main thread"));
    };
    let _app = NSApplication::sharedApplication(mtm);
    let target = MenuTarget::new(mtm);
    let now = crate::now_ms() as i64;
    let status = |password_set| Status {
        protecting: true,
        paused_until_ms: None,
        effective_strictness: blockit_core::config::Strictness::Standard,
        password_set,
        unlocked: false,
        paired: false,
        agents_connected: 1,
        pause_phone_only: false,
        permissions: None,
        update_ask: None,
    };
    let stats = StatsView {
        streak_days: 12,
        best_days: 20,
        ..StatsView::default()
    };
    let samples = [
        (
            "no-password",
            Model {
                status: Some(status(false)),
                stats: Some(stats.clone()),
                ..Model::default()
            },
        ),
        (
            "password",
            Model {
                status: Some(status(true)),
                stats: Some(stats.clone()),
                msg: Some(Msg::err(Part::Password, "That password isn't right.")),
                ..Model::default()
            },
        ),
        (
            "approved",
            Model {
                status: Some(status(true)),
                stats: Some(stats),
                approved_until_ms: Some(now + 600_000),
                ..Model::default()
            },
        ),
        (
            "away",
            Model {
                away: Some("block it.'s background service isn't reachable.".into()),
                ..Model::default()
            },
        ),
    ];
    std::fs::create_dir_all(dir)?;
    let mut views: Vec<(&str, Retained<NSView>)> = samples
        .into_iter()
        .filter_map(|(name, m)| Some((name, build(mtm, &target, &m, now).panel.contentView()?)))
        .collect();
    views.push(("accessibility", menubar::accessibility_view(mtm, &target)));
    for (name, v) in views {
        let r = v.bounds();
        let Some(rep) = v.bitmapImageRepForCachingDisplayInRect(r) else {
            continue;
        };
        v.cacheDisplayInRect_toBitmapImageRep(r, &rep);
        let props = objc2_foundation::NSDictionary::new();
        // SAFETY: an empty properties dictionary is valid for PNG.
        let Some(png) = (unsafe {
            rep.representationUsingType_properties(
                objc2_app_kit::NSBitmapImageFileType::PNG,
                &props,
            )
        }) else {
            continue;
        };
        let path = dir.join(format!("settings-{name}.png"));
        std::fs::write(&path, png.to_vec())?;
        println!("{}", path.display());
    }
    Ok(())
}

/// Dev: `--settings-hold SECS` measures what the open window costs: the
/// card and menu bar fonts are loaded first (as in the running agent),
/// then the process waits, opens the window (off screen, with its backing
/// store) and waits again, for `footprint -p` in each wait.
pub fn hold(secs: u64) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let target = MenuTarget::new(mtm);
    let _warm = menubar::accessibility_view(mtm, &target);
    let wait = |what: &str| {
        println!("{what} (pid {})", std::process::id());
        let until = std::time::Instant::now() + std::time::Duration::from_secs(secs);
        while std::time::Instant::now() < until {
            let _pool = crate::mac::LoopPool::push();
            // Let AppKit draw.
            // SAFETY: plain run-loop turn on the main thread.
            unsafe {
                let _ = app.nextEventMatchingMask_untilDate_inMode_dequeue(
                    objc2_app_kit::NSEventMask::Any,
                    Some(&objc2_foundation::NSDate::dateWithTimeIntervalSinceNow(0.2)),
                    objc2_foundation::NSDefaultRunLoopMode,
                    true,
                );
            }
        }
    };
    wait("before");
    let m = Model {
        status: Some(Status {
            protecting: true,
            paused_until_ms: None,
            effective_strictness: blockit_core::config::Strictness::Standard,
            password_set: true,
            unlocked: false,
            paired: false,
            agents_connected: 1,
            pause_phone_only: false,
            permissions: None,
            update_ask: None,
        }),
        stats: Some(StatsView::default()),
        ..Model::default()
    };
    let pool = crate::mac::LoopPool::push();
    let w = build(mtm, &target, &m, crate::now_ms() as i64);
    w.panel.setFrameOrigin(CGPoint::new(-20_000.0, -20_000.0));
    w.panel.orderFront(None);
    drop(pool);
    wait("open");
    let pool = crate::mac::LoopPool::push();
    w.panel.close();
    drop(w);
    drop(pool);
    wait("closed");
    for _ in 0..100 {
        let _pool = crate::mac::LoopPool::push();
        let w = build(mtm, &target, &m, crate::now_ms() as i64);
        w.panel.setFrameOrigin(CGPoint::new(-20_000.0, -20_000.0));
        w.panel.orderFront(None);
        w.panel.close();
        drop(w);
        // SAFETY: plain run-loop turn on the main thread.
        unsafe {
            let _ = app.nextEventMatchingMask_untilDate_inMode_dequeue(
                objc2_app_kit::NSEventMask::Any,
                Some(&objc2_foundation::NSDate::dateWithTimeIntervalSinceNow(
                    0.02,
                )),
                objc2_foundation::NSDefaultRunLoopMode,
                true,
            );
        }
    }
    wait("100 more opens");
}

/// Dev: `--settings-check` runs the window's requests against a
/// `blockit-service --console` on the dev socket (never the installed
/// service: a root peer is refused) and prints what each step got.
/// Exit code 0 when every step went as expected.
pub fn self_check() -> bool {
    use blockit_core::ipc::UiErrorCode as E;
    let path = blockit_core::sock::dev_sock_path();
    let me = blockit_core::sock::uid();
    let run = |reqs: &[UiToService]| -> Result<Vec<ServiceToUi>, String> {
        let s = blockit_core::sock::connect(&path, std::time::Duration::from_secs(2))
            .map_err(|e| format!("dev socket: {e}"))?;
        match blockit_core::sock::peer(&s) {
            Ok(p) if p.uid == me && me != 0 => {}
            _ => return Err("not a dev service run by this user; refusing".into()),
        }
        menubar::exchange_on(s, reqs)
    };
    let pw = |p: &str| UninstallProof::Password { password: p.into() };
    let err = |r: &Result<Vec<ServiceToUi>, String>| match r {
        Ok(v) => match v.last() {
            Some(ServiceToUi::Error { code, .. }) => Some(*code),
            _ => None,
        },
        Err(_) => Some(E::Internal),
    };
    let mut ok = true;
    let mut step = |name: &str, good: bool, r: &Result<Vec<ServiceToUi>, String>| {
        let shown = match r {
            Ok(v) => v
                .iter()
                .map(|m| match m {
                    ServiceToUi::Error { code, .. } => format!("Error({code:?})"),
                    ServiceToUi::Status(s) => format!("Status(password_set={})", s.password_set),
                    other => format!("{other:?}").chars().take(40).collect(),
                })
                .collect::<Vec<_>>()
                .join(", "),
            Err(e) => e.clone(),
        };
        println!("{} {name}: {shown}", if good { "ok  " } else { "FAIL" });
        ok &= good;
    };
    let mut m = Model::default();
    let r = run(&[UiToService::GetStatus, UiToService::GetStats]);
    m.apply(Job::Load, r.clone(), 0);
    step(
        "load (fresh data)",
        m.status.is_some() && !m.password_set(),
        &r,
    );
    let r = run(&[UiToService::Pause { minutes: 15 }, UiToService::Resume]);
    step(
        "pause with no password",
        r.as_ref().is_ok_and(|v| v.len() == 2) && err(&r).is_none(),
        &r,
    );
    let (a, b) = ("dev-check-1", "dev-check-2");
    let r = run(&setup_requests(a, a).unwrap());
    m.apply(Job::Setup, r.clone(), 0);
    step(
        "set password",
        m.password_set() && m.msg.as_ref().is_some_and(|x| !x.error),
        &r,
    );
    let r = run(&setup_requests(b, b).unwrap());
    step(
        "set again refused",
        err(&r) == Some(E::PasswordAlreadySet),
        &r,
    );
    let r = run(&[UiToService::Pause { minutes: 15 }]);
    step("pause now locked", err(&r) == Some(E::Locked), &r);
    let r = run(&change_requests("wrong-pass", b, b).unwrap());
    step(
        "change, wrong current",
        err(&r) == Some(E::WrongPassword),
        &r,
    );
    let r = run(&change_requests(a, b, b).unwrap());
    step("change", err(&r).is_none(), &r);
    let r = run(&[UiToService::ApproveUninstall { proof: pw(a) }]);
    step(
        "allow removal, old password",
        err(&r) == Some(E::WrongPassword),
        &r,
    );
    let r = run(&allow_requests(b).unwrap());
    m.apply(Job::Allow, r.clone(), crate::now_ms() as i64);
    step(
        "allow removal",
        m.approved(crate::now_ms() as i64).is_some(),
        &r,
    );
    let r = run(&[
        UiToService::Unlock { password: b.into() },
        UiToService::Pause { minutes: 15 },
        UiToService::Resume,
    ]);
    step(
        "pause after unlock",
        r.as_ref().is_ok_and(|v| v.len() == 3) && err(&r).is_none(),
        &r,
    );
    let r = run(&[UiToService::GetStats]);
    step(
        "stats while locked",
        r.as_ref()
            .is_ok_and(|v| matches!(v[..], [ServiceToUi::Stats(_)])),
        &r,
    );
    ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use blockit_core::ipc::UiErrorCode;

    #[test]
    fn password_checks_before_sending() {
        assert!(setup_requests("", "").is_err());
        assert_eq!(setup_requests("abc", "abc"), Err(TOO_SHORT));
        assert!(setup_requests("hunter22", "hunter23").is_err());
        let r = setup_requests("hunter22", "hunter22").unwrap();
        assert!(matches!(&r[0], UiToService::SetupPassword { password } if password == "hunter22"));
        assert_eq!(r[1], UiToService::GetStatus);
        assert!(change_requests("", "hunter22", "hunter22").is_err());
        assert!(matches!(
            &change_requests("old", "hunter22", "hunter22").unwrap()[0],
            UiToService::ChangePassword { old, new } if old == "old" && new == "hunter22"
        ));
        assert!(allow_requests("").is_err());
        assert!(allow_requests("x").is_ok());
    }

    fn st(password_set: bool) -> Status {
        Status {
            protecting: true,
            paused_until_ms: None,
            effective_strictness: blockit_core::config::Strictness::Standard,
            password_set,
            unlocked: false,
            paired: false,
            agents_connected: 1,
            pause_phone_only: false,
            permissions: None,
            update_ask: None,
        }
    }

    #[test]
    fn replies_update_the_model() {
        let mut m = Model::default();
        m.apply(
            Job::Load,
            Ok(vec![
                ServiceToUi::Status(st(false)),
                ServiceToUi::Stats(Box::default()),
            ]),
            0,
        );
        assert!(!m.password_set() && m.stats.is_some() && m.msg.is_none());
        m.apply(
            Job::Setup,
            Ok(vec![ServiceToUi::Unlocked, ServiceToUi::Status(st(true))]),
            0,
        );
        assert!(m.password_set());
        assert!(matches!(
            &m.msg,
            Some(Msg {
                part: Part::Password,
                error: false,
                ..
            })
        ));
        m.apply(
            Job::Allow,
            Ok(vec![ServiceToUi::Error {
                code: UiErrorCode::WrongPassword,
                message: "Wrong.".into(),
            }]),
            0,
        );
        assert_eq!(m.msg, Some(Msg::err(Part::Remove, "Wrong.")));
        assert_eq!(m.approved(0), None);
        m.apply(
            Job::Allow,
            Ok(vec![ServiceToUi::UninstallApproved { until_ms: 1000 }]),
            0,
        );
        assert_eq!(m.approved(500), Some(1000));
        assert_eq!(m.approved(1000), None);
        m.apply(Job::Load, Err("away".into()), 0);
        assert_eq!(m.headline(), "Service not reachable");
    }

    #[test]
    fn stats_wording() {
        let s = StatsView {
            streak_days: 1,
            best_days: 1,
            ..StatsView::default()
        };
        assert_eq!(
            stats_lines(&s).0,
            "1 day without a block. Your best so far."
        );
        let s = StatsView {
            streak_days: 3,
            best_days: 9,
            ..StatsView::default()
        };
        assert_eq!(stats_lines(&s).0, "3 days without a block. Best: 9 days.");
    }
}
