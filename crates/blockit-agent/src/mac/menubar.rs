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
//! Requests run on a short-lived thread (blocking socket I/O), so the
//! agent loop never waits on the service. Only one request at a time.

use crate::mac::overlay::{CARD_LEVEL, INK, RED, SOFT, rgb, wordmark};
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
    NSTextField, NSView, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::NSString;
use std::cell::RefCell;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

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

type Reply = Result<ServiceToUi, String>;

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
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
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

        let pause = menu_item(mtm, "Pause", None, 0);
        let sub = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Pause"));
        sub.setAutoenablesItems(false);
        for (tag, _, title) in PAUSES {
            sub.addItem(&menu_item(mtm, title, Some(&target), tag));
        }
        pause.setSubmenu(Some(&sub));
        let resume = menu_item(mtm, "Resume now", Some(&target), T_RESUME);
        let struggling = menu_item(mtm, "I'm struggling", Some(&target), T_STRUGGLING);

        for i in [&head, &status] {
            menu.addItem(i);
        }
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        for i in [&pause, &resume, &struggling] {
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
            target,
            dot: dot_image(false),
            ring: dot_image(true),
            shown: None,
            job: None,
            dialog: None,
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
        match tag {
            T_RESUME => self.start(Want::Resume, None),
            T_STRUGGLING => self.struggling(false),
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
        let d = self.build(kind, parts);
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

    fn build(&self, kind: Kind, p: &Parts<'_>) -> Dialog {
        let mtm = self.mtm;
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
                        Some(&self.target),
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

fn view(l: Retained<NSTextField>) -> Retained<NSView> {
    Retained::into_super(Retained::into_super(l))
}

fn label(
    mtm: MainThreadMarker,
    text: &str,
    size: f64,
    bold: bool,
    color: (f64, f64, f64),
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
    l.setPreferredMaxLayoutWidth(W - 2.0 * PAD);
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

/// One request to the service, on the request thread.
fn talk(want: Want, password: Option<String>) -> Reply {
    const AWAY: &str = "block it.'s background service isn't reachable. Restart the Mac, \
                        or reinstall block it. if this keeps happening.";
    let mut s = crate::mac::link::connect_service().ok_or(AWAY)?;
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
    let mut ask = |m: &UiToService| -> Reply {
        write_frame(&mut s, m).map_err(|_| AWAY.to_owned())?;
        read_frame(&mut s).map_err(|_| AWAY.to_owned())
    };
    if let Some(password) = password {
        match ask(&UiToService::Unlock { password })? {
            ServiceToUi::Unlocked => {}
            other => return Ok(other),
        }
    }
    ask(&want.request())
}
