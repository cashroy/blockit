//! Windows [`ContextSource`]: foreground window via Win32, browser URL and
//! visible text via UI Automation.
//!
//! Must be created and used on one thread (it initialises COM there).

use blockit_core::platform::{
    ContextSource, ForegroundInfo, PlatformError, PlatformResult, Rect, WindowId,
};
use blockit_detect::context::is_browser;
use std::collections::HashMap;
use windows::Win32::Foundation::{CloseHandle, HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetUBound, SafeArrayUnaccessData,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId,
};
use windows::core::{BSTR, Interface, PWSTR, w};

/// Most text read from a page's visible ranges for word blur (S16b).
const MAX_VISIBLE_CHARS: i32 = 20_000;

/// UIA cross-process calls give up after this long (a hung app must not
/// stall the agent).
const UIA_TIMEOUT_MS: u32 = 1500;

fn err(e: windows::core::Error) -> PlatformError {
    PlatformError::Other(e.to_string())
}

fn i4(v: i32) -> VARIANT {
    let mut var = VARIANT::default();
    // SAFETY: writing the tag and the matching union member of a zeroed VARIANT.
    unsafe {
        let inner = &mut *var.Anonymous.Anonymous;
        inner.vt = VT_I4;
        inner.Anonymous.lVal = v;
    }
    var
}

#[derive(Debug)]
pub struct WinContext {
    uia: IUIAutomation,
    edit_cond: IUIAutomationCondition,
    doc_cond: IUIAutomationCondition,
    text_cond: IUIAutomationCondition,
    text_cache: IUIAutomationCacheRequest,
    /// Address-bar value pattern of the last browser window we looked at.
    url_bar: Option<(usize, IUIAutomationValuePattern)>,
    exe_names: HashMap<u32, String>,
}

impl WinContext {
    pub fn new() -> PlatformResult<Self> {
        // SAFETY: plain COM/UIA calls on this thread.
        unsafe {
            // S_FALSE (already initialised) is fine; a different apartment is
            // fine too for a UIA client.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let uia: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(err)?;
            if let Ok(u2) = uia.cast::<IUIAutomation2>() {
                let _ = u2.SetConnectionTimeout(UIA_TIMEOUT_MS);
                let _ = u2.SetTransactionTimeout(UIA_TIMEOUT_MS);
            }
            let ctype = |id: UIA_CONTROLTYPE_ID| {
                uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &i4(id.0))
            };
            let edit_cond = ctype(UIA_EditControlTypeId).map_err(err)?;
            let doc_cond = ctype(UIA_DocumentControlTypeId).map_err(err)?;
            let mut text_cond = ctype(UIA_TextControlTypeId).map_err(err)?;
            for id in [
                UIA_HyperlinkControlTypeId,
                UIA_ImageControlTypeId, // alt text
                UIA_ListItemControlTypeId,
            ] {
                text_cond = uia
                    .CreateOrCondition(&text_cond, &ctype(id).map_err(err)?)
                    .map_err(err)?;
            }
            let text_cache = uia.CreateCacheRequest().map_err(err)?;
            text_cache.AddProperty(UIA_NamePropertyId).map_err(err)?;
            text_cache
                .AddProperty(UIA_IsOffscreenPropertyId)
                .map_err(err)?;
            text_cache
                .AddProperty(UIA_BoundingRectanglePropertyId)
                .map_err(err)?;
            // Cached values only, no live element references: one round trip.
            text_cache
                .SetAutomationElementMode(AutomationElementMode_None)
                .map_err(err)?;
            Ok(Self {
                uia,
                edit_cond,
                doc_cond,
                text_cond,
                text_cache,
                url_bar: None,
                exe_names: HashMap::new(),
            })
        }
    }

    fn exe_name(&mut self, pid: u32) -> String {
        if let Some(n) = self.exe_names.get(&pid) {
            return n.clone();
        }
        let name = exe_name_uncached(pid).unwrap_or_default();
        if self.exe_names.len() > 128 {
            self.exe_names.clear();
        }
        self.exe_names.insert(pid, name.clone());
        name
    }

    fn browser_url(&mut self, hwnd: HWND) -> Option<String> {
        let key = hwnd.0 as usize;
        if let Some((h, vp)) = &self.url_bar
            && *h == key
        {
            // SAFETY: COM call on a live interface.
            if let Ok(v) = unsafe { vp.CurrentValue() } {
                return Some(v.to_string());
            }
        }
        self.url_bar = None;
        // SAFETY: COM calls; hwnd came from GetForegroundWindow.
        let vp: IUIAutomationValuePattern = unsafe {
            let root = self.uia.ElementFromHandle(hwnd).ok()?;
            // The address bar is the first edit box in every major browser.
            let edit = root
                .FindFirst(TreeScope_Descendants, &self.edit_cond)
                .ok()?;
            edit.GetCurrentPatternAs(UIA_ValuePatternId).ok()?
        };
        // SAFETY: as above.
        let v = unsafe { vp.CurrentValue() }.ok()?.to_string();
        self.url_bar = Some((key, vp));
        Some(v)
    }
}

