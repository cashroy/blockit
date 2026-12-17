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

use block2::RcBlock;
use blockit_capture::quartz::{self, RectF};
use blockit_core::platform::{
    CardText, Cover, Overlay, OverlayEvent, PlatformError, PlatformResult, Rect, WindowId,
};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSApplication,
    NSApplicationActivationPolicy, NSBackingStoreType, NSButton, NSColor, NSEvent, NSEventMask,
    NSEventModifierFlags, NSEventType, NSFont, NSFontAttributeName, NSFontWeightBlack,
    NSFontWeightBold, NSFontWeightRegular, NSForegroundColorAttributeName, NSPanel,
    NSRunningApplication, NSTextField, NSView, NSWindow, NSWindowCollectionBehavior,
    NSWindowOrderingMode, NSWindowSharingType, NSWindowStyleMask, NSWorkspace,
    NSWorkspaceDidActivateApplicationNotification,
};
use objc2_core_foundation::{CFArray, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGDisplayBounds, CGEvent, CGEventFlags, CGMainDisplayID, CGWindowListCopyWindowInfo,
    CGWindowListOption,
};
use objc2_foundation::{
    NSArray, NSDate, NSDefaultRunLoopMode, NSDictionary, NSMutableAttributedString, NSNotification,
    NSNumber, NSObjectProtocol, NSRange, NSString,
};
use objc2_quartz_core::CATransaction;
use std::cell::RefCell;
use std::ptr::NonNull;
use std::time::Duration;

/// Same tint as the Windows overlay (`#fff4f3`).
const TINT: (f64, f64, f64) = (1.0, 0xf4 as f64 / 255.0, 0xf3 as f64 / 255.0);
pub(crate) const RED: (f64, f64, f64) = (0xe1 as f64 / 255.0, 0x06 as f64 / 255.0, 0.0);
pub(crate) const INK: (f64, f64, f64) = (
    0x0b as f64 / 255.0,
    0x0b as f64 / 255.0,
    0x0b as f64 / 255.0,
);
/// Body text on the card (Windows `soft`).
pub(crate) const SOFT: (f64, f64, f64) = (
    0x3a as f64 / 255.0,
    0x3a as f64 / 255.0,
    0x3a as f64 / 255.0,
);
/// Above normal and floating windows, below the screen saver. Veils and
/// blur boxes sit here; card panels one level higher so a veil can never
/// hide its card. (Set the level after `setFloatingPanel`, which resets it
/// to `NSFloatingWindowLevel`: that was the S19 "blank white card".)
pub(crate) const LEVEL: isize = 101; // NSPopUpMenuWindowLevel
pub(crate) const CARD_LEVEL: isize = LEVEL + 1;
/// Card veils and blur boxes: above normal app windows (level 0) but
/// below the Dock (20), the app switcher and system UI, so those stay
/// usable while something is covered. A raised target (a full-screen game
/// at layer 25) gets a veil one level above it instead.
const VEIL_LEVEL: isize = 18;
/// Veil pieces kept before giving up and covering the whole window.
const MAX_PIECES: usize = 48;

/// `base` minus `holes`: the parts of a window no other window covers,
/// as non-overlapping rectangles. Too many pieces = `[base]` (cover all).
pub(crate) fn subtract(base: Rect, holes: &[Rect]) -> Vec<Rect> {
    let mut pieces = vec![base];
    for h in holes {
        let mut next = Vec::with_capacity(pieces.len() + 4);
        for p in pieces {
            split(p, *h, &mut next);
        }
        if next.len() > MAX_PIECES {
            return vec![base];
        }
        pieces = next;
    }
    pieces
}

/// Push the parts of `p` outside `h`.
fn split(p: Rect, h: Rect, out: &mut Vec<Rect>) {
    let (px1, py1) = (p.x as i64 + p.w as i64, p.y as i64 + p.h as i64);
    let (hx1, hy1) = (h.x as i64 + h.w as i64, h.y as i64 + h.h as i64);
    let (px, py, hx, hy) = (p.x as i64, p.y as i64, h.x as i64, h.y as i64);
    if hx >= px1 || hx1 <= px || hy >= py1 || hy1 <= py {
        out.push(p);
        return;
    }
    let mut push = |x0: i64, y0: i64, x1: i64, y1: i64| {
        if x1 > x0 && y1 > y0 {
            out.push(Rect {
                x: x0 as i32,
                y: y0 as i32,
                w: (x1 - x0) as u32,
                h: (y1 - y0) as u32,
            });
        }
    };
    let (my0, my1) = (py.max(hy), py1.min(hy1));
    push(px, py, px1, my0); // above the hole
    push(px, my1, px1, py1); // below
    push(px, my0, hx.max(px), my1); // left
    push(hx1.min(px1), my0, px1, my1); // right
}

