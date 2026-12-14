//! macOS overlay: click-through cover windows and block cards (AppKit).
//!
//! - `Cover::Blur` is a borderless, mouse-transparent window filled with the
//!   card tint, above normal windows on every Space.
//! - `Cover::BlockCard` is a veil like that over the target window's bounds
//!   plus a non-activating panel (the card) that takes clicks for its buttons.
//! - Every window has `sharingType = None`, so screen capture (our own
//!   ScreenCaptureKit stream, screenshots, streaming apps) never sees it.
//!   `--show-in-capture` (stream mode) uses `ReadOnly` instead.
//!
//! AppKit is main-thread only: create and drive [`MacOverlay`] from the main
//! thread. `show`/`refresh` pump pending AppKit events, so a caller that
//! calls `refresh` a few times a second keeps the card clickable without
//! running `NSApplication::run`.

use blockit_capture::quartz::{self, RectF};
use blockit_core::platform::{
    CardText, Cover, Overlay, OverlayEvent, PlatformError, PlatformResult, Rect, WindowId,
};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSButton, NSColor,
    NSEventMask, NSFont, NSFontWeightBlack, NSFontWeightRegular, NSPanel, NSRunningApplication,
    NSTextField, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowSharingType,
    NSWindowStyleMask,
};
use objc2_core_foundation::{CFArray, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGDisplayBounds, CGEvent, CGEventFlags, CGMainDisplayID, CGWindowListCopyWindowInfo,
    CGWindowListOption,
};
use objc2_foundation::{NSArray, NSDate, NSDefaultRunLoopMode, NSDictionary, NSNumber, NSString};
use std::cell::RefCell;
use std::time::Duration;

/// Same tint as the Windows overlay (`#fff4f3`).
const TINT: (f64, f64, f64) = (1.0, 0xf4 as f64 / 255.0, 0xf3 as f64 / 255.0);
const RED: (f64, f64, f64) = (0xe1 as f64 / 255.0, 0x06 as f64 / 255.0, 0.0);
const INK: (f64, f64, f64) = (
    0x0b as f64 / 255.0,
    0x0b as f64 / 255.0,
    0x0b as f64 / 255.0,
);
/// Above normal and floating windows, below the screen saver.
const LEVEL: isize = 101; // NSPopUpMenuWindowLevel
const CARD_W: f64 = 420.0;
const PAD: f64 = 28.0;
/// Virtual key code for W (ANSI layout position; Cmd+W uses the position).
const KEY_W: u16 = 13;

/// Button tags: `slot << 2 | action`.
const ACT_CLOSE: isize = 0;
const ACT_WRONG: isize = 1;
const ACT_STRUGGLING: isize = 2;

fn rgb(c: (f64, f64, f64)) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(c.0, c.1, c.2, 1.0)
}

#[derive(Debug, Default)]
pub struct TargetIvars {
    pressed: RefCell<Vec<isize>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BlockItCardTarget"]
    #[ivars = TargetIvars]
    #[derive(Debug)]
    pub struct Target;

    impl Target {
        #[unsafe(method(pressed:))]
        fn pressed(&self, sender: &NSButton) {
            self.ivars().pressed.borrow_mut().push(sender.tag());
        }
    }
);

impl Target {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(TargetIvars::default());
        // SAFETY: NSObject's init.
        unsafe { msg_send![super(this), init] }
    }
}

