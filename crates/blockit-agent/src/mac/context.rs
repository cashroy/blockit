//! [`ContextSource`] on macOS (S19): the app in front (NSWorkspace), its top
//! window (window server list: id, bounds, fullscreen), and through the
//! Accessibility API the window title, a browser's URL (the `AXURL` of its
//! web area) and the visible text of the focused window.
//!
//! Without the Accessibility permission only the app, window and bounds
//! are known: title, URL and text are empty (the pixel and OCR stages still
//! run). Nothing read here is logged.
//!
//! Cost: one window-list copy per call; the web area of a browser window is
//! found once (bounded walk) and kept, so a URL read is one AX call.

use blockit_capture::quartz::RectF;
use blockit_core::platform::{ContextSource, ForegroundInfo, PlatformResult, Rect, WindowId};
use blockit_detect::context::is_browser;
use objc2::runtime::AnyObject;
use objc2_app_kit::NSWorkspace;
use objc2_core_foundation::CFArray;
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGGetActiveDisplayList, CGWindowListCopyWindowInfo,
    CGWindowListOption,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};
use std::ffi::c_void;
use std::time::{Duration, Instant};

type CFTypeRef = *const c_void;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
    fn AXUIElementCopyAttributeValue(el: CFTypeRef, attr: CFTypeRef, out: *mut CFTypeRef) -> i32;
    fn AXUIElementSetAttributeValue(el: CFTypeRef, attr: CFTypeRef, value: CFTypeRef) -> i32;
    fn AXUIElementSetMessagingTimeout(el: CFTypeRef, secs: f32) -> i32;
    fn AXUIElementGetTypeID() -> usize;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(v: CFTypeRef);
    fn CFRetain(v: CFTypeRef) -> CFTypeRef;
    fn CFGetTypeID(v: CFTypeRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFArrayGetTypeID() -> usize;
    fn CFURLGetTypeID() -> usize;
    fn CFArrayGetCount(a: CFTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(a: CFTypeRef, i: isize) -> CFTypeRef;
    fn CFURLGetString(u: CFTypeRef) -> CFTypeRef;
    static kCFBooleanTrue: CFTypeRef;
}

/// Longest an app may take to answer one AX call (a hung app must not hang
/// the watcher).
const AX_TIMEOUT: f32 = 0.25;
/// Elements looked at when searching a window for its web area.
const WEB_AREA_NODES: usize = 400;
/// Elements looked at when reading a window's text.
const TEXT_NODES: usize = 3000;
/// How deep the text walk goes.
const TEXT_DEPTH: usize = 40;
/// Re-check the Accessibility permission this often while it is missing.
const TRUST_RECHECK: Duration = Duration::from_secs(10);

/// An owned CF/AX object (released on drop).
struct Cf(CFTypeRef);

impl Cf {
    fn take(p: CFTypeRef) -> Option<Self> {
        (!p.is_null()).then_some(Self(p))
    }
    fn is(&self, type_id: usize) -> bool {
        // SAFETY: a valid CF object.
        unsafe { CFGetTypeID(self.0) == type_id }
    }
}

impl Drop for Cf {
    fn drop(&mut self) {
        // SAFETY: we own one reference.
        unsafe { CFRelease(self.0) }
    }
}

impl Clone for Cf {
    fn clone(&self) -> Self {
        // SAFETY: a valid CF object; the clone owns its own reference.
        Self(unsafe { CFRetain(self.0) })
    }
}

/// A CFString/NSString (toll-free bridged) as a Rust string.
fn cf_string(p: CFTypeRef) -> String {
    // SAFETY: the caller checked it is a CFString, which is an NSString.
    unsafe { &*(p as *const NSString) }.to_string()
}

fn attr(el: &Cf, name: &str) -> Option<Cf> {
    let key = NSString::from_str(name);
    let mut out: CFTypeRef = std::ptr::null();
    // SAFETY: valid element and key; `out` gets one owned reference on
    // success (AXError 0).
    let e =
        unsafe { AXUIElementCopyAttributeValue(el.0, (&*key as *const NSString).cast(), &mut out) };
    if e != 0 {
        return None;
    }
    Cf::take(out)
}

fn attr_string(el: &Cf, name: &str) -> Option<String> {
    // SAFETY: plain type id.
    let st = unsafe { CFStringGetTypeID() };
    attr(el, name).filter(|v| v.is(st)).map(|v| cf_string(v.0))
}

fn children(el: &Cf) -> Vec<Cf> {
    // SAFETY: plain type ids.
    let (at, et) = unsafe { (CFArrayGetTypeID(), AXUIElementGetTypeID()) };
    let Some(arr) = attr(el, "AXChildren").filter(|a| a.is(at)) else {
        return Vec::new();
    };
    // SAFETY: a CFArray; each value is borrowed, so retain what we keep.
    let n = unsafe { CFArrayGetCount(arr.0) };
    (0..n)
        .filter_map(|i| {
            let v = unsafe { CFArrayGetValueAtIndex(arr.0, i) };
            (!v.is_null() && unsafe { CFGetTypeID(v) } == et).then(|| Cf(unsafe { CFRetain(v) }))
        })
        .collect()
}

/// The focused window of an app, as an AX element.
fn focused_window(app: &Cf) -> Option<Cf> {
    // SAFETY: plain type id.
    let et = unsafe { AXUIElementGetTypeID() };
    attr(app, "AXFocusedWindow")
        .or_else(|| attr(app, "AXMainWindow"))
        .filter(|w| w.is(et))
}

/// Breadth-first search for the first `AXWebArea` under `root`.
fn find_web_area(root: &Cf) -> Option<Cf> {
    let mut queue = std::collections::VecDeque::from([root.clone()]);
    let mut seen = 0;
    while let Some(el) = queue.pop_front() {
        seen += 1;
        if seen > WEB_AREA_NODES {
            return None;
        }
        if attr_string(&el, "AXRole").as_deref() == Some("AXWebArea") {
            return Some(el);
        }
        queue.extend(children(&el));
    }
    None
}

fn url_of(web: &Cf) -> Option<String> {
    // SAFETY: plain type ids.
    let (ut, st) = unsafe { (CFURLGetTypeID(), CFStringGetTypeID()) };
    let v = attr(web, "AXURL")?;
    if v.is(ut) {
        // SAFETY: a CFURL; the returned string is borrowed from it.
        let s = unsafe { CFURLGetString(v.0) };
        return (!s.is_null()).then(|| cf_string(s));
    }
    v.is(st).then(|| cf_string(v.0))
}

/// Is a window at `layer` with bounds `r` an app's window? Normal windows
/// are layer 0. Some full-screen games (Minecraft via LWJGL, for one) draw
/// into one display-sized window at a raised level (25) instead; it counts
/// while it covers a whole display and sits below our covers. The menu
/// bar, Dock and other system UI at raised levels never cover a display.
pub(crate) fn is_app_window(layer: f64, r: Rect) -> bool {
    layer == 0.0 || (layer > 0.0 && layer < crate::mac::overlay::LEVEL as f64 && covers_display(r))
}

/// The top app window of `pid`: (id, bounds in Quartz points).
fn top_window(pid: i32) -> Option<(WindowId, Rect)> {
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
    arr.iter().find_map(|d| {
        if num(&d, "kCGWindowOwnerPID")? as i32 != pid {
            return None;
        }
        let layer = num(&d, "kCGWindowLayer")?;
        let id = num(&d, "kCGWindowNumber")? as u64;
        let b = d
            .objectForKey(&NSString::from_str("kCGWindowBounds"))?
            .downcast::<NSDictionary>()
            .ok()?;
        // SAFETY: the bounds dictionary maps NSString keys to NSNumbers.
        let b: &NSDictionary<NSString, AnyObject> =
            unsafe { &*((&*b) as *const NSDictionary).cast() };
        let r = RectF {
            x: num(b, "X")?,
            y: num(b, "Y")?,
            w: num(b, "Width")?,
            h: num(b, "Height")?,
        };
        // Tiny helper windows (tooltips, status items) are not "the window".
        let r = r.outer();
        (r.w >= 64 && r.h >= 64 && is_app_window(layer, r)).then_some((WindowId(id), r))
    })
}

/// Does `r` cover a whole display?
pub(crate) fn covers_display(r: Rect) -> bool {
    let mut ids: [CGDirectDisplayID; 16] = [0; 16];
    let mut n = 0u32;
    // SAFETY: valid buffers of the given size.
    if unsafe { CGGetActiveDisplayList(16, ids.as_mut_ptr(), &mut n) }.0 != 0 {
        return false;
    }
    ids[..n as usize].iter().any(|id| {
        let b = CGDisplayBounds(*id);
        let d = RectF {
            x: b.origin.x,
            y: b.origin.y,
            w: b.size.width,
            h: b.size.height,
        }
        .outer();
        r.x <= d.x
            && r.y <= d.y
            && r.x + r.w as i32 >= d.x + d.w as i32
            && r.y + r.h as i32 >= d.y + d.h as i32
    })
}

/// The executable's file name (`Google Chrome`, `Safari`, `firefox`): what
/// app rules and [`is_browser`] match on.
pub(crate) fn exe_name(app: &objc2_app_kit::NSRunningApplication) -> String {
    app.executableURL()
        .and_then(|u| u.lastPathComponent())
        .map(|s| s.to_string())
        .or_else(|| app.localizedName().map(|s| s.to_string()))
        .unwrap_or_default()
}

/// A browser window's web area, kept between calls.
struct WebArea {
    window: WindowId,
    el: Option<Cf>,
    looked: Instant,
}

/// See the module docs.
pub struct MacContext {
    me: i32,
    trusted: bool,
    checked: Instant,
    web: Option<WebArea>,
    /// Chromium builds its AX tree only when asked; asked once per pid.
    asked: Vec<i32>,
}

impl Default for MacContext {
    fn default() -> Self {
        Self::new()
    }
}

impl MacContext {
    pub fn new() -> Self {
        // SAFETY: no arguments.
        let trusted = unsafe { AXIsProcessTrusted() };
        Self {
            me: std::process::id() as i32,
            trusted,
            checked: Instant::now(),
            web: None,
            asked: Vec::new(),
        }
    }

    /// Accessibility allowed (rechecked every [`TRUST_RECHECK`] while not).
    pub fn trusted(&mut self) -> bool {
        if !self.trusted && self.checked.elapsed() >= TRUST_RECHECK {
            self.checked = Instant::now();
            // SAFETY: no arguments.
            self.trusted = unsafe { AXIsProcessTrusted() };
            if self.trusted {
                eprintln!("[{}] accessibility allowed", crate::now_ms());
            }
        }
        self.trusted
    }

    fn app(&self, pid: i32) -> Option<Cf> {
        // SAFETY: returns an owned reference (or null).
        let app = Cf::take(unsafe { AXUIElementCreateApplication(pid) })?;
        // SAFETY: valid element.
        unsafe { AXUIElementSetMessagingTimeout(app.0, AX_TIMEOUT) };
        Some(app)
    }

    /// Ask Chromium-family browsers to expose their web content.
    fn ask_for_tree(&mut self, pid: i32, app: &Cf) {
        if self.asked.contains(&pid) {
            return;
        }
        self.asked.push(pid);
        if self.asked.len() > 64 {
            self.asked.remove(0);
        }
        let key = NSString::from_str("AXManualAccessibility");
        // SAFETY: valid element, key and CFBoolean.
        unsafe {
            AXUIElementSetAttributeValue(app.0, (&*key as *const NSString).cast(), kCFBooleanTrue)
        };
    }

    fn browser_url(&mut self, window: WindowId, win: &Cf) -> Option<String> {
        let stale = self.web.as_ref().is_none_or(|w| {
            w.window != window || (w.el.is_none() && w.looked.elapsed() >= Duration::from_secs(5))
        });
        if !stale
            && let Some(u) = self
                .web
                .as_ref()
                .and_then(|w| w.el.as_ref())
                .and_then(url_of)
        {
            return Some(u);
        }
        if !stale && self.web.as_ref().is_some_and(|w| w.el.is_none()) {
            return None;
        }
        let el = find_web_area(win);
        let url = el.as_ref().and_then(url_of);
        self.web = Some(WebArea {
            window,
            el,
            looked: Instant::now(),
        });
        url
    }
}

impl ContextSource for MacContext {
    fn foreground(&mut self) -> PlatformResult<Option<ForegroundInfo>> {
        let Some(app) = NSWorkspace::sharedWorkspace().frontmostApplication() else {
            return Ok(None);
        };
        let pid = app.processIdentifier();
        if pid == self.me {
            // Our own card or support screen took focus: not a context.
            return Ok(None);
        }
        let exe = exe_name(&app);
        let Some((window, bounds)) = top_window(pid) else {
            return Ok(None);
        };
        let fullscreen = covers_display(bounds);
        let (mut title, mut url) = (String::new(), None);
        if self.trusted()
            && let Some(ax) = self.app(pid)
        {
            let browser = is_browser(&exe);
            if browser {
                self.ask_for_tree(pid, &ax);
            }
            if let Some(w) = focused_window(&ax) {
                title = attr_string(&w, "AXTitle").unwrap_or_default();
                if browser {
                    url = self.browser_url(window, &w);
                }
            }
        }
        Ok(Some(ForegroundInfo {
            window,
            pid: pid as u32,
            exe,
            title,
            bounds,
            fullscreen,
            url,
        }))
    }

    fn visible_text(&mut self, max_chars: usize) -> PlatformResult<String> {
        let mut out = String::new();
        if !self.trusted() {
            return Ok(out);
        }
        let Some(front) = NSWorkspace::sharedWorkspace().frontmostApplication() else {
            return Ok(out);
        };
        let pid = front.processIdentifier();
        if pid == self.me {
            return Ok(out);
        }
        let Some(win) = self.app(pid).as_ref().and_then(focused_window) else {
            return Ok(out);
        };
        // Depth-first, document order; text roles only.
        let mut stack: Vec<(Cf, usize)> = vec![(win, 0)];
        let mut seen = 0;
        while let Some((el, depth)) = stack.pop() {
            seen += 1;
            if seen > TEXT_NODES || out.chars().count() >= max_chars {
                break;
            }
            let role = attr_string(&el, "AXRole").unwrap_or_default();
            let text = match role.as_str() {
                "AXStaticText" | "AXTextField" | "AXTextArea" | "AXHeading" | "AXLink" => {
                    attr_string(&el, "AXValue")
                        .filter(|s| !s.is_empty())
                        .or_else(|| attr_string(&el, "AXTitle"))
                        .or_else(|| attr_string(&el, "AXDescription"))
                }
                "AXImage" => attr_string(&el, "AXDescription"),
                _ => None,
            };
            if let Some(t) = text.filter(|t| !t.trim().is_empty()) {
                out.push_str(t.trim());
                out.push('\n');
            }
            if depth < TEXT_DEPTH && role != "AXStaticText" {
                let mut kids = children(&el);
                kids.reverse();
                stack.extend(kids.into_iter().map(|k| (k, depth + 1)));
            }
        }
        if out.chars().count() > max_chars {
            out = out.chars().take(max_chars).collect();
        }
        Ok(out)
    }
}