/// Normal windows of other apps stacked above window `id` (Quartz
/// bounds): the parts of `id` they hide need no veil. Our own windows,
/// the target app's own (its popups stay covered), invisible ones and
/// system UI at raised levels don't count.
fn occluders(id: WindowId, me: i32, pid: i32) -> Vec<Rect> {
    let Some(arr) = CGWindowListCopyWindowInfo(
        CGWindowListOption::OptionOnScreenAboveWindow | CGWindowListOption::ExcludeDesktopElements,
        id.0 as u32,
    ) else {
        return Vec::new();
    };
    // SAFETY: CFArray of CFDictionary, toll-free bridged.
    let arr: &NSArray<NSDictionary<NSString, AnyObject>> =
        unsafe { &*((&*arr) as *const CFArray).cast() };
    let num = |d: &NSDictionary<NSString, AnyObject>, k: &str| -> Option<f64> {
        d.objectForKey(&NSString::from_str(k))?
            .downcast::<NSNumber>()
            .ok()
            .map(|n| n.doubleValue())
    };
    arr.iter()
        .filter_map(|d| {
            let owner = num(&d, "kCGWindowOwnerPID")? as i32;
            if owner == me || owner == pid || num(&d, "kCGWindowLayer")? != 0.0 {
                return None;
            }
            if num(&d, "kCGWindowAlpha").unwrap_or(1.0) < 0.5 {
                return None;
            }
            let b = d
                .objectForKey(&NSString::from_str("kCGWindowBounds"))?
                .downcast::<NSDictionary>()
                .ok()?;
            // SAFETY: the bounds dictionary maps NSString keys to NSNumbers.
            let b: &NSDictionary<NSString, AnyObject> =
                unsafe { &*((&*b) as *const NSDictionary).cast() };
            Some(
                RectF {
                    x: num(b, "X")?,
                    y: num(b, "Y")?,
                    w: num(b, "Width")?,
                    h: num(b, "Height")?,
                }
                .outer(),
            )
        })
        .collect()
}
const CARD_W: f64 = 420.0;
const PAD: f64 = 28.0;
/// Virtual key code for W (ANSI layout position; Cmd+W uses the position).
const KEY_W: u16 = 13;

/// Button tags: `slot << 2 | action`.
const ACT_CLOSE: isize = 0;
const ACT_WRONG: isize = 1;
const ACT_STRUGGLING: isize = 2;