/// Where a window is now (Quartz points) and who owns it, from the window
/// server. `None` = the window is gone.
fn window_info(id: WindowId) -> Option<(Rect, i32)> {
    let arr = CGWindowListCopyWindowInfo(CGWindowListOption::OptionIncludingWindow, id.0 as u32)?;
    // SAFETY: CFArray of CFDictionary, toll-free bridged.
    let arr: &NSArray<NSDictionary<NSString, AnyObject>> =
        unsafe { &*((&*arr) as *const CFArray).cast() };
    let info = arr.firstObject()?;
    let num = |d: &NSDictionary<NSString, AnyObject>, k: &str| -> Option<f64> {
        d.objectForKey(&NSString::from_str(k))?
            .downcast::<NSNumber>()
            .ok()
            .map(|n| n.doubleValue())
    };
    let pid = num(&info, "kCGWindowOwnerPID")? as i32;
    let b = info
        .objectForKey(&NSString::from_str("kCGWindowBounds"))?
        .downcast::<NSDictionary>()
        .ok()?;
    // SAFETY: the bounds dictionary maps NSString keys to NSNumbers.
    let b: &NSDictionary<NSString, AnyObject> = unsafe { &*((&*b) as *const NSDictionary).cast() };
    let r = RectF {
        x: num(b, "X")?,
        y: num(b, "Y")?,
        w: num(b, "Width")?,
        h: num(b, "Height")?,
    };
    Some((r.outer(), pid))
}

/// Height of the main display in points (Quartz ↔ Cocoa flip).
fn main_height() -> f64 {
    CGDisplayBounds(CGMainDisplayID()).size.height
}

fn ns_rect(r: Rect) -> CGRect {
    let c = quartz::quartz_to_cocoa(r.into(), main_height());
    CGRect::new(CGPoint::new(c.x, c.y), CGSize::new(c.w, c.h))
}

#[derive(Debug)]
struct Card {
    window: WindowId,
    browser: bool,
    text: CardText,
    pid: i32,
    bounds: Rect,
    veil: Retained<NSWindow>,
    panel: Retained<NSPanel>,
    size: CGSize,
}

/// AppKit overlay. See the module docs.
#[derive(Debug)]
pub struct MacOverlay {
    mtm: MainThreadMarker,
    app: Retained<NSApplication>,
    sharing: NSWindowSharingType,
    blurs: Vec<Retained<NSWindow>>,
    cards: Vec<Card>,
    target: Retained<Target>,
    events: Vec<OverlayEvent>,
}

impl MacOverlay {
    /// `exclude_from_capture`: keep the overlay out of screen capture
    /// (default). `false` = stream mode (viewers see the cover too).
    pub fn new(exclude_from_capture: bool) -> PlatformResult<Self> {
        let mtm = MainThreadMarker::new()
            .ok_or_else(|| PlatformError::Other("overlay needs the main thread".into()))?;
        let app = NSApplication::sharedApplication(mtm);
        // No Dock icon, no menu bar; we never become the active app.
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        app.finishLaunching();
        Ok(Self {
            mtm,
            app,
            sharing: if exclude_from_capture {
                NSWindowSharingType::None
            } else {
                NSWindowSharingType::ReadOnly
            },
            blurs: Vec::new(),
            cards: Vec::new(),
            target: Target::new(mtm),
            events: Vec::new(),
        })
    }

    fn style(&self, w: &NSWindow, click_through: bool) {
        w.setSharingType(self.sharing);
        w.setIgnoresMouseEvents(click_through);
        w.setLevel(LEVEL);
        w.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        w.setHasShadow(false);
        // SAFETY: we keep our own Retained; AppKit must not free on close.
        unsafe { w.setReleasedWhenClosed(false) };
    }

    fn veil(&self, r: Rect) -> Retained<NSWindow> {
        // SAFETY: plain init on the main thread.
        let w = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(self.mtm),
                ns_rect(r),
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        self.style(&w, true);
        w.setOpaque(true);
        w.setBackgroundColor(Some(&rgb(TINT)));
        w
    }

    fn label(
        &self,
        text: &str,
        size: f64,
        bold: bool,
        color: (f64, f64, f64),
    ) -> Retained<NSTextField> {
        let l = NSTextField::wrappingLabelWithString(&NSString::from_str(text), self.mtm);
        let weight = if bold {
            // SAFETY: extern statics from AppKit.
            unsafe { NSFontWeightBlack }
        } else {
            unsafe { NSFontWeightRegular }
        };
        l.setFont(Some(&NSFont::systemFontOfSize_weight(size, weight)));
        l.setTextColor(Some(&rgb(color)));
        l.setPreferredMaxLayoutWidth(CARD_W - 2.0 * PAD);
        l
    }

