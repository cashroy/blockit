//! macOS menu bar icon (S19b), the twin of the Windows tray
//! (`blockit-tray`). It lives in the agent, which already runs AppKit for
//! the overlay, so it costs no extra process.
//!
//! - A red dot while protecting, a red ring while paused.
//! - Menu: the state, Pause (15 / 30 / 60 min), Resume now, I'm struggling.
//!   No Quit: the agent is the protection, and launchd would restart it.
//! - Pause and Resume go to the service over the settings socket, as the
//!   Windows app does. When the service says "locked", a small panel asks
//!   for the block it. password; a pause is logged and ends by itself.
//! - "I'm struggling" (menu or block card) asks the service for a quote and
//!   shows the support panel (counted like on Windows).
//!
//! - "Open block it." (S24) opens the app (`/Applications/block it.app`),
//!   shown only when it's installed.
//! - "Settings…" opens the settings window ([`super::settings`]): set or
//!   change the password, allow an uninstall, see the counts.
//! - Without the Accessibility permission, "Allow Accessibility…" shows how
//!   to turn it on (and the panel opens by itself once per agent start).
//!
//! Requests run on a short-lived thread (blocking socket I/O), so the
//! agent loop never waits on the service. Only one request at a time.

use crate::mac::overlay::{CARD_LEVEL, INK, RED, SOFT, accessibility_trusted, rgb, wordmark};
use crate::mac::settings::{self, Settings};
use block2::RcBlock;
use blockit_core::ipc::{
    PROTOCOL_VERSION, ServiceToUi, UiErrorCode, UiToService, read_frame, write_frame,
};
use blockit_core::quotes::CardQuote;
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSApplication,
    NSBackingStoreType, NSBezierPath, NSButton, NSFont, NSFontWeightBlack, NSFontWeightRegular,
    NSImage, NSMenu, NSMenuItem, NSPanel, NSSecureTextField, NSStatusBar, NSStatusItem,
    NSTextField, NSView, NSWindowCollectionBehavior, NSWindowStyleMask, NSWorkspace,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};
use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

const W: f64 = 380.0;
const PAD: f64 = 24.0;
const GAP: f64 = 10.0;
const IO_TIMEOUT: Duration = Duration::from_secs(5);

const PAUSES: [(isize, u32, &str); 3] = [
    (1, 15, "15 minutes"),
    (2, 30, "30 minutes"),
    (3, 60, "1 hour"),
];
const T_RESUME: isize = 4;
const T_STRUGGLING: isize = 5;
const T_SETTINGS: isize = 6;
const T_AX: isize = 7;
const T_APP: isize = 8;
/// The block it. app the .pkg installs (S24).
const APP_PATH: &str = "/Applications/block it.app";
const T_AX_OPEN: isize = 30;
/// How often trust is checked again while Accessibility is off.
const AX_RECHECK: Duration = Duration::from_secs(5);
const AX_SETTINGS_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";
const T_OK: isize = 10;
const T_CANCEL: isize = 11;
const T_ANOTHER: isize = 12;

/// What the menu shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    pub paused_until_ms: Option<i64>,
    /// The agent's link to the service is up.
    pub service: bool,
    /// Parent mode: Pause only from the parent's phone.
    pub phone_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Want {
    Pause(u32),
    Resume,
    Struggling { from_card: bool },
    NextQuote,
}

impl Want {
    fn request(self) -> UiToService {
        match self {
            Want::Pause(minutes) => UiToService::Pause { minutes },
            Want::Resume => UiToService::Resume,
            Want::Struggling { from_card } => UiToService::Struggling { from_card },
            Want::NextQuote => UiToService::NextQuote,
        }
    }
}

pub(crate) type Reply = Result<ServiceToUi, String>;