pub(crate) fn rgb(c: (f64, f64, f64)) -> Retained<NSColor> {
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

/// Commit pending drawing now. We pump events by hand (no `NSApp.run`),
/// so don't wait for the run loop's display cycle to push window contents
/// and Core Animation layers to the window server.
fn flush(w: &NSWindow) {
    w.displayIfNeeded();
    CATransaction::flush();
}

/// Where a window is now (Quartz points), who owns it, and whether it is
/// on screen (not minimised, hidden or on another Space), from the window
/// server. `None` = the window is gone.
/// Corner radius of a normal window: macOS 26 and later round windows
/// far more (up to 26 pt with a toolbar, as browsers have) than before
/// (10 pt). Full-screen windows have square corners. Erring large leaves
/// a sliver of the window's corner uncovered rather than tint outside it.
fn window_radius(bounds: Rect) -> f64 {
    if crate::mac::context::covers_display(bounds) {
        return 0.0;
    }
    let v = objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion();
    if v.majorVersion >= 26 { 26.0 } else { 10.0 }
}

/// The topmost normal window of another app under the centre of `r`,
/// with its pid: the window a blur box sits on.
fn window_under(r: Rect, me: i32) -> Option<(WindowId, i32)> {
    let arr = CGWindowListCopyWindowInfo(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        0,
    )?;
    // SAFETY: CFArray of CFDictionary, toll-free bridged.
    let arr: &NSArray<NSDictionary<NSString, AnyObject>> =
        unsafe { &*((&*arr) as *const CFArray).cast() };
    let num = |d: &NSDictionary<NSString, AnyObject>, k: &str| -> Option<f64> {
        d.objectForKey(&NSString::from_str(k))?
            .downcast::<NSNumber>()
            .ok()
            .map(|n| n.doubleValue())
    };
    let (cx, cy) = (r.x as f64 + r.w as f64 / 2.0, r.y as f64 + r.h as f64 / 2.0);
    // Front to back.
    arr.iter().find_map(|d| {
        let pid = num(&d, "kCGWindowOwnerPID")? as i32;
        if pid == me || num(&d, "kCGWindowLayer")? != 0.0 {
            return None;
        }
        let b = d
            .objectForKey(&NSString::from_str("kCGWindowBounds"))?
            .downcast::<NSDictionary>()
            .ok()?;
        // SAFETY: the bounds dictionary maps NSString keys to NSNumbers.
        let b: &NSDictionary<NSString, AnyObject> =
            unsafe { &*((&*b) as *const NSDictionary).cast() };
        let (x, y) = (num(b, "X")?, num(b, "Y")?);
        let (w, h) = (num(b, "Width")?, num(b, "Height")?);
        let inside = cx >= x && cx < x + w && cy >= y && cy < y + h;
        inside.then(|| Some((WindowId(num(&d, "kCGWindowNumber")? as u64), pid)))?
    })
}

fn window_info(id: WindowId) -> Option<(Rect, i32, bool, f64)> {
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
    let layer = num(&info, "kCGWindowLayer").unwrap_or(0.0);
    // Missing key = not on screen.
    let onscreen = num(&info, "kCGWindowIsOnscreen").is_some_and(|v| v != 0.0);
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
    Some((r.outer(), pid, onscreen, layer))
}

/// The "block it." wordmark: ink letters, red dot (as on Windows).
pub(crate) fn wordmark(size: f64, mtm: MainThreadMarker) -> Retained<NSTextField> {
    let s = NSMutableAttributedString::initWithString(
        NSMutableAttributedString::alloc(),
        &NSString::from_str("block it."),
    );
    // SAFETY: extern static from AppKit.
    let font = NSFont::systemFontOfSize_weight(size, unsafe { NSFontWeightBlack });
    let (ink, red) = (rgb(INK), rgb(RED));
    // SAFETY: AppKit attribute keys with values of the documented
    // types (NSFont, NSColor); ranges are inside the 9-char string.
    unsafe {
        s.addAttribute_value_range(NSFontAttributeName, &font, NSRange::new(0, 9));
        s.addAttribute_value_range(NSForegroundColorAttributeName, &ink, NSRange::new(0, 8));
        s.addAttribute_value_range(NSForegroundColorAttributeName, &red, NSRange::new(8, 1));
    }
    let l = NSTextField::labelWithAttributedString(&s, mtm);
    l.setSelectable(false);
    l.setDrawsBackground(false);
    l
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
    /// Button tag slot (stable while the card lives).
    slot: usize,
    window: WindowId,
    browser: bool,
    text: CardText,
    pid: i32,
    bounds: Rect,
    veil: Retained<NSWindow>,
    panel: Retained<NSPanel>,
    size: CGSize,
    /// Ordered in (the target window is on screen).
    shown: bool,
    /// The visible parts of the target window: what the veil covers.
    pieces: Vec<Rect>,
    /// Level while the target's app is in front (above the window).
    level: isize,
    /// Another app is in front: veil and card sit in the normal window
    /// stack just above the target, so other apps' windows cover them
    /// with their own shapes and shadows.
    low: bool,
}

/// Whether a cover over a window of `pid` at `layer` goes in the normal
/// window stack (another app is in front and the window isn't raised).
/// With the window's own app in front, its windows would rise above a
/// cover in the stack, so the cover floats instead.
fn sits_low(pid: i32, layer: f64) -> bool {
    layer == 0.0 && front_pid() != Some(pid)
}

/// One blur box: cut, like a card veil, to the parts of the window under
/// it that no other app's window covers.
#[derive(Debug)]
struct Blur {
    win: Retained<NSWindow>,
    /// The box (Quartz); `None` = not in use (hidden).
    rect: Option<Rect>,
    /// The window it sits on (topmost normal window of another app under
    /// its centre when shown), with that window's pid.
    owner: Option<(WindowId, i32)>,
    /// The visible parts of `rect`, as last painted.
    pieces: Vec<Rect>,
    /// In the window stack just above `owner` (see [`Card::low`]).
    low: bool,
}

/// AppKit overlay. See the module docs.
#[derive(Debug)]
pub struct MacOverlay {
    mtm: MainThreadMarker,
    app: Retained<NSApplication>,
    sharing: NSWindowSharingType,
    blurs: Vec<Blur>,
    /// Blur box colour: ink (S16e); `--capture-check` uses the tint, a
    /// colour no page is likely to have, to find the box in a capture.
    blur_rgb: (f64, f64, f64),
    cards: Vec<Card>,
    target: Retained<Target>,
    events: Vec<OverlayEvent>,
    /// NSWorkspace "app activated" observer: wakes [`Self::wait`] at once
    /// so the caller's `refresh()` re-places the cards before the blocked
    /// app can show (S19c; it used to wait for the next 50 ms tick).
    activation: Retained<ProtocolObject<dyn NSObjectProtocol>>,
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
        let activation = watch_activation(mtm);
        Ok(Self {
            mtm,
            app,
            sharing: if exclude_from_capture {
                NSWindowSharingType::None
            } else {
                NSWindowSharingType::ReadOnly
            },
            blurs: Vec::new(),
            blur_rgb: INK,
            cards: Vec::new(),
            target: Target::new(mtm),
            events: Vec::new(),
            activation,
        })
    }

    /// `--capture-check`: draw blur boxes in the tint instead of ink.
    pub fn use_check_tint(&mut self) {
        self.blur_rgb = TINT;
    }

    fn style(&self, w: &NSWindow, click_through: bool, level: isize) {
        w.setSharingType(self.sharing);
        w.setIgnoresMouseEvents(click_through);
        w.setLevel(level);
        w.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        w.setHasShadow(false);
        // Light look whatever the system setting is: the card is white.
        // SAFETY: extern static from AppKit.
        let aqua = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameAqua });
        w.setAppearance(aqua.as_deref());
        // SAFETY: we keep our own Retained; AppKit must not free on close.
        unsafe { w.setReleasedWhenClosed(false) };
    }

    /// A click-through window filled with `color`: card veils and blur
    /// boxes. The colour is set before the window is first drawn and is
    /// also painted by a layer-backed content view, so it doesn't depend on
    /// the window frame redrawing its background later (S19: blur boxes
    /// stayed the tint after a later `setBackgroundColor(ink)`).
    /// `masked`: a card veil, painted only where [`Self::paint`] puts
    /// pieces (the parts of its window no other app covers).
    fn veil(
        &self,
        r: Rect,
        color: (f64, f64, f64),
        level: isize,
        masked: bool,
    ) -> Retained<NSWindow> {
        let frame = ns_rect(r);
        // SAFETY: plain init on the main thread.
        let w = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(self.mtm),
                frame,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                true,
            )
        };
        self.style(&w, true, level);
        let content = NSView::initWithFrame(
            NSView::alloc(self.mtm),
            CGRect::new(CGPoint::new(0.0, 0.0), frame.size),
        );
        content.setWantsLayer(true);
        if masked {
            w.setOpaque(false);
            w.setBackgroundColor(Some(&NSColor::clearColor()));
        } else {
            w.setOpaque(true);
            w.setBackgroundColor(Some(&rgb(color)));
            if let Some(layer) = content.layer() {
                layer.setBackgroundColor(Some(&rgb(color).CGColor()));
            }
        }
        w.setContentView(Some(&content));
        w
    }

    /// Fill a masked veil over `bounds` with `pieces` (Quartz rects).
    fn paint(&self, veil: &NSWindow, bounds: Rect, pieces: &[Rect], rgb_: (f64, f64, f64)) {
        let Some(content) = veil.contentView() else {
            return;
        };
        for v in content.subviews().iter() {
            v.removeFromSuperview();
        }
        let color = rgb(rgb_).CGColor();
        let bottom = bounds.y as f64 + bounds.h as f64;
        for p in pieces {
            // Quartz (top-left, global) to the veil's own view (bottom-left).
            let f = CGRect::new(
                CGPoint::new((p.x - bounds.x) as f64, bottom - (p.y as f64 + p.h as f64)),
                CGSize::new(p.w as f64, p.h as f64),
            );
            let v = NSView::initWithFrame(NSView::alloc(self.mtm), f);
            v.setWantsLayer(true);
            if let Some(layer) = v.layer() {
                layer.setBackgroundColor(Some(&color));
            }
            content.addSubview(&v);
        }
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
        l.setSelectable(false);
        l.setDrawsBackground(false);
        l.setPreferredMaxLayoutWidth(CARD_W - 2.0 * PAD);
        l
    }

    /// The "block it." wordmark: ink letters, red dot (as on Windows).
    fn brand(&self) -> Retained<NSTextField> {
        wordmark(22.0, self.mtm)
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
        // Mouse only: a key press must never trigger a card button (S19
        // real-Mac run: a "This is wrong" fired while the owner was typing
        // in another app). Return still works on "Get me out" below.
        b.setRefusesFirstResponder(true);
        if primary {
            b.setBezelColor(Some(&rgb(RED)));
            b.setKeyEquivalent(&NSString::from_str("\r"));
        }
        b
    }

    /// Build the card panel for slot `slot`; returns it and its size.
    fn panel(&self, slot: usize, text: &CardText) -> (Retained<NSPanel>, CGSize) {
        let tag = |a: isize| (slot as isize) << 2 | a;
        let up = |l: Retained<NSTextField>| -> Retained<NSView> {
            Retained::into_super(Retained::into_super(l))
        };
        let eyebrow = self.label("BLOCKED", 12.0, false, RED);
        // SAFETY: extern static from AppKit.
        eyebrow.setFont(Some(&NSFont::systemFontOfSize_weight(12.0, unsafe {
            NSFontWeightBold
        })));
        let mut views: Vec<Retained<NSView>> = vec![
            up(self.brand()),
            up(eyebrow),
            up(self.label(&text.heading, 26.0, true, INK)),
            up(self.label(&text.body, 14.0, false, SOFT)),
        ];
        if let Some(q) = &text.quote {
            let s = format!("\u{201c}{}\u{201d} \u{2014} {}", q.text, q.attribution);
            views.push(up(self.label(&s, 13.0, false, SOFT)));
        }
        let mut buttons: Vec<Retained<NSButton>> =
            vec![self.button(&text.close_label, tag(ACT_CLOSE), true)];
        if let Some(w) = &text.wrong_label {
            buttons.push(self.button(w, tag(ACT_WRONG), false));
        }
        if text.show_struggling {
            buttons.push(self.button("I'm struggling", tag(ACT_STRUGGLING), false));
        }
        let hint = text.hint.as_ref().map(|h| self.label(h, 11.0, false, SOFT));

        // Lay out top to bottom (Cocoa y grows upward, so compute heights
        // first and place from the top).
        let inner = CARD_W - 2.0 * PAD;
        let gap = 12.0;
        let mut heights: Vec<f64> = views
            .iter()
            .map(|v| v.fittingSize().height.ceil())
            .collect();
        let btn_h = buttons
            .iter()
            .map(|b| b.fittingSize().height)
            .fold(0.0, f64::max);
        // Buttons wrap onto a second row when they don't fit across.
        let widths: Vec<f64> = buttons
            .iter()
            .map(|b| b.fittingSize().width.max(96.0))
            .collect();
        let mut rows = 1;
        let mut x = 0.0;
        for w in &widths {
            if x > 0.0 && x + w > inner {
                rows += 1;
                x = 0.0;
            }
            x += w + 8.0;
        }
        let btn_block = rows as f64 * btn_h + (rows - 1) as f64 * 8.0;
        let hint_h = hint.as_ref().map_or(0.0, |h| h.fittingSize().height.ceil());
        let total = PAD
            + heights.iter().sum::<f64>()
            + gap * heights.len() as f64
            + btn_block
            + if hint.is_some() { gap + hint_h } else { 0.0 }
            + PAD;
        let size = CGSize::new(CARD_W, total.ceil());

        let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(self.mtm),
            CGRect::new(CGPoint::new(0.0, 0.0), size),
            NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            true,
        );
        panel.setFloatingPanel(true); // resets the level: style() comes after
        self.style(&panel, false, CARD_LEVEL);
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
            layer.setMasksToBounds(true);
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
        for (b, w) in buttons.iter().zip(widths) {
            if x > PAD && x - PAD + w > inner {
                x = PAD;
                y -= btn_h + 8.0;
            }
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

    /// Move a card's veil and panel over its window (centred), ordered in.
    fn place(&self, c: &Card) {
        let f = ns_rect(c.bounds);
        c.veil.setFrame_display(f, true);
        if let Some(v) = c.veil.contentView() {
            v.setFrame(CGRect::new(CGPoint::new(0.0, 0.0), f.size));
            // Follow the window's rounded corners (the pieces are clipped
            // to the content view).
            if let Some(layer) = v.layer() {
                layer.setCornerRadius(window_radius(c.bounds));
                layer.setMasksToBounds(true);
            }
        }
        self.paint(&c.veil, c.bounds, &c.pieces, TINT);
        let x = f.origin.x + ((f.size.width - c.size.width) / 2.0).max(0.0);
        let y = f.origin.y + ((f.size.height - c.size.height) / 2.0).max(0.0);
        c.panel
            .setFrame_display(CGRect::new(CGPoint::new(x, y), c.size), true);
        // The card shows only where nothing of another app is over it
        // (it would float over that app's window otherwise).
        let card = Rect {
            x: c.bounds.x + ((c.bounds.w as f64 - c.size.width) / 2.0).max(0.0) as i32,
            y: c.bounds.y + ((c.bounds.h as f64 - c.size.height) / 2.0).max(0.0) as i32,
            w: c.size.width as u32,
            h: c.size.height as u32,
        };
        let card_clear = subtract(c.bounds, &c.pieces)
            .iter()
            .all(|r| !crate::words::intersects(*r, card));
        if c.shown && c.low {
            c.veil.setLevel(0);
            c.panel.setLevel(0);
            c.veil
                .orderWindow_relativeTo(NSWindowOrderingMode::Above, c.window.0 as isize);
            c.panel
                .orderWindow_relativeTo(NSWindowOrderingMode::Above, c.veil.windowNumber());
        } else if c.shown && card_clear {
            c.veil.setLevel(c.level);
            c.panel.setLevel(c.level + 1);
            c.veil.orderFrontRegardless();
            c.panel.orderFrontRegardless();
        } else if c.shown {
            c.veil.setLevel(c.level);
            c.veil.orderFrontRegardless();
            c.panel.orderOut(None);
        } else {
            c.panel.orderOut(None);
            c.veil.orderOut(None);
        }
        flush(&c.veil);
        flush(&c.panel);
    }

    /// A block card is up.
    /// Something is on screen that must follow the windows under it (a
    /// card or a blur box): refresh often.
    pub fn has_cards(&self) -> bool {
        !self.cards.is_empty() || self.blurs.iter().any(|b| b.rect.is_some())
    }

    /// Re-cut the blur boxes to what of their windows is visible; hide
    /// the ones whose window is gone or covered. `force`: repaint all.
    fn place_blurs(&mut self, force: bool) {
        let me = std::process::id() as i32;
        // Per owner window: on screen, and the windows over it.
        type Seen = Option<(bool, Vec<Rect>)>;
        let mut cache: Vec<(WindowId, Seen)> = Vec::new();
        for i in 0..self.blurs.len() {
            let Some(r) = self.blurs[i].rect else {
                continue;
            };
            let low = self.blurs[i]
                .owner
                .is_some_and(|(_, pid)| sits_low(pid, 0.0));
            let pieces = match self.blurs[i].owner {
                None => vec![r],
                // In the stack above its window: windows over it cover it.
                Some((id, _)) if low => match window_info(id) {
                    Some((_, _, true, _)) => vec![r],
                    _ => Vec::new(),
                },
                Some((id, pid)) => {
                    let found = cache.iter().find(|(w, _)| *w == id).map(|(_, v)| v.clone());
                    let v = found.unwrap_or_else(|| {
                        let v = window_info(id).map(|(_, _, on, _)| (on, occluders(id, me, pid)));
                        cache.push((id, v.clone()));
                        v
                    });
                    match v {
                        Some((true, holes)) => subtract(r, &holes),
                        _ => Vec::new(),
                    }
                }
            };
            let b = &self.blurs[i];
            if !force && pieces == b.pieces && low == b.low {
                continue;
            }
            if pieces.is_empty() {
                b.win.orderOut(None);
            } else {
                let f = ns_rect(r);
                b.win.setFrame_display(f, true);
                if let Some(v) = b.win.contentView() {
                    v.setFrame(CGRect::new(CGPoint::new(0.0, 0.0), f.size));
                }
                self.paint(&b.win, r, &pieces, self.blur_rgb);
                match b.owner {
                    Some((id, _)) if low => {
                        b.win.setLevel(0);
                        b.win
                            .orderWindow_relativeTo(NSWindowOrderingMode::Above, id.0 as isize);
                    }
                    _ => {
                        b.win.setLevel(VEIL_LEVEL + 1);
                        b.win.orderFrontRegardless();
                    }
                }
                flush(&b.win);
            }
            self.blurs[i].pieces = pieces;
            self.blurs[i].low = low;
        }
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
            let Some(c) = self.cards.iter().find(|c| c.slot == slot) else {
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

    /// Our own windows as the window server sees them (level, Quartz
    /// bounds, alpha, on screen) plus each card's subviews: geometry only,
    /// no pixels. For `--demo` checks.
    pub fn describe(&self) -> Vec<String> {
        let mut out = Vec::new();
        let ws = |w: &NSWindow, name: String, out: &mut Vec<String>| {
            let id = WindowId(w.windowNumber().max(0) as u64);
            let srv = window_info(id).map_or("not in window list".into(), |(r, _, on, _)| {
                format!("server {}x{} at ({},{}) onscreen={on}", r.w, r.h, r.x, r.y)
            });
            out.push(format!(
                "{name}: level {} visible={} alpha {:.2}; {srv}",
                w.level(),
                w.isVisible(),
                w.alphaValue()
            ));
        };
        for (i, b) in self.blurs.iter().enumerate() {
            ws(
                &b.win,
                format!("blur {i} ({} pieces)", b.pieces.len()),
                &mut out,
            );
        }
        for c in &self.cards {
            ws(
                &c.veil,
                format!(
                    "card {} veil ({} pieces, low={})",
                    c.slot,
                    c.pieces.len(),
                    c.low
                ),
                &mut out,
            );
            ws(&c.panel, format!("card {} panel", c.slot), &mut out);
            if let Some(v) = c.panel.contentView() {
                for sv in v.subviews().iter() {
                    let f = sv.frame();
                    out.push(format!(
                        "  {} {:.0}x{:.0} at ({:.0},{:.0})",
                        sv.class().name().to_str().unwrap_or("?"),
                        f.size.width,
                        f.size.height,
                        f.origin.x,
                        f.origin.y
                    ));
                }
            }
        }
        out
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

/// Observe app activations (any app coming to the front). The block runs
/// on the main thread inside the event loop and posts an empty
/// application-defined event, which makes a pending
/// `nextEventMatchingMask` in [`MacOverlay::wait`] return straight away.
fn watch_activation(mtm: MainThreadMarker) -> Retained<ProtocolObject<dyn NSObjectProtocol>> {
    let block = RcBlock::new(move |_note: NonNull<NSNotification>| {
        // Plain event constructor: no window, no context.
        let ev = {
            NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
                NSEventType::ApplicationDefined,
                CGPoint::new(0.0, 0.0),
                NSEventModifierFlags::empty(),
                0.0,
                0,
                None,
                0,
                0,
                0,
            )
        };
        if let Some(ev) = ev {
            NSApplication::sharedApplication(mtm).postEvent_atStart(&ev, true);
        }
    });
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    // SAFETY: AppKit extern static; queue None = run on the posting
    // (main) thread; the block is copied by the centre.
    unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceDidActivateApplicationNotification),
            None,
            None,
            &block,
        )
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
            // S16e: blur boxes are ink (the tint vanished on white pages).
            let win = self.veil(blurs[self.blurs.len()], self.blur_rgb, VEIL_LEVEL + 1, true);
            self.blurs.push(Blur {
                win,
                rect: None,
                owner: None,
                pieces: Vec::new(),
                low: false,
            });
        }
        let me = std::process::id() as i32;
        for (i, b) in self.blurs.iter_mut().enumerate() {
            match blurs.get(i) {
                Some(r) => {
                    if b.rect != Some(*r) {
                        b.owner = window_under(*r, me);
                    }
                    b.rect = Some(*r);
                }
                None => {
                    b.rect = None;
                    b.pieces.clear();
                    b.win.orderOut(None);
                }
            }
        }
        self.place_blurs(true);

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
                let Some((bounds, pid, onscreen, layer)) = window_info(window) else {
                    self.events.push(OverlayEvent::WindowGone(window));
                    continue;
                };
                let level = if layer > 0.0 {
                    layer as isize + 1
                } else {
                    VEIL_LEVEL
                };
                let veil = self.veil(bounds, TINT, level, true);
                let (panel, size) = self.panel(slot, text);
                panel.setLevel(level + 1);
                let low = sits_low(pid, layer);
                let pieces = if low {
                    vec![bounds]
                } else {
                    subtract(bounds, &occluders(window, std::process::id() as i32, pid))
                };
                let c = Card {
                    slot,
                    window,
                    browser,
                    text: text.clone(),
                    pid,
                    bounds,
                    veil,
                    panel,
                    size,
                    shown: onscreen,
                    pieces,
                    level,
                    low,
                };
                self.place(&c);
                self.cards.push(c);
            }
        }
        self.pump();
        Ok(())
    }

    fn refresh(&mut self) -> PlatformResult<()> {
        // Follow each target window: move with it, hide while it is off
        // screen (minimised, app hidden, other Space), drop when it closes.
        let mut gone = Vec::new();
        let mut moved = Vec::new();
        let me = std::process::id() as i32;
        for (i, c) in self.cards.iter_mut().enumerate() {
            match window_info(c.window) {
                Some((b, _, on, layer)) => {
                    let low = sits_low(c.pid, layer);
                    let pieces = if !on {
                        Vec::new()
                    } else if low {
                        vec![b]
                    } else {
                        subtract(b, &occluders(c.window, me, c.pid))
                    };
                    if b != c.bounds || on != c.shown || pieces != c.pieces || low != c.low {
                        c.bounds = b;
                        c.shown = on;
                        c.pieces = pieces;
                        c.low = low;
                        moved.push(i);
                    }
                }
                None => gone.push(c.window),
            }
        }
        for i in moved {
            self.place(&self.cards[i]);
        }
        self.place_blurs(false);
        if !gone.is_empty() {
            for id in &gone {
                self.events.push(OverlayEvent::WindowGone(*id));
            }
            let mut rest = Vec::new();
            for c in self.cards.drain(..) {
                if gone.contains(&c.window) {
                    c.panel.orderOut(None);
                    c.veil.orderOut(None);
                    c.panel.close();
                    c.veil.close();
                } else {
                    rest.push(c);
                }
            }
            self.cards = rest;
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
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: the token came from this centre's addObserver.
        unsafe { center.removeObserver(self.activation.as_ref()) };
        self.drop_cards();
        for b in self.blurs.drain(..) {
            b.win.close();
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

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, w: u32, h: u32) -> Rect {
        Rect { x, y, w, h }
    }

    fn area(v: &[Rect]) -> u64 {
        v.iter().map(|r| r.w as u64 * r.h as u64).sum()
    }

    #[test]
    fn subtract_leaves_the_visible_parts() {
        let base = r(0, 0, 100, 100);
        assert_eq!(subtract(base, &[]), vec![base]);
        assert!(subtract(base, &[r(-10, -10, 200, 200)]).is_empty());
        // A window over the middle: a frame of 4 pieces is left.
        let left = subtract(base, &[r(25, 25, 50, 50)]);
        assert_eq!(left.len(), 4);
        assert_eq!(area(&left), 100 * 100 - 50 * 50);
        // One over the right half, one outside.
        let left = subtract(base, &[r(50, -5, 80, 200), r(300, 300, 10, 10)]);
        assert_eq!(left, vec![r(0, 0, 50, 100)]);
        // Overlapping holes never cover anything twice.
        let left = subtract(base, &[r(0, 0, 60, 60), r(40, 40, 60, 60)]);
        assert_eq!(area(&left), 100 * 100 - (60 * 60 * 2 - 20 * 20));
    }
}