    fn button(&self, title: &str, tag: isize, primary: bool) -> Retained<NSButton> {
        // SAFETY: `target` is our Target, `pressed:` is its action method.
        let b = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str(title),
                Some(&self.target),
                Some(sel!(pressed:)),
                self.mtm,
            )
        };
        b.setTag(tag);
        if primary {
            b.setBezelColor(Some(&rgb(RED)));
            b.setKeyEquivalent(&NSString::from_str("\r"));
        }
        b
    }

    /// Build the card panel for slot `slot`; returns it and its size.
    fn panel(&self, slot: usize, text: &CardText) -> (Retained<NSPanel>, CGSize) {
        let tag = |a: isize| (slot as isize) << 2 | a;
        let mut views: Vec<Retained<NSView>> = Vec::new();
        views.push(Retained::into_super(Retained::into_super(self.label(
            &text.heading,
            26.0,
            true,
            INK,
        ))));
        views.push(Retained::into_super(Retained::into_super(
            self.label(&text.body, 14.0, false, INK),
        )));
        if let Some(q) = &text.quote {
            let s = format!("\u{201c}{}\u{201d} \u{2014} {}", q.text, q.attribution);
            views.push(Retained::into_super(Retained::into_super(
                self.label(&s, 13.0, false, INK),
            )));
        }
        let mut buttons: Vec<Retained<NSButton>> =
            vec![self.button(&text.close_label, tag(ACT_CLOSE), true)];
        if let Some(w) = &text.wrong_label {
            buttons.push(self.button(w, tag(ACT_WRONG), false));
        }
        if text.show_struggling {
            buttons.push(self.button("I'm struggling", tag(ACT_STRUGGLING), false));
        }
        let hint = text.hint.as_ref().map(|h| self.label(h, 11.0, false, INK));

        // Lay out top to bottom (Cocoa y grows upward, so compute heights
        // first and place from the top).
        let inner = CARD_W - 2.0 * PAD;
        let gap = 12.0;
        let mut heights: Vec<f64> = views.iter().map(|v| v.fittingSize().height).collect();
        let btn_h = buttons
            .iter()
            .map(|b| b.fittingSize().height)
            .fold(0.0, f64::max);
        let hint_h = hint.as_ref().map_or(0.0, |h| h.fittingSize().height);
        let total = PAD
            + heights.iter().sum::<f64>()
            + gap * heights.len() as f64
            + btn_h
            + if hint.is_some() { gap + hint_h } else { 0.0 }
            + PAD;
        let size = CGSize::new(CARD_W, total.ceil());

        let panel = {
            NSPanel::initWithContentRect_styleMask_backing_defer(
                NSPanel::alloc(self.mtm),
                CGRect::new(CGPoint::new(0.0, 0.0), size),
                NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        self.style(&panel, false);
        panel.setFloatingPanel(true);
        panel.setBecomesKeyOnlyIfNeeded(true);
        panel.setHidesOnDeactivate(false);
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));

        let content = NSView::initWithFrame(
            NSView::alloc(self.mtm),
            CGRect::new(CGPoint::new(0.0, 0.0), size),
        );
        content.setWantsLayer(true);
        if let Some(layer) = content.layer() {
            layer.setBackgroundColor(Some(&NSColor::whiteColor().CGColor()));
            layer.setCornerRadius(20.0);
            layer.setBorderWidth(1.5);
            layer.setBorderColor(Some(&rgb(INK).CGColor()));
        }
        let mut y = size.height - PAD;
        for (v, h) in views.iter().zip(heights.drain(..)) {
            y -= h;
            v.setFrame(CGRect::new(CGPoint::new(PAD, y), CGSize::new(inner, h)));
            content.addSubview(v);
            y -= gap;
        }
        y -= btn_h;
        let mut x = PAD;
        for b in &buttons {
            let w = b.fittingSize().width.max(96.0);
            b.setFrame(CGRect::new(CGPoint::new(x, y), CGSize::new(w, btn_h)));
            content.addSubview(b);
            x += w + 8.0;
        }
        if let Some(h) = &hint {
            y -= gap + hint_h;
            h.setFrame(CGRect::new(
                CGPoint::new(PAD, y),
                CGSize::new(inner, hint_h),
            ));
            content.addSubview(h);
        }
        panel.setContentView(Some(&content));
        (panel, size)
    }

    fn place(&self, c: &Card) {
        c.veil.setFrame_display(ns_rect(c.bounds), true);
        let f = ns_rect(c.bounds);
        let x = f.origin.x + ((f.size.width - c.size.width) / 2.0).max(0.0);
        let y = f.origin.y + ((f.size.height - c.size.height) / 2.0).max(0.0);
        c.panel
            .setFrame_display(CGRect::new(CGPoint::new(x, y), c.size), true);
    }

    /// Sleep up to `d` on the main thread while still answering AppKit
    /// (S19 agent loop): wakes early for a click, then handles it.
    pub fn wait(&mut self, d: Duration) {
        let until = NSDate::dateWithTimeIntervalSinceNow(d.as_secs_f64());
        // SAFETY: standard event loop step on the main thread.
        let ev = unsafe {
            self.app.nextEventMatchingMask_untilDate_inMode_dequeue(
                NSEventMask::Any,
                Some(&until),
                NSDefaultRunLoopMode,
                true,
            )
        };
        if let Some(ev) = ev {
            self.app.sendEvent(&ev);
        }
        self.pump();
    }

    /// Handle pending AppKit events (button clicks, redraws). Non-blocking.
    fn pump(&mut self) {
        loop {
            // SAFETY: standard event loop step on the main thread.
            let ev = unsafe {
                self.app.nextEventMatchingMask_untilDate_inMode_dequeue(
                    NSEventMask::Any,
                    Some(&NSDate::distantPast()),
                    NSDefaultRunLoopMode,
                    true,
                )
            };
            let Some(ev) = ev else { break };
            self.app.sendEvent(&ev);
        }
        let pressed: Vec<isize> = self.target.ivars().pressed.borrow_mut().drain(..).collect();
        for tag in pressed {
            let (slot, act) = ((tag >> 2) as usize, tag & 3);
            let Some(c) = self.cards.get(slot) else {
                continue;
            };
            let id = c.window;
            match act {
                ACT_CLOSE => {
                    let (id, browser) = (c.window, c.browser);
                    let _ = self.close(id, browser);
                    self.events.push(OverlayEvent::Closed(id));
                }
                ACT_WRONG => self.events.push(OverlayEvent::Wrong(id)),
                ACT_STRUGGLING => self.events.push(OverlayEvent::Struggling(id)),
                _ => {}
            }
        }
    }

    fn drop_cards(&mut self) {
        for c in self.cards.drain(..) {
            c.panel.orderOut(None);
            c.veil.orderOut(None);
            c.panel.close();
            c.veil.close();
        }
    }
}