#[derive(Debug, Default)]
pub struct TargetIvars {
    pressed: RefCell<Vec<isize>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BlockItMenuTarget"]
    #[ivars = TargetIvars]
    #[derive(Debug)]
    pub struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(item:))]
        fn item(&self, sender: &NSMenuItem) {
            self.ivars().pressed.borrow_mut().push(sender.tag());
        }

        #[unsafe(method(button:))]
        fn button(&self, sender: &NSButton) {
            self.ivars().pressed.borrow_mut().push(sender.tag());
        }
    }
);

impl MenuTarget {
    pub(crate) fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(TargetIvars::default());
        // SAFETY: NSObject's init.
        unsafe { msg_send![super(this), init] }
    }
}

#[derive(Debug)]
enum Kind {
    Password(Want),
    Support,
    Notice,
    Accessibility,
}

#[derive(Debug)]
struct Dialog {
    kind: Kind,
    panel: Retained<NSPanel>,
    field: Option<Retained<NSSecureTextField>>,
    error: Option<Retained<NSTextField>>,
}

/// The status item and its panels. Main thread only.
#[derive(Debug)]
pub struct MenuBar {
    mtm: MainThreadMarker,
    _item: Retained<NSStatusItem>,
    button: Option<Retained<objc2_app_kit::NSStatusBarButton>>,
    status: Retained<NSMenuItem>,
    pause: Retained<NSMenuItem>,
    resume: Retained<NSMenuItem>,
    target: Retained<MenuTarget>,
    dot: Retained<NSImage>,
    ring: Retained<NSImage>,
    shown: Option<(State, String)>,
    job: Option<(Want, Receiver<Reply>)>,
    dialog: Option<Dialog>,
    settings: Settings,
    ax_item: Retained<NSMenuItem>,
    /// Accessibility allowed, as of `ax_checked`.
    trusted: bool,
    ax_checked: Instant,
    /// The how-to panel already opened by itself this run.
    ax_shown: bool,
}

impl MenuBar {
    pub fn new(mtm: MainThreadMarker) -> Self {
        let target = MenuTarget::new(mtm);
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(-2.0); // square
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(""));
        menu.setAutoenablesItems(false);

        let head = menu_item(mtm, "", None, 0);
        // SAFETY: the label's attributed string, shared with the card.
        head.setAttributedTitle(Some(&wordmark(14.0, mtm).attributedStringValue()));
        head.setEnabled(false);
        let status = menu_item(mtm, "Protecting", None, 0);
        status.setEnabled(false);

        let app = menu_item(mtm, "Open block it.", Some(&target), T_APP);
        app.setHidden(!std::path::Path::new(APP_PATH).exists());

        let pause = menu_item(mtm, "Pause", None, 0);
        let sub = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Pause"));
        sub.setAutoenablesItems(false);
        for (tag, _, title) in PAUSES {
            sub.addItem(&menu_item(mtm, title, Some(&target), tag));
        }
        pause.setSubmenu(Some(&sub));
        let resume = menu_item(mtm, "Resume now", Some(&target), T_RESUME);
        let struggling = menu_item(mtm, "I'm struggling", Some(&target), T_STRUGGLING);
        let settings_item = menu_item(mtm, "Settings\u{2026}", Some(&target), T_SETTINGS);
        let ax_item = menu_item(mtm, "Allow Accessibility\u{2026}", Some(&target), T_AX);
        let trusted = accessibility_trusted();
        ax_item.setHidden(trusted);

        for i in [&head, &status] {
            menu.addItem(i);
        }
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        for i in [&app, &pause, &resume, &struggling] {
            menu.addItem(i);
        }
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        for i in [&settings_item, &ax_item] {
            menu.addItem(i);
        }
        item.setMenu(Some(&menu));