pub(crate) fn exe_name_uncached(pid: u32) -> Option<String> {
    // SAFETY: handle is closed before returning; buffer length is passed in.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let r =
            QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        r.ok()?;
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        Some(path.rsplit(['\\', '/']).next().unwrap_or("").to_string())
    }
}

fn window_text(hwnd: HWND) -> String {
    // SAFETY: buffer length is passed in.
    unsafe {
        let n = GetWindowTextLengthW(hwnd);
        if n <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..got.max(0) as usize])
    }
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: buffer length is passed in.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn pid_of(hwnd: HWND) -> u32 {
    let mut pid = 0;
    // SAFETY: out-pointer to a local.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// Window bounds and whether it covers its whole monitor.
fn bounds(hwnd: HWND) -> (Rect, bool) {
    let mut r = RECT::default();
    // SAFETY: out-pointers to locals.
    unsafe {
        if GetWindowRect(hwnd, &mut r).is_err() {
            return (Rect::default(), false);
        }
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let full = GetMonitorInfoW(mon, &mut mi).as_bool() && r == mi.rcMonitor;
        let rect = Rect {
            x: r.left,
            y: r.top,
            w: (r.right - r.left).max(0) as u32,
            h: (r.bottom - r.top).max(0) as u32,
        };
        (rect, full)
    }
}

/// Read a SAFEARRAY of doubles (`x, y, w, h` per rect) from
/// `GetBoundingRectangles` and free it.
fn rects_from(sa: *mut SAFEARRAY, out: &mut Vec<Rect>) {
    if sa.is_null() {
        return;
    }
    // SAFETY: `sa` is a 1-D SAFEARRAY of VT_R8 owned by us (UIA hands it
    // over); it is accessed within bounds and destroyed once.
    unsafe {
        if let Ok(ub) = SafeArrayGetUBound(sa, 1) {
            let n = (ub + 1).max(0) as usize;
            let mut data: *mut core::ffi::c_void = std::ptr::null_mut();
            if n >= 4 && SafeArrayAccessData(sa, &mut data).is_ok() {
                let v = std::slice::from_raw_parts(data as *const f64, n);
                for q in v.as_chunks::<4>().0 {
                    if q[2] >= 1.0 && q[3] >= 1.0 {
                        out.push(Rect {
                            x: q[0].floor() as i32,
                            y: q[1].floor() as i32,
                            w: q[2].ceil() as u32,
                            h: q[3].ceil() as u32,
                        });
                    }
                }
                let _ = SafeArrayUnaccessData(sa);
            }
        }
        let _ = SafeArrayDestroy(sa);
    }
}

/// The part of `r` inside `clip`, if any.
fn clip(r: Rect, clip: Rect) -> Option<Rect> {
    let x0 = r.x.max(clip.x);
    let y0 = r.y.max(clip.y);
    let x1 = (r.x + r.w as i32).min(clip.x + clip.w as i32);
    let y1 = (r.y + r.h as i32).min(clip.y + clip.h as i32);
    (x1 > x0 && y1 > y0).then(|| Rect {
        x: x0,
        y: y0,
        w: (x1 - x0) as u32,
        h: (y1 - y0) as u32,
    })
}

/// Screen rects of the whole word `want` (bare, lower case) that `found`
/// (a `FindText` result) matched, or `None` when it is only part of a longer
/// word ("porn" inside "pornography" is found, and boxed, as its own word).
///
/// The box comes from the enclosing *word* range, not from `found` itself:
/// Edge's `FindText` ranges can report rects a few characters off the text
/// they matched (seen 2026-12-06: two letters right, so "po" showed and the
/// box covered part of the next word), while word ranges are right. The word
/// is looked for at the found start and a few characters either side.
///
/// # Safety
/// UI Automation calls on a live range.
unsafe fn word_rects(found: &IUIAutomationTextRange, want: &str) -> Option<Vec<Rect>> {
    let rects = |r: &IUIAutomationTextRange| {
        let mut rs = Vec::new();
        if let Ok(sa) = unsafe { r.GetBoundingRectangles() } {
            rects_from(sa, &mut rs);
        }
        rs
    };
    for d in [0, -1, -2, -3, 1, 2, 3] {
        let p = unsafe { found.Clone() }.ok()?;
        if d != 0 && unsafe { p.Move(TextUnit_Character, d) }.is_err() {
            continue;
        }
        if unsafe { p.ExpandToEnclosingUnit(TextUnit_Word) }.is_err() {
            // No word units: trust the found range.
            return Some(rects(found));
        }
        let Ok(t) = (unsafe { p.GetText(64) }) else {
            continue;
        };
        if bare(&t.to_string()) == want {
            return Some(rects(&p));
        }
    }
    None
}

/// Letters and digits only, lower case (to compare a found word).
/// The page's viewport as one text range, from hit tests: the earliest
/// start and latest end of the text under a grid of points (left edge,
/// middle and right edge, five heights; fixed headers or side bars under
/// one point don't cut the range short). Chromium's GetVisibleRanges walks
/// the whole page (seconds on a long Wikipedia article); these hit tests
/// cost a few ms. `None`: no text under any point.
///
/// # Safety
/// COM calls on an interface created on this thread.
unsafe fn viewport_range(
    tp: &IUIAutomationTextPattern,
    view: Rect,
) -> Option<IUIAutomationTextRange> {
    unsafe {
        let mut viewport: Option<IUIAutomationTextRange> = None;
        let mut last: Option<IUIAutomationTextRange> = None;
        for fy in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
            for fx in [0.0f32, 0.5, 1.0] {
                let x = view.x + 2 + ((view.w as f32 - 5.0) * fx) as i32;
                let y = view.y + 2 + ((view.h as f32 - 5.0) * fy) as i32;
                let Ok(r) = tp.RangeFromPoint(POINT { x, y }) else {
                    continue;
                };
                match &viewport {
                    None => viewport = r.Clone().ok(),
                    Some(v) => {
                        if v.CompareEndpoints(
                            TextPatternRangeEndpoint_Start,
                            &r,
                            TextPatternRangeEndpoint_Start,
                        )
                        .is_ok_and(|c| c > 0)
                        {
                            let _ = v.MoveEndpointByRange(
                                TextPatternRangeEndpoint_Start,
                                &r,
                                TextPatternRangeEndpoint_Start,
                            );
                        }
                    }
                }
                let later = last.as_ref().is_none_or(|l| {
                    l.CompareEndpoints(
                        TextPatternRangeEndpoint_End,
                        &r,
                        TextPatternRangeEndpoint_End,
                    )
                    .is_ok_and(|c| c < 0)
                });
                if later {
                    last = Some(r);
                }
            }
        }
        let (v, l) = (viewport?, last?);
        let _ = v.MoveEndpointByRange(
            TextPatternRangeEndpoint_End,
            &l,
            TextPatternRangeEndpoint_End,
        );
        // A degenerate range: hit tests found no text.
        if v.GetText(2).is_ok_and(|t| t.is_empty()) {
            return None;
        }
        Some(v)
    }
}