/// The frontmost app's pid (the one that gets keystrokes).
pub fn front_pid() -> Option<i32> {
    let ws = objc2_app_kit::NSWorkspace::sharedWorkspace();
    ws.frontmostApplication().map(|a| a.processIdentifier())
}

impl Overlay for MacOverlay {
    fn show(&mut self, covers: &[Cover]) -> PlatformResult<()> {
        let blurs: Vec<Rect> = covers
            .iter()
            .filter_map(|c| match c {
                Cover::Blur(r) => Some(*r),
                _ => None,
            })
            .collect();
        // Reuse blur windows; extra ones are hidden.
        while self.blurs.len() < blurs.len() {
            let w = self.veil(blurs[self.blurs.len()]);
            // S16e: blur boxes are ink (the tint vanished on white pages).
            w.setBackgroundColor(Some(&rgb(INK)));
            self.blurs.push(w);
        }
        for (i, w) in self.blurs.iter().enumerate() {
            match blurs.get(i) {
                Some(r) => {
                    w.setFrame_display(ns_rect(*r), true);
                    w.orderFrontRegardless();
                }
                None => w.orderOut(None),
            }
        }

        // Cards are rebuilt only when the set or the words change.
        let want: Vec<(WindowId, bool, &CardText)> = covers
            .iter()
            .filter_map(|c| match c {
                Cover::BlockCard {
                    window,
                    browser,
                    text,
                } => Some((*window, *browser, text)),
                _ => None,
            })
            .collect();
        let same = want.len() == self.cards.len()
            && want
                .iter()
                .zip(&self.cards)
                .all(|(w, c)| w.0 == c.window && w.1 == c.browser && *w.2 == c.text);
        if !same {
            self.drop_cards();
            for (slot, (window, browser, text)) in want.into_iter().enumerate() {
                let Some((bounds, pid)) = window_info(window) else {
                    self.events.push(OverlayEvent::WindowGone(window));
                    continue;
                };
                let veil = self.veil(bounds);
                let (panel, size) = self.panel(slot, text);
                let c = Card {
                    window,
                    browser,
                    text: text.clone(),
                    pid,
                    bounds,
                    veil,
                    panel,
                    size,
                };
                self.place(&c);
                c.veil.orderFrontRegardless();
                c.panel.orderFrontRegardless();
                self.cards.push(c);
            }
        }
        self.pump();
        Ok(())
    }