        let mut me = Self {
            mtm,
            button: item.button(mtm),
            _item: item,
            status,
            pause,
            resume,
            dot: dot_image(false),
            ring: dot_image(true),
            shown: None,
            job: None,
            dialog: None,
            settings: Settings::new(mtm, target.clone()),
            ax_item,
            trusted,
            ax_checked: Instant::now(),
            ax_shown: false,
            target,
        };
        me.show(State {
            paused_until_ms: None,
            service: true,
            phone_only: false,
        });
        me
    }

    /// Once a loop turn: redraw if the state changed, act on clicks, pick
    /// up a finished request. Cheap when nothing happened.
    pub fn tick(&mut self, st: State) {
        self.show(st);
        let pressed: Vec<isize> = self.target.ivars().pressed.borrow_mut().drain(..).collect();
        for tag in pressed {
            self.pressed(tag);
        }
        if let Some((want, rx)) = &self.job {
            match rx.try_recv() {
                Ok(r) => {
                    let want = *want;
                    self.job = None;
                    self.reply(want, r);
                }
                Err(TryRecvError::Disconnected) => self.job = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        if self.dialog.as_ref().is_some_and(|d| !d.panel.isVisible()) {
            self.dialog = None;
        }
        self.settings.tick();
        self.check_accessibility();
    }

    /// Recheck the Accessibility permission now and then while it's off;
    /// the first time it's off, show how to allow it (once per run).
    fn check_accessibility(&mut self) {
        if self.trusted || self.ax_checked.elapsed() < AX_RECHECK {
            return;
        }
        self.ax_checked = Instant::now();
        self.trusted = accessibility_trusted();
        self.ax_item.setHidden(self.trusted);
        if self.trusted {
            if matches!(
                self.dialog,
                Some(Dialog {
                    kind: Kind::Accessibility,
                    ..
                })
            ) {
                self.close();
            }
        } else if !self.ax_shown && self.dialog.is_none() && !self.settings.is_open() {
            self.ax_shown = true;
            self.accessibility();
        }
    }

    /// The block card's "I'm struggling".
    pub fn struggling(&mut self, from_card: bool) {
        self.start(Want::Struggling { from_card }, None);
    }

    fn show(&mut self, st: State) {
        let line = match st.paused_until_ms {
            Some(t) => format!("Paused until {}", blockit_core::clock::local_hhmm(t)),
            None if st.service => "Protecting".to_owned(),
            None => "Protecting (service not reachable)".to_owned(),
        };
        if self.shown.as_ref() == Some(&(st, line.clone())) {
            return;
        }
        let paused = st.paused_until_ms.is_some();
        self.status.setTitle(&NSString::from_str(&line));
        self.pause.setHidden(paused || st.phone_only);
        self.resume.setHidden(!paused);
        if let Some(b) = &self.button {
            b.setImage(Some(if paused { &self.ring } else { &self.dot }));
            b.setToolTip(Some(&NSString::from_str(&format!("block it. {line}"))));
        }
        self.shown = Some((st, line));
    }

    fn pressed(&mut self, tag: isize) {
        if let Some(&(_, m, _)) = PAUSES.iter().find(|p| p.0 == tag) {
            self.start(Want::Pause(m), None);
            return;
        }
        if tag >= settings::T_SET {
            if tag == T_AX_OPEN {
                open_accessibility_settings();
                self.close();
            } else {
                self.settings.pressed(tag);
            }
            return;
        }
        match tag {
            T_RESUME => self.start(Want::Resume, None),
            T_STRUGGLING => self.struggling(false),
            T_SETTINGS => self.settings.open(),
            T_APP => open_app(),
            T_AX => {
                self.ax_shown = true;
                self.accessibility();
            }
            T_ANOTHER => self.start(Want::NextQuote, None),
            T_CANCEL => self.close(),
            T_OK => {
                let Some(d) = &self.dialog else { return };
                let Kind::Password(want) = d.kind else {
                    self.close();
                    return;
                };
                let pw = d.field.as_ref().map(|f| f.stringValue().to_string());
                match pw.filter(|p| !p.is_empty()) {
                    Some(p) => {
                        self.set_error("Checking\u{2026}");
                        self.start(want, Some(p));
                    }
                    None => self.set_error("Enter your block it. password."),
                }
            }
            _ => {}
        }
    }

    fn start(&mut self, want: Want, password: Option<String>) {
        if self.job.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("menu-request".into())
            .spawn(move || {
                let _ = tx.send(talk(want, password));
            });
        if spawned.is_ok() {
            self.job = Some((want, rx));
        }
    }

    fn reply(&mut self, want: Want, r: Reply) {
        match r {
            Err(msg) => self.notice(&msg),
            Ok(ServiceToUi::Error { code, message }) => match (code, want) {
                (UiErrorCode::Locked, Want::Pause(_) | Want::Resume) => self.ask_password(want),
                (UiErrorCode::WrongPassword | UiErrorCode::RateLimited, _)
                    if self.has_password_dialog() =>
                {
                    if let Some(f) = self.dialog.as_ref().and_then(|d| d.field.as_ref()) {
                        f.setStringValue(&NSString::from_str(""));
                    }
                    self.set_error(&message);
                }
                _ => self.notice(&message),
            },
            Ok(ServiceToUi::Quote { quote }) => self.support(quote.as_ref()),
            // Pause / Resume done: the service tells the agent, and the
            // icon follows on the next turn.
            Ok(_) => {
                if self.has_password_dialog() {
                    self.close();
                }
            }
        }
    }

    fn has_password_dialog(&self) -> bool {
        matches!(
            self.dialog,
            Some(Dialog {
                kind: Kind::Password(_),
                ..
            })
        )
    }

    fn set_error(&self, text: &str) {
        if let Some(e) = self.dialog.as_ref().and_then(|d| d.error.as_ref()) {
            e.setStringValue(&NSString::from_str(text));
        }
    }

    fn close(&mut self) {
        if let Some(d) = self.dialog.take() {
            d.panel.close();
        }
    }

    fn ask_password(&mut self, want: Want) {
        let (heading, action) = match want {
            Want::Pause(m) if m >= 60 => ("Pause for 1 hour?".to_owned(), "Pause"),
            Want::Pause(m) => (format!("Pause for {m} minutes?"), "Pause"),
            _ => ("Resume now?".to_owned(), "Resume"),
        };
        let body = "Enter your block it. password. A pause lasts at most an hour, ends by \
                    itself and is written to this Mac's log.";
        let parts = Parts {
            heading: &heading,
            body,
            quote: None,
            hint: None,
            field: true,
            buttons: &[("Cancel", T_CANCEL, false), (action, T_OK, true)],
        };
        self.open(Kind::Password(want), &parts);
    }

    fn support(&mut self, q: Option<&CardQuote>) {
        let text = match q {
            Some(q) if q.attribution.is_empty() => format!("\u{201c}{}\u{201d}", q.text),
            Some(q) => format!("\u{201c}{}\u{201d}\n\u{2014} {}", q.text, q.attribution),
            None => "This moment will pass. You don't have to act on it.".to_owned(),
        };
        let parts = Parts {
            heading: "Take a breath.",
            body: "Right now",
            quote: Some(&text),
            hint: Some(
                "Stand up, drink some water, step outside, or text someone you trust. \
                 Urges peak and fade within minutes.",
            ),
            field: false,
            buttons: &[
                ("Another quote", T_ANOTHER, false),
                ("I'm OK now", T_OK, true),
            ],
        };
        self.open(Kind::Support, &parts);
    }

    fn accessibility(&mut self) {
        self.open(Kind::Accessibility, &accessibility_parts());
    }

    fn notice(&mut self, msg: &str) {
        let parts = Parts {
            heading: "Couldn't do that",
            body: msg,
            quote: None,
            hint: None,
            field: false,
            buttons: &[("OK", T_OK, true)],
        };
        self.open(Kind::Notice, &parts);
    }

    /// Show a new panel in place of the open one (same top-left corner).
    fn open(&mut self, kind: Kind, parts: &Parts<'_>) {
        let old = self.dialog.take();
        let d = build(self.mtm, &self.target, kind, parts);
        match &old {
            Some(o) => {
                let f = o.panel.frame();
                d.panel
                    .setFrameTopLeftPoint(CGPoint::new(f.origin.x, f.origin.y + f.size.height));
                o.panel.close();
            }
            None => d.panel.center(),
        }
        NSApplication::sharedApplication(self.mtm).activate();
        d.panel.makeKeyAndOrderFront(None);
        if let Some(f) = &d.field {
            d.panel.makeFirstResponder(Some(f));
        }
        self.dialog = Some(d);
    }
}

/// The Accessibility how-to panel's text.
fn accessibility_parts() -> Parts<'static> {
    Parts {
        heading: "Allow Accessibility",
        body: "One more step",
        quote: Some(
            "block it. reads the page address and window text through Accessibility, \
             so it can block a site by its name before anything shows. Until you allow \
             it, only the screen check runs.",
        ),
        hint: Some(concat!(
            "Open Settings, then turn on blockit-agent under Privacy & Security \u{203a} ",
            "Accessibility. If it isn't listed, press +, then \u{2318}\u{21e7}G, and paste ",
            "/Library/Application Support/blockit/bin/blockit-agent",
        )),
        field: false,
        buttons: &[
            ("Later", T_CANCEL, false),
            ("Open Settings", T_AX_OPEN, true),
        ],
    }
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
}

