//! Windows [`ContextSource`]: foreground window via Win32, browser URL and
//! visible text via UI Automation.
//!
//! Must be created and used on one thread (it initialises COM there).

use blockit_core::platform::{
    ContextSource, ForegroundInfo, PlatformError, PlatformResult, Rect, WindowId,
};
use blockit_detect::context::is_browser;
use std::collections::HashMap;
use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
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
use windows::core::{Interface, PWSTR, w};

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
            // Cached values only, no live element references: one round trip.
            text_cache
                .SetAutomationElementMode(AutomationElementMode_None)
                .map_err(err)?;
            Ok(Self {
                uia,
                edit_cond,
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
            let hwnd = GetForegroundWindow();
            if hwnd.is_invalid() {
                return Ok(String::new());
            }
            let root = self.uia.ElementFromHandle(hwnd).map_err(err)?;
            let all = root
                .FindAllBuildCache(TreeScope_Descendants, &self.text_cond, &self.text_cache)
                .map_err(err)?;
            let n = all.Length().map_err(err)?;
            let mut out = String::new();
            for i in 0..n {
                let Ok(el) = all.GetElement(i) else { continue };
                if el.CachedIsOffscreen().is_ok_and(|b| b.as_bool()) {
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
}