    fn refresh(&mut self) -> PlatformResult<()> {
        let mut gone = Vec::new();
        for c in &mut self.cards {
            match window_info(c.window) {
                Some((b, _)) if b != c.bounds => {
                    c.bounds = b;
                    gone.push(None);
                }
                Some(_) => {}
                None => gone.push(Some(c.window)),
            }
        }
        if gone.iter().any(Option::is_some) {
            let keep: Vec<WindowId> = gone.iter().flatten().copied().collect();
            for id in &keep {
                self.events.push(OverlayEvent::WindowGone(*id));
            }
            let mut rest = Vec::new();
            for c in self.cards.drain(..) {
                if keep.contains(&c.window) {
                    c.panel.close();
                    c.veil.close();
                } else {
                    rest.push(c);
                }
            }
            self.cards = rest;
        }
        for c in &self.cards {
            self.place(c);
        }
        self.pump();
        Ok(())
    }

    /// "Get me out": Cmd+W to a browser that is in front (closes the tab),
    /// otherwise hide the app. Cmd+W needs the Accessibility permission;
    /// without it the event is dropped and the app is hidden instead.
    fn close(&mut self, window: WindowId, browser: bool) -> PlatformResult<()> {
        let Some(pid) = self
            .cards
            .iter()
            .find(|c| c.window == window)
            .map(|c| c.pid)
            .or_else(|| window_info(window).map(|w| w.1))
        else {
            return Ok(());
        };
        let trusted = accessibility_trusted();
        if browser && trusted && front_pid() == Some(pid) {
            for down in [true, false] {
                if let Some(e) = CGEvent::new_keyboard_event(None, KEY_W, down) {
                    CGEvent::set_flags(Some(&e), CGEventFlags::MaskCommand);
                    CGEvent::post_to_pid(pid, Some(&e));
                }
            }
        } else if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        {
            app.hide();
        }
        Ok(())
    }

    fn take_events(&mut self) -> Vec<OverlayEvent> {
        std::mem::take(&mut self.events)
    }
}

impl Drop for MacOverlay {
    fn drop(&mut self) {
        self.drop_cards();
        for w in self.blurs.drain(..) {
            w.close();
        }
    }
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

/// Whether we may send key events to other apps (Accessibility permission).
pub fn accessibility_trusted() -> bool {
    // SAFETY: no arguments, no side effects.
    unsafe { AXIsProcessTrusted() }
}