/// Open the block it. app (or bring it forward). `open` is reaped on a
/// thread so it never lingers.
fn open_app() {
    match std::process::Command::new("/usr/bin/open")
        .args(["-a", APP_PATH])
        .spawn()
    {
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
        }
        Err(e) => eprintln!("[{}] couldn't open the app: {e}", crate::now_ms()),
    }
}

/// Ask macOS to list the agent under Accessibility (off), then open that
/// page of System Settings.
fn open_accessibility_settings() {
    let key = NSString::from_str("AXTrustedCheckOptionPrompt");
    let yes = NSNumber::numberWithBool(true);
    let opts = NSDictionary::<NSString, NSNumber>::from_slices(&[&*key], &[&*yes]);
    // SAFETY: a valid CFDictionary (toll-free bridged NSDictionary).
    unsafe { AXIsProcessTrustedWithOptions(Retained::as_ptr(&opts).cast()) };
    if let Some(url) = NSURL::URLWithString(&NSString::from_str(AX_SETTINGS_URL)) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// Build a panel (also used offscreen by `--settings-png`).
fn build(mtm: MainThreadMarker, target: &MenuTarget, kind: Kind, p: &Parts<'_>) -> Dialog {
    let inner = W - 2.0 * PAD;
    let mut views: Vec<(Retained<NSView>, f64)> = Vec::new();
    let mut push = |v: Retained<NSView>, h: Option<f64>| {
        let h = h.unwrap_or_else(|| v.fittingSize().height.ceil());
        views.push((v, h));
    };
    push(view(wordmark(18.0, mtm)), None);
    push(view(label(mtm, p.body, 12.0, true, RED)), None);
    push(view(label(mtm, p.heading, 22.0, true, INK)), None);
    if let Some(q) = p.quote {
        push(view(label(mtm, q, 15.0, false, INK)), None);
    }
    let field = p.field.then(|| {
        let f = NSSecureTextField::initWithFrame(
            NSSecureTextField::alloc(mtm),
            CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(inner, 24.0)),
        );
        f.setPlaceholderString(Some(&NSString::from_str("Password")));
        push(
            Retained::into_super(Retained::into_super(Retained::into_super(f.clone()))),
            Some(24.0),
        );
        f
    });
    let error = p.field.then(|| {
        let e = label(mtm, " ", 12.0, false, RED);
        push(view(e.clone()), None);
        e
    });
    if let Some(h) = p.hint {
        push(view(label(mtm, h, 12.0, false, SOFT)), None);
    }

    let buttons: Vec<Retained<NSButton>> = p
        .buttons
        .iter()
        .map(|&(title, tag, primary)| {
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
                b.setKeyEquivalent(&NSString::from_str("\r"));
            } else if tag == T_CANCEL {
                b.setKeyEquivalent(&NSString::from_str("\u{1b}"));
            }
            b
        })
        .collect();
    let btn_h = buttons
        .iter()
        .map(|b| b.fittingSize().height)
        .fold(0.0, f64::max);

    let total = PAD + views.iter().map(|v| v.1 + GAP).sum::<f64>() + GAP + btn_h + PAD;
    let size = CGSize::new(W, total.ceil());
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        CGRect::new(CGPoint::new(0.0, 0.0), size),
        NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
        NSBackingStoreType::Buffered,
        true,
    );
    panel.setTitle(&NSString::from_str("block it."));
    // Above block cards, so the card's "I'm struggling" panel shows.
    panel.setLevel(CARD_LEVEL + 1);
    panel.setHidesOnDeactivate(false);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary,
    );
    // SAFETY: extern static from AppKit.
    let aqua = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameAqua });
    panel.setAppearance(aqua.as_deref());
    // SAFETY: we keep our own Retained; AppKit must not free on close.
    unsafe { panel.setReleasedWhenClosed(false) };

    let content = NSView::initWithFrame(
        NSView::alloc(mtm),
        CGRect::new(CGPoint::new(0.0, 0.0), size),
    );
    let mut y = size.height - PAD;
    for (v, h) in &views {
        y -= h;
        v.setFrame(CGRect::new(CGPoint::new(PAD, y), CGSize::new(inner, *h)));
        content.addSubview(v);
        y -= GAP;
    }
    let mut x = W - PAD;
    for b in buttons.iter().rev() {
        let w = b.fittingSize().width.max(88.0);
        x -= w;
        b.setFrame(CGRect::new(CGPoint::new(x, PAD), CGSize::new(w, btn_h)));
        content.addSubview(b);
        x -= 8.0;
    }
    panel.setContentView(Some(&content));
    Dialog {
        kind,
        panel,
        field,
        error,
    }
}

