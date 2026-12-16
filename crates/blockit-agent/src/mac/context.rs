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
    fn AXUIElementCopyParameterizedAttributeValue(
        el: CFTypeRef,
        attr: CFTypeRef,
        param: CFTypeRef,
        out: *mut CFTypeRef,
    ) -> i32;
    fn AXValueCreate(kind: u32, value: *const c_void) -> CFTypeRef;
    fn AXValueGetValue(v: CFTypeRef, kind: u32, out: *mut c_void) -> bool;
    fn AXValueGetTypeID() -> usize;
}

// AXValueType (AXValue.h).
const AX_VALUE_CGPOINT: u32 = 1;
const AX_VALUE_CGSIZE: u32 = 2;
const AX_VALUE_CGRECT: u32 = 3;
const AX_VALUE_CFRANGE: u32 = 4;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct CfRange {
    location: isize,
    length: isize,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Pt {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Rc {
    origin: Pt,
    size: Pt,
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
/// Text elements kept for one word locate (each may cost a few AX calls).
const LOCATE_NODES: usize = 1500;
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

/// An element's frame (`AXPosition` + `AXSize`), Quartz global points.
fn frame_of(el: &Cf) -> Option<Rect> {
    // SAFETY: plain type id.
    let vt = unsafe { AXValueGetTypeID() };
    let mut p = Pt::default();
    let mut z = Pt::default();
    let pos = attr(el, "AXPosition").filter(|v| v.is(vt))?;
    let size = attr(el, "AXSize").filter(|v| v.is(vt))?;
    // SAFETY: AXValues of the asked type, written into matching structs.
    let ok = unsafe {
        AXValueGetValue(pos.0, AX_VALUE_CGPOINT, (&mut p as *mut Pt).cast())
            && AXValueGetValue(size.0, AX_VALUE_CGSIZE, (&mut z as *mut Pt).cast())
    };
    ok.then(|| rect_f(Rc { origin: p, size: z }))
}

fn rect_f(r: Rc) -> Rect {
    RectF {
        x: r.origin.x,
        y: r.origin.y,
        w: r.size.x,
        h: r.size.y,
    }
    .outer()
}

/// Screen box of UTF-16 range `at..at+len` of a text element.
fn bounds_for_range(el: &Cf, at: usize, len: usize) -> Option<Rect> {
    let range = CfRange {
        location: at as isize,
        length: len as isize,
    };
    // SAFETY: an AXValue wrapping a CFRange (copied in).
    let param =
        Cf::take(unsafe { AXValueCreate(AX_VALUE_CFRANGE, (&range as *const CfRange).cast()) })?;
    let key = NSString::from_str("AXBoundsForRange");
    let mut out: CFTypeRef = std::ptr::null();
    // SAFETY: valid element, key and parameter; one owned reference out.
    let e = unsafe {
        AXUIElementCopyParameterizedAttributeValue(
            el.0,
            (&*key as *const NSString).cast(),
            param.0,
            &mut out,
        )
    };
    let v = Cf::take(out).filter(|_| e == 0)?;
    // SAFETY: plain type id.
    if !v.is(unsafe { AXValueGetTypeID() }) {
        return None;
    }
    let mut r = Rc::default();
    // SAFETY: an AXValue; false unless it holds a CGRect.
    unsafe { AXValueGetValue(v.0, AX_VALUE_CGRECT, (&mut r as *mut Rc).cast()) }
        .then(|| rect_f(r))
        .filter(|r| r.w > 0 && r.h > 0)
}

/// Where `word` stands alone in `text` (ASCII case ignored): UTF-16
/// offset and length of each hit.
fn word_hits(text: &str, word: &str) -> Vec<(usize, usize)> {
    let hay = text.to_ascii_lowercase();
    let needle = word.to_ascii_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let alnum_at = |i: usize| hay[i..].chars().next().is_some_and(char::is_alphanumeric);
    let alnum_before = |i: usize| {
        hay[..i]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
    };
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = hay[from..].find(&needle).map(|i| i + from) {
        let end = i + needle.len();
        if !alnum_before(i) && (end >= hay.len() || !alnum_at(end)) {
            out.push((
                text[..i].encode_utf16().count(),
                text[i..end].encode_utf16().count(),
            ));
        }
        from = end;
    }
    out
}

/// `r` cut to `view`, if anything is left.
fn clip(r: Rect, view: Rect) -> Option<Rect> {
    let x0 = r.x.max(view.x);
    let y0 = r.y.max(view.y);
    let x1 = (r.x + r.w as i32).min(view.x + view.w as i32);
    let y1 = (r.y + r.h as i32).min(view.y + view.h as i32);
    (x1 - x0 >= 2 && y1 - y0 >= 2).then(|| Rect {
        x: x0,
        y: y0,
        w: (x1 - x0) as u32,
        h: (y1 - y0) as u32,
    })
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
        let browser = is_browser(&exe_name(&front));
        let Some(win) = self.app(pid).as_ref().and_then(focused_window) else {
            return Ok(out);
        };
        // Depth-first, document order; text roles only. In a browser, text
        // outside the page counts only from fields (what was typed in the
        // address bar): the suggestion list under it repeats the typed word
        // in every row, which read as a heavily explicit page and blocked
        // the window. Those rows still get word boxes (`visible_words`).
        let mut stack: Vec<(Cf, usize, bool)> = vec![(win, 0, !browser)];
        let mut seen = 0;
        while let Some((el, depth, page)) = stack.pop() {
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
            let page = page || role == "AXWebArea";
            let field = matches!(role.as_str(), "AXTextField" | "AXTextArea" | "AXComboBox");
            if let Some(t) = text.filter(|t| !t.trim().is_empty() && (page || field)) {
                out.push_str(t.trim());
                out.push('\n');
            }
            if depth < TEXT_DEPTH && role != "AXStaticText" {
                let mut kids = children(&el);
                kids.reverse();
                stack.extend(kids.into_iter().map(|k| (k, depth + 1, page)));
            }
        }
        if out.chars().count() > max_chars {
            out = out.chars().take(max_chars).collect();
        }
        Ok(out)
    }

    /// S19b: boxes over the explicit words in the front window: the page
    /// and the window's own fields (address bar, a site's search box).
    /// Text elements come from the same walk as [`Self::visible_text`];
    /// `AXBoundsForRange` gives each word's screen box. Boxes are cut to
    /// the web area (page text) or the window (everything else), so text
    /// scrolled out of view gets none.
    fn visible_words(
        &mut self,
        window: WindowId,
        pick: &mut dyn FnMut(&str) -> Vec<String>,
        max: usize,
    ) -> PlatformResult<Option<Vec<Rect>>> {
        if !self.trusted() {
            return Ok(None);
        }
        let Some(front) = NSWorkspace::sharedWorkspace().frontmostApplication() else {
            return Ok(None);
        };
        let pid = front.processIdentifier();
        if pid == self.me {
            return Ok(None);
        }
        // Only the window the agent judged, while it is still in front.
        let Some((id, bounds)) = top_window(pid) else {
            return Ok(None);
        };
        if id != window {
            return Ok(None);
        }
        let Some(win) = self.app(pid).as_ref().and_then(focused_window) else {
            return Ok(None);
        };
        // Text elements, each with the area it shows in.
        let mut nodes: Vec<(Cf, String, Rect)> = Vec::new();
        let mut stack: Vec<(Cf, usize, Rect)> = vec![(win, 0, bounds)];
        let mut seen = 0;
        while let Some((el, depth, view)) = stack.pop() {
            seen += 1;
            if seen > TEXT_NODES || nodes.len() >= LOCATE_NODES {
                break;
            }
            let role = attr_string(&el, "AXRole").unwrap_or_default();
            if matches!(
                role.as_str(),
                "AXStaticText" | "AXTextField" | "AXTextArea" | "AXComboBox"
            ) && let Some(t) = attr_string(&el, "AXValue").filter(|t| !t.trim().is_empty())
            {
                nodes.push((el.clone(), t, view));
            }
            if depth < TEXT_DEPTH && role != "AXStaticText" {
                let view = if role == "AXWebArea" {
                    frame_of(&el).and_then(|f| clip(f, view)).unwrap_or(view)
                } else {
                    view
                };
                let mut kids = children(&el);
                kids.reverse();
                stack.extend(kids.into_iter().map(|k| (k, depth + 1, view)));
            }
        }
        let all: String = nodes
            .iter()
            .map(|(_, t, _)| t.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let words = pick(&all);
        let mut out = Vec::new();
        if words.is_empty() {
            return Ok(Some(out));
        }
        for (el, text, view) in &nodes {
            for w in &words {
                for (at, len) in word_hits(text, w) {
                    if let Some(r) = bounds_for_range(el, at, len).and_then(|r| clip(r, *view)) {
                        out.push(r);
                        if out.len() >= max {
                            return Ok(Some(out));
                        }
                    }
                }
            }
        }
        Ok(Some(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_hits_whole_words_only() {
        assert_eq!(
            word_hits("Porn, PORN and pornography", "porn"),
            vec![(0, 4), (6, 4)]
        );
        assert_eq!(word_hits("é porn", "porn"), vec![(2, 4)]);
        assert!(word_hits("classic", "ass").is_empty());
    }

    #[test]
    fn clip_cuts_to_the_view() {
        let v = Rect {
            x: 0,
            y: 100,
            w: 500,
            h: 400,
        };
        let r = Rect {
            x: 10,
            y: 90,
            w: 50,
            h: 20,
        };
        assert_eq!(
            clip(r, v),
            Some(Rect {
                x: 10,
                y: 100,
                w: 50,
                h: 10
            })
        );
        assert_eq!(
            clip(
                Rect {
                    x: 10,
                    y: 10,
                    w: 50,
                    h: 20
                },
                v
            ),
            None
        );
    }
}