/// The document's on-screen rectangle.
///
/// # Safety
/// COM calls on an interface created on this thread.
unsafe fn doc_view(doc: &IUIAutomationElement) -> PlatformResult<Rect> {
    let view = unsafe { doc.CurrentBoundingRectangle() }.map_err(err)?;
    Ok(Rect {
        x: view.left,
        y: view.top,
        w: (view.right - view.left).max(0) as u32,
        h: (view.bottom - view.top).max(0) as u32,
    })
}

fn bare(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

impl ContextSource for WinContext {
    fn foreground(&mut self) -> PlatformResult<Option<ForegroundInfo>> {
        // SAFETY: no arguments.
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.is_invalid() {
            return Ok(None);
        }
        let mut pid = pid_of(hwnd);
        let mut exe = self.exe_name(pid);
        // UWP apps live in a CoreWindow child of ApplicationFrameHost.
        if exe.eq_ignore_ascii_case("ApplicationFrameHost.exe")
            // SAFETY: class name is a static wide string.
            && let Ok(child) = unsafe { FindWindowExW(Some(hwnd), None, w!("Windows.UI.Core.CoreWindow"), None) }
        {
            pid = pid_of(child);
            exe = self.exe_name(pid);
        }
        let class = class_name(hwnd);
        let (rect, covers_monitor) = bounds(hwnd);
        let desktop = matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd");
        let url = if is_browser(&exe) {
            self.browser_url(hwnd)
        } else {
            None
        };
        Ok(Some(ForegroundInfo {
            window: WindowId(hwnd.0 as usize as u64),
            pid,
            exe,
            title: window_text(hwnd),
            bounds: rect,
            fullscreen: covers_monitor && !desktop,
            url,
        }))
    }

    fn visible_text(&mut self, max_chars: usize) -> PlatformResult<String> {
        // SAFETY: COM calls on interfaces created on this thread.
        unsafe {
            // `--probe` only: read another window without focusing it.
            let hwnd = std::env::var("BLOCKIT_PROBE_HWND")
                .ok()
                .and_then(|v| v.parse::<isize>().ok())
                .map_or_else(|| GetForegroundWindow(), |h| HWND(h as *mut _));
            let all_text = std::env::var_os("BLOCKIT_PROBE_ALL_TEXT").is_some();
            if hwnd.is_invalid() {
                return Ok(String::new());
            }
            let root = self.uia.ElementFromHandle(hwnd).map_err(err)?;
            // S17c: a page (browsers, Electron apps such as chat apps): the
            // text of its viewport range from hit tests, ~10x cheaper than
            // walking every text element (a long chat or article has
            // thousands, scrolled-out ones included).
            if !all_text
                && let Ok(doc) = root.FindFirst(TreeScope_Descendants, &self.doc_cond)
                && let Ok(tp) =
                    doc.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                && let Ok(view) = doc_view(&doc)
                && view.w > 0
                && view.h > 0
                && let Some(r) = viewport_range(&tp, view)
                && let Ok(t) = r.GetText(max_chars.min(i32::MAX as usize) as i32)
            {
                let mut out = t.to_string();
                // Text outside the page (side panels of some apps) still
                // comes from the element walk below only when the page
                // gave none.
                if std::env::var_os("BLOCKIT_DEBUG_WORDS").is_some() {
                    eprintln!("[debug] page text from the viewport range: {} chars", out.len());
                }
                if !out.trim().is_empty() {
                    if out.len() > max_chars {
                        let mut cut = max_chars;
                        while !out.is_char_boundary(cut) {
                            cut -= 1;
                        }
                        out.truncate(cut);
                    }
                    return Ok(out);
                }
            }
            let all = root
                .FindAllBuildCache(TreeScope_Descendants, &self.text_cond, &self.text_cache)
                .map_err(err)?;
            let n = all.Length().map_err(err)?;
            // Only text inside the window (S16b): Electron apps such as the
            // Claude app expose a whole chat, scrolled-out history included,
            // and don't mark it off screen. Text an app gives no rect for is
            // kept.
            let mut win = RECT::default();
            let _ = GetWindowRect(hwnd, &mut win);
            let mut out = String::new();
            for i in 0..n {
                let Ok(el) = all.GetElement(i) else { continue };
                if el.CachedIsOffscreen().is_ok_and(|b| b.as_bool()) {
                    continue;
                }
                if !all_text
                    && let Ok(r) = el.CachedBoundingRectangle()
                    && r.right > r.left
                    && r.bottom > r.top
                    && (r.right <= win.left
                        || r.left >= win.right
                        || r.bottom <= win.top
                        || r.top >= win.bottom)
                {
                    continue;
                }
                let Ok(name) = el.CachedName() else { continue };
                if name.is_empty() {
                    continue;
                }
                out.push_str(&name.to_string());
                out.push('\n');
                if out.len() >= max_chars {
                    let mut cut = max_chars;
                    while !out.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    out.truncate(cut);
                    break;
                }
            }
            Ok(out)
        }
    }

    fn visible_words(
        &mut self,
        window: WindowId,
        pick: &mut dyn FnMut(&str) -> Vec<String>,
        max: usize,
    ) -> PlatformResult<Option<Vec<Rect>>> {
        // SAFETY: COM calls on interfaces created on this thread.
        unsafe {
            let t_start = std::time::Instant::now();
            // Only the window the agent judged, and only while it is in
            // front (a re-locate can fire just after a focus change).
            let hwnd = GetForegroundWindow();
            if hwnd.is_invalid() || hwnd.0 as usize as u64 != window.0 {
                return Ok(None);
            }
            let root = self.uia.ElementFromHandle(hwnd).map_err(err)?;
            // The page: the first document in the window (Chromium and
            // Firefox expose only the active tab's).
            let Ok(doc) = root.FindFirst(TreeScope_Descendants, &self.doc_cond) else {
                return Ok(None);
            };
            let Ok(tp) = doc.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
            else {
                return Ok(None);
            };
            // Boxes never go outside the page's viewport (under the toolbar).
            let view = doc_view(&doc)?;
            let dbg = std::env::var_os("BLOCKIT_DEBUG_WORDS").is_some();
            let t_ranges = std::time::Instant::now();
            // The viewport as one range, from hit tests (see
            // `viewport_range`). Fallback: GetVisibleRanges.
            let viewport = viewport_range(&tp, view);
            let ranges: Vec<IUIAutomationTextRange> = match viewport {
                Some(r) => vec![r],
                None => {
                    let rs = tp.GetVisibleRanges().map_err(err)?;
                    let n = rs.Length().map_err(err)?;
                    (0..n).filter_map(|i| rs.GetElement(i).ok()).collect()
                }
            };
            let t_text = std::time::Instant::now();
            let mut parts: Vec<(IUIAutomationTextRange, String)> = Vec::new();
            let mut all = String::new();
            let mut budget = MAX_VISIBLE_CHARS;
            for r in ranges {
                if budget <= 0 {
                    break;
                }
                let Ok(t) = r.GetText(budget) else { continue };
                let t = t.to_string();
                budget -= t.len() as i32;
                all.push_str(&t);
                all.push('\n');
                parts.push((r, t.to_lowercase()));
            }
            if dbg {
                eprintln!(
                    "[debug] doc {:.1} ms, ranges {:.1} ms ({} via {}), text {:.1} ms, {} chars",
                    (t_ranges - t_start).as_secs_f64() * 1000.0,
                    (t_text - t_ranges).as_secs_f64() * 1000.0,
                    parts.len(),
                    if parts.len() == 1 {
                        "hit tests"
                    } else {
                        "visible ranges"
                    },
                    t_text.elapsed().as_secs_f64() * 1000.0,
                    all.len()
                );
            }
            let words = pick(&all);
            let mut out = Vec::new();
            if words.is_empty() {
                return Ok(Some(out));
            }
            for (range, lower) in &parts {
                for w in &words {
                    let wl = w.to_lowercase();
                    if !lower.contains(&wl) {
                        continue;
                    }
                    let want = bare(w);
                    let Ok(from) = range.Clone() else { continue };
                    let needle = BSTR::from(w.as_str());
                    // Every occurrence inside this visible range.
                    for _ in 0..max {
                        let Ok(found) = from.FindText(&needle, false, true) else {
                            break;
                        };
                        if let Some(rs) = word_rects(&found, &want) {
                            out.extend(rs.into_iter().filter_map(|r| clip(r, view)));
                        }
                        if out.len() >= max
                            || from
                                .MoveEndpointByRange(
                                    TextPatternRangeEndpoint_Start,
                                    &found,
                                    TextPatternRangeEndpoint_End,
                                )
                                .is_err()
                        {
                            break;
                        }
                    }
                    if out.len() >= max {
                        out.truncate(max);
                        return Ok(Some(out));
                    }
                }
            }
            Ok(Some(out))
        }
    }
}