/// Dev: the Accessibility how-to panel's content view, for a PNG.
pub(crate) fn accessibility_view(mtm: MainThreadMarker, target: &MenuTarget) -> Retained<NSView> {
    let d = build(mtm, target, Kind::Accessibility, &accessibility_parts());
    d.panel.contentView().expect("content view")
}

struct Parts<'a> {
    heading: &'a str,
    /// The small red line above the heading.
    body: &'a str,
    quote: Option<&'a str>,
    hint: Option<&'a str>,
    field: bool,
    buttons: &'a [(&'a str, isize, bool)],
}

pub(crate) fn view(l: Retained<NSTextField>) -> Retained<NSView> {
    Retained::into_super(Retained::into_super(l))
}

fn label(
    mtm: MainThreadMarker,
    text: &str,
    size: f64,
    bold: bool,
    color: (f64, f64, f64),
) -> Retained<NSTextField> {
    label_in(mtm, text, size, bold, color, W - 2.0 * PAD)
}

/// A wrapping label, `width` wide at most.
pub(crate) fn label_in(
    mtm: MainThreadMarker,
    text: &str,
    size: f64,
    bold: bool,
    color: (f64, f64, f64),
    width: f64,
) -> Retained<NSTextField> {
    let l = NSTextField::wrappingLabelWithString(&NSString::from_str(text), mtm);
    // SAFETY: extern statics from AppKit.
    let weight = unsafe {
        if bold {
            NSFontWeightBlack
        } else {
            NSFontWeightRegular
        }
    };
    l.setFont(Some(&NSFont::systemFontOfSize_weight(size, weight)));
    l.setTextColor(Some(&rgb(color)));
    l.setSelectable(false);
    l.setDrawsBackground(false);
    l.setPreferredMaxLayoutWidth(width);
    l
}

fn menu_item(
    mtm: MainThreadMarker,
    title: &str,
    target: Option<&MenuTarget>,
    tag: isize,
) -> Retained<NSMenuItem> {
    // SAFETY: `item:` is MenuTarget's action; items without a target get
    // no action.
    let i = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            target.map(|_| sel!(item:)),
            &NSString::from_str(""),
        )
    };
    if let Some(t) = target {
        // SAFETY: the target outlives the menu (both live in MenuBar).
        unsafe { i.setTarget(Some(t)) };
    }
    i.setTag(tag);
    i
}

/// The placeholder icon: a red dot, or a red ring while paused.
fn dot_image(ring: bool) -> Retained<NSImage> {
    let draw = RcBlock::new(move |_r: CGRect| -> Bool {
        let red = rgb(RED);
        if ring {
            let p = NSBezierPath::bezierPathWithOvalInRect(CGRect::new(
                CGPoint::new(4.0, 4.0),
                CGSize::new(10.0, 10.0),
            ));
            p.setLineWidth(2.0);
            red.setStroke();
            p.stroke();
        } else {
            red.setFill();
            NSBezierPath::bezierPathWithOvalInRect(CGRect::new(
                CGPoint::new(3.5, 3.5),
                CGSize::new(11.0, 11.0),
            ))
            .fill();
        }
        Bool::YES
    });
    let img = NSImage::imageWithSize_flipped_drawingHandler(CGSize::new(18.0, 18.0), false, &draw);
    img.setAccessibilityDescription(Some(&NSString::from_str(if ring {
        "block it. (paused)"
    } else {
        "block it."
    })));
    img
}

/// One request to the service, on the request thread (after the password,
/// when one was typed).
fn talk(want: Want, password: Option<String>) -> Reply {
    let mut reqs = Vec::with_capacity(2);
    if let Some(password) = password {
        reqs.push(UiToService::Unlock { password });
    }
    reqs.push(want.request());
    exchange(&reqs)?.pop().ok_or_else(|| AWAY.to_owned())
}

const AWAY: &str = "block it.'s background service isn't reachable. Restart the Mac, \
                    or reinstall block it. if this keeps happening.";

/// Requests to the service on one connection, in order, on a request
/// thread. Stops after the first error reply (it's the last one returned).
pub(crate) fn exchange(reqs: &[UiToService]) -> Result<Vec<ServiceToUi>, String> {
    exchange_on(crate::mac::link::connect_service().ok_or(AWAY)?, reqs)
}

/// [`exchange`] on a connection already made.
pub(crate) fn exchange_on(
    mut s: std::os::unix::net::UnixStream,
    reqs: &[UiToService],
) -> Result<Vec<ServiceToUi>, String> {
    let _ = s.set_read_timeout(Some(IO_TIMEOUT));
    let _ = s.set_write_timeout(Some(IO_TIMEOUT));
    let hello = UiToService::Hello {
        protocol: PROTOCOL_VERSION,
        ui_version: blockit_core::VERSION.into(),
    };
    write_frame(&mut s, &hello).map_err(|_| AWAY)?;
    match read_frame::<_, ServiceToUi>(&mut s) {
        Ok(ServiceToUi::Welcome { protocol, .. }) if protocol == PROTOCOL_VERSION => {}
        Ok(ServiceToUi::Welcome { .. }) => {
            return Err(
                "This part of block it. doesn't match the rest. Reinstall block it.".into(),
            );
        }
        Ok(ServiceToUi::Error { message, .. }) => return Err(message),
        _ => return Err(AWAY.into()),
    }
    let mut out = Vec::with_capacity(reqs.len());
    for m in reqs {
        write_frame(&mut s, m).map_err(|_| AWAY.to_owned())?;
        let r: ServiceToUi = read_frame(&mut s).map_err(|_| AWAY.to_owned())?;
        let stop = matches!(r, ServiceToUi::Error { .. });
        out.push(r);
        if stop {
            break;
        }
    }
    Ok(out)
}
