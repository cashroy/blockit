//! Windows [`Overlay`]: covers blocked windows and regions.
//!
//! Per blocked window there are two top-level windows, both topmost, both
//! excluded from screen capture (`WDA_EXCLUDEFROMCAPTURE`, so S4's capture
//! never classifies our own cover) and neither ever takes focus:
//!
//! - **veil**: a solid `--tint` window, layered + `WS_EX_TRANSPARENT` so every
//!   click goes straight through. Its window region is the *visible* part of
//!   the target: the target's frame minus the normal windows above it in
//!   z-order. So a blocked window in the background never covers the app you
//!   switched to, and when you click it back to the front there is no flash
//!   (the veil is already topmost). A solid fill costs no pixel memory.
//! - **card**: the block card, drawn with Direct2D + DirectWrite into a small
//!   small DIB (corners filled with the veil's tint) and painted on
//!   `WM_PAINT`. A plain, non-layered window on purpose: Windows refuses
//!   `WDA_EXCLUDEFROMCAPTURE` for `UpdateLayeredWindow` windows. It takes
//!   clicks (its buttons) but is `WS_EX_NOACTIVATE`.
//!
//! "Blur" covers are one more veil-style window whose region is the union of
//! the rects (rounded). They never show the pixels underneath (privacy + no
//! leaks). S16b uses them for word boxes over single explicit words.
//!
//! Everything runs on the watcher thread. Window procedures only record
//! input into a thread-local and post [`WM_APP_INPUT`]; the message loop then
//! calls [`WinOverlay::handle_input`], so no state is borrowed re-entrantly.

use blockit_core::platform::{
    CardText, Cover, Overlay, OverlayEvent, PlatformError, PlatformResult, Rect, WindowId,
};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
    D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_LINE_SPACING_METHOD_UNIFORM, DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE,
    DWriteCreateFactory, IDWriteFactory, IDWriteFactory3, IDWriteFontCollection,
    IDWriteFontSetBuilder1, IDWriteTextLayout, IDWriteTextLayout1,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CombineRgn, CreateCompatibleDC,
    CreateDIBSection, CreateEllipticRgn, CreateRectRgn, CreateRoundRectRgn, CreateSolidBrush,
    DIB_RGB_COLORS, FillRgn,
    DeleteDC, DeleteObject, EndPaint, HBITMAP, HBRUSH, HGDIOBJ, HRGN, InvalidateRect,
    MONITOR_DEFAULTTONEAREST, MonitorFromWindow, NULLREGION, OffsetRgn, PAINTSTRUCT, RGN_AND,
    RGN_COPY, RGN_DIFF, RGN_OR, SRCCOPY, ScreenToClient, SelectObject, SetWindowRgn,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VIRTUAL_KEY, VK_CONTROL,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, PCWSTR, w};

/// Posted to the watcher thread: window positions may have changed.
pub const WM_APP_GEOMETRY: u32 = WM_APP + 1;
/// Posted to the watcher thread: the card got mouse input.
pub const WM_APP_INPUT: u32 = WM_APP + 2;
const WM_MOUSELEAVE_: u32 = 0x02A3;

// House style (design/theme.css).
const RED: u32 = 0xe10600;
const INK: u32 = 0x0b0b0b;
const PAPER: u32 = 0xffffff;
pub const TINT: u32 = 0xfff4f3;
/// Corner size of blur boxes (S16b word boxes are small: keep it soft).
const BLUR_RADIUS: i32 = 8;
/// S16e: blur boxes are ink with a red rim (the old veil tint was nearly
/// invisible on white pages and a pale block on dark ones). Boxes at least
/// [`BLUR_DOT_MIN`] on their short side (pictures) get the red dot.
pub const BLUR_FILL: u32 = INK;
const BLUR_RIM: i32 = 2;
const BLUR_DOT_MIN: i32 = 48;
const SOFT_ALPHA: f32 = 0.64;

/// Card layout in DIPs (CSS px at 100% scaling).
const CARD_W: f32 = 440.0;
const PAD: f32 = 28.0;
const RADIUS: f32 = 20.0;
const BORDER: f32 = 1.5;
const BTN_H: f32 = 56.0;
const BTN_PAD: f32 = 28.0;
const BTN_GAP: f32 = 12.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Input {
    Move(isize, i32, i32),
    Leave(isize),
    Click(isize, i32, i32),
}

thread_local! {
    static MAIN_TID: Cell<u32> = const { Cell::new(0) };
    static GEOMETRY_PENDING: Cell<bool> = const { Cell::new(false) };
    static INPUTS: RefCell<Vec<Input>> = const { RefCell::new(Vec::new()) };
    /// S16e: the blur window's boxes (client px), for painting.
    static BLUR_RECTS: RefCell<Vec<RECT>> = const { RefCell::new(Vec::new()) };
    /// Button rects (card client px) per card window, for the hand cursor.
    static HOT: RefCell<HashMap<isize, Vec<RECT>>> = RefCell::new(HashMap::new());
    /// Target windows we follow (LOCATIONCHANGE filter).
    static TARGETS: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
    /// Rendered card bitmap per card window, painted on WM_PAINT.
    static BITMAPS: RefCell<HashMap<isize, HBITMAP>> = RefCell::new(HashMap::new());
}

/// Paint the card's cached bitmap.
fn paint_card(hwnd: HWND) {
    let bmp = BITMAPS
        .try_with(|b| {
            b.try_borrow()
                .ok()
                .and_then(|b| b.get(&(hwnd.0 as isize)).copied())
        })
        .ok()
        .flatten();
    // SAFETY: standard paint cycle on our own window.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        if let Some(bmp) = bmp {
            let mem = CreateCompatibleDC(Some(hdc));
            let old = SelectObject(mem, HGDIOBJ(bmp.0));
            let mut r = RECT::default();
            let _ = GetClientRect(hwnd, &mut r);
            let _ = BitBlt(hdc, 0, 0, r.right, r.bottom, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old);
            let _ = DeleteDC(mem);
        }
        let _ = EndPaint(hwnd, &ps);
    }
}

/// Ask the watcher loop to call [`WinOverlay::refresh`] soon (coalesced).
pub fn post_geometry() {
    if GEOMETRY_PENDING.replace(true) {
        return;
    }
    // SAFETY: posting to our own thread's queue.
    unsafe {
        let _ = PostThreadMessageW(MAIN_TID.get(), WM_APP_GEOMETRY, WPARAM(0), LPARAM(0));
    }
}

fn post_input(i: Input) {
    INPUTS.with(|q| {
        if let Ok(mut q) = q.try_borrow_mut() {
            q.push(i);
        }
    });
    // SAFETY: posting to our own thread's queue.
    unsafe {
        let _ = PostThreadMessageW(MAIN_TID.get(), WM_APP_INPUT, WPARAM(0), LPARAM(0));
    }
}

fn err(e: windows::core::Error) -> PlatformError {
    PlatformError::Other(e.to_string())
}

fn hwnd_of(w: WindowId) -> HWND {
    HWND(w.0 as usize as *mut _)
}

fn colorref(rgb: u32) -> COLORREF {
    COLORREF(((rgb & 0xff) << 16) | (rgb & 0xff00) | ((rgb >> 16) & 0xff))
}

fn color(rgb: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((rgb >> 16) & 0xff) as f32 / 255.0,
        g: ((rgb >> 8) & 0xff) as f32 / 255.0,
        b: (rgb & 0xff) as f32 / 255.0,
        a,
    }
}

fn lparam_xy(l: LPARAM) -> (i32, i32) {
    (
        (l.0 & 0xffff) as i16 as i32,
        ((l.0 >> 16) & 0xffff) as i16 as i32,
    )
}

fn contains(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

unsafe extern "system" fn veil_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

unsafe extern "system" fn blur_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            paint_blur(hwnd);
            LRESULT(0)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// S16e: each box red, ink inside a thin rim, a red dot on pictures.
fn paint_blur(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: paint of our own window; every GDI object made here is
    // deleted here.
    unsafe {
        let dc = BeginPaint(hwnd, &mut ps);
        let red = CreateSolidBrush(colorref(RED));
        let ink = CreateSolidBrush(colorref(BLUR_FILL));
        let fill = |rgn: HRGN, brush: HBRUSH| {
            let _ = FillRgn(dc, rgn, brush);
            let _ = DeleteObject(HGDIOBJ(rgn.0));
        };
        BLUR_RECTS.with_borrow(|rects| {
            for r in rects {
                let (w, h) = (r.right - r.left, r.bottom - r.top);
                let short = w.min(h);
                fill(
                    CreateRoundRectRgn(r.left, r.top, r.right + 1, r.bottom + 1, BLUR_RADIUS, BLUR_RADIUS),
                    red,
                );
                let rim = BLUR_RIM.min(short / 4);
                let rad = (BLUR_RADIUS - rim).max(2);
                fill(
                    CreateRoundRectRgn(
                        r.left + rim,
                        r.top + rim,
                        r.right - rim + 1,
                        r.bottom - rim + 1,
                        rad,
                        rad,
                    ),
                    ink,
                );
                if short >= BLUR_DOT_MIN {
                    let d = (short / 6).clamp(8, 24);
                    let (x, y) = (r.left + w / 2 - d / 2, r.top + h / 2 - d / 2);
                    fill(CreateEllipticRgn(x, y, x + d + 1, y + d + 1), red);
                }
            }
        });
        let _ = DeleteObject(HGDIOBJ(red.0));
        let _ = DeleteObject(HGDIOBJ(ink.0));
        let _ = EndPaint(hwnd, &ps);
    }
}

unsafe extern "system" fn card_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let key = hwnd.0 as isize;
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            paint_card(hwnd);
            return LRESULT(0);
        }
        WM_MOUSEMOVE => {
            let (x, y) = lparam_xy(lp);
            let mut t = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            // SAFETY: valid struct for our own window.
            let _ = unsafe { TrackMouseEvent(&mut t) };
            post_input(Input::Move(key, x, y));
            return LRESULT(0);
        }
        WM_MOUSELEAVE_ => {
            post_input(Input::Leave(key));
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            let (x, y) = lparam_xy(lp);
            post_input(Input::Click(key, x, y));
            return LRESULT(0);
        }
        WM_SETCURSOR => {
            let mut p = POINT::default();
            // SAFETY: out-pointers to locals; our own window.
            unsafe {
                let _ = GetCursorPos(&mut p);
                let _ = ScreenToClient(hwnd, &mut p);
            }
            let hot = HOT
                .try_with(|h| {
                    h.try_borrow()
                        .ok()
                        .and_then(|h| h.get(&key).map(|v| v.iter().any(|r| contains(r, p.x, p.y))))
                        .unwrap_or(false)
                })
                .unwrap_or(false);
            // SAFETY: system cursors.
            unsafe {
                let c = LoadCursorW(None, if hot { IDC_HAND } else { IDC_ARROW });
                if let Ok(c) = c {
                    SetCursor(Some(c));
                }
            }
            return LRESULT(1);
        }
        _ => {}
    }
    // SAFETY: default handling.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

unsafe extern "system" fn on_location(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 {
        return;
    }
    let key = hwnd.0 as isize;
    let ours = TARGETS
        .try_with(|t| t.try_borrow().is_ok_and(|t| t.contains(&key)))
        .unwrap_or(false);
    if ours {
        post_geometry();
    }
}

/// Lazily created Direct2D / DirectWrite objects (only once a card shows).
#[derive(Debug)]
struct Gfx {
    d2d: ID2D1Factory,
    dw: IDWriteFactory,
    /// LT Superior if its files are next to the exe, else Segoe UI.
    fonts: Option<IDWriteFontCollection>,
    family: Vec<u16>,
}

impl Gfx {
    fn new() -> PlatformResult<Self> {
        // SAFETY: plain factory creation.
        unsafe {
            let d2d: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).map_err(err)?;
            let dw: IDWriteFactory =
                DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).map_err(err)?;
            let fonts = load_house_fonts(&dw);
            let family: &str = if fonts.is_some() {
                "LT Superior"
            } else {
                "Segoe UI"
            };
            Ok(Self {
                d2d,
                dw,
                fonts,
                family: family.encode_utf16().chain([0]).collect(),
            })
        }
    }

    fn layout(
        &self,
        text: &str,
        size: f32,
        weight: i32,
        width: f32,
        line: f32,
        tracking_em: f32,
    ) -> PlatformResult<IDWriteTextLayout> {
        let wide: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: COM calls; strings outlive the calls.
        unsafe {
            let fmt = self
                .dw
                .CreateTextFormat(
                    PCWSTR(self.family.as_ptr()),
                    self.fonts.as_ref(),
                    DWRITE_FONT_WEIGHT(weight),
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("en-us"),
                )
                .map_err(err)?;
            fmt.SetLineSpacing(
                DWRITE_LINE_SPACING_METHOD_UNIFORM,
                size * line,
                size * line * 0.8,
            )
            .map_err(err)?;
            let layout = self
                .dw
                .CreateTextLayout(&wide, &fmt, width, 10_000.0)
                .map_err(err)?;
            if tracking_em != 0.0
                && let Ok(l1) = layout.cast::<IDWriteTextLayout1>()
            {
                let _ = l1.SetCharacterSpacing(
                    0.0,
                    tracking_em * size,
                    0.0,
                    DWRITE_TEXT_RANGE {
                        startPosition: 0,
                        length: wide.len() as u32,
                    },
                );
            }
            Ok(layout)
        }
    }
}

fn metrics(l: &IDWriteTextLayout) -> DWRITE_TEXT_METRICS {
    let mut m = DWRITE_TEXT_METRICS::default();
    // SAFETY: out-pointer to a local.
    let _ = unsafe { l.GetMetrics(&mut m) };
    m
}

/// LT Superior TTFs, if shipped (`fonts/` next to the exe, or the repo's
/// `design/fonts/` during development).
fn load_house_fonts(dw: &IDWriteFactory) -> Option<IDWriteFontCollection> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let candidates: Vec<PathBuf> = vec![
        dir.join("fonts"),
        dir.join("../../design/fonts"),
        dir.join("../../../design/fonts"),
    ];
    let files: Vec<PathBuf> = candidates
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flat_map(|rd| rd.filter_map(Result::ok).map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("LTSuperior-") && n.ends_with(".ttf"))
        })
        .collect();
    if files.is_empty() {
        return None;
    }
    // SAFETY: COM calls with owned wide strings.
    unsafe {
        let f3: IDWriteFactory3 = dw.cast().ok()?;
        let builder: IDWriteFontSetBuilder1 = f3.CreateFontSetBuilder().ok()?.cast().ok()?;
        for p in &files {
            let wide: Vec<u16> = p.as_os_str().encode_wide_z();
            if let Ok(file) = dw.CreateFontFileReference(PCWSTR(wide.as_ptr()), None) {
                let _ = builder.AddFontFile(&file);
            }
        }
        let set = builder.CreateFontSet().ok()?;
        let coll = f3.CreateFontCollectionFromFontSet(&set).ok()?;
        let mut idx = 0;
        let mut exists = windows::core::BOOL(0);
        coll.FindFamilyName(w!("LT Superior"), &mut idx, &mut exists)
            .ok()?;
        exists.as_bool().then(|| coll.cast().ok()).flatten()
    }
}

trait WideZ {
    fn encode_wide_z(&self) -> Vec<u16>;
}
impl WideZ for std::ffi::OsStr {
    fn encode_wide_z(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().chain([0]).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Button {
    Close,
    Wrong,
    Struggling,
}

/// One covered window.
#[derive(Debug)]
struct Entry {
    id: WindowId,
    target: HWND,
    text: CardText,
    veil: HWND,
    card: HWND,
    /// Rendered card: size in px, dpi, hover state, button rects (px).
    rendered: Option<(SIZE, u32, Option<Button>)>,
    buttons: Vec<(Button, RECT)>,
    hover: Option<Button>,
    browser: bool,
    shown: bool,
}

#[derive(Debug)]
pub struct WinOverlay {
    hinst: HINSTANCE,
    exclude: bool,
    entries: Vec<Entry>,
    blur: Option<HWND>,
    gfx: Option<Gfx>,
    loc_hooks: Vec<(u32, HWINEVENTHOOK)>,
    events: Vec<OverlayEvent>,
}

const VEIL_CLASS: PCWSTR = w!("BlockItVeil");
const BLUR_CLASS: PCWSTR = w!("BlockItBlur");
const CARD_CLASS: PCWSTR = w!("BlockItCard");

impl WinOverlay {
    /// `exclude_from_capture` is only ever false for `--demo` screenshots.
    pub fn new(exclude_from_capture: bool) -> PlatformResult<Self> {
        // SAFETY: class registration for this module; brush lives forever.
        unsafe {
            MAIN_TID.set(GetCurrentThreadId());
            let hinst: HINSTANCE = GetModuleHandleW(None).map_err(err)?.into();
            let arrow = LoadCursorW(None, IDC_ARROW).map_err(err)?;
            let veil = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(veil_proc),
                hInstance: hinst,
                hCursor: arrow,
                hbrBackground: CreateSolidBrush(colorref(TINT)),
                lpszClassName: VEIL_CLASS,
                ..Default::default()
            };
            let card = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(card_proc),
                hInstance: hinst,
                hCursor: arrow,
                hbrBackground: HBRUSH::default(),
                lpszClassName: CARD_CLASS,
                ..Default::default()
            };
            let blur = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(blur_proc),
                hInstance: hinst,
                hCursor: arrow,
                hbrBackground: HBRUSH::default(),
                lpszClassName: BLUR_CLASS,
                ..Default::default()
            };
            if RegisterClassExW(&veil) == 0
                || RegisterClassExW(&card) == 0
                || RegisterClassExW(&blur) == 0
            {
                return Err(err(windows::core::Error::from_thread()));
            }
            Ok(Self {
                hinst,
                exclude: exclude_from_capture,
                entries: Vec::new(),
                blur: None,
                gfx: None,
                loc_hooks: Vec::new(),
                events: Vec::new(),
            })
        }
    }

    /// Capture exclusion, for existing windows and the ones made later.
    /// Off while streaming/recording (`performance.card_in_capture`), so a
    /// stream shows the card; `--capture-check` also turns it off once, to
    /// prove the check can see an overlay at all.
    pub fn set_exclude_from_capture(&mut self, on: bool) {
        if self.exclude == on {
            return;
        }
        self.exclude = on;
        let hs = self
            .entries
            .iter()
            .flat_map(|e| [e.veil, e.card])
            .chain(self.blur);
        for h in hs {
            if on {
                exclude_from_capture(h);
            } else {
                // SAFETY: our own window.
                unsafe {
                    let _ = SetWindowDisplayAffinity(h, WDA_NONE);
                }
            }
        }
    }

    pub fn excludes_from_capture(&self) -> bool {
        self.exclude
    }

    pub fn is_active(&self) -> bool {
        !self.entries.is_empty() || self.blur.is_some()
    }

    fn make_window(&self, class: PCWSTR, click_through: bool) -> PlatformResult<HWND> {
        // The card is a plain window: Windows refuses capture exclusion for
        // UpdateLayeredWindow windows (ERROR_NOT_ENOUGH_MEMORY).
        let mut ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        if click_through {
            ex |= WS_EX_LAYERED | WS_EX_TRANSPARENT;
        }
        // SAFETY: registered class, no parent.
        unsafe {
            let h = CreateWindowExW(
                ex,
                class,
                w!("block it."),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(self.hinst),
                None,
            )
            .map_err(err)?;
            if click_through {
                let _ = SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA);
            }
            if self.exclude {
                exclude_from_capture(h);
            }
            Ok(h)
        }
    }

    fn destroy(e: &Entry) {
        HOT.with(|h| h.borrow_mut().remove(&(e.card.0 as isize)));
        if let Some(b) = BITMAPS.with(|b| b.borrow_mut().remove(&(e.card.0 as isize))) {
            // SAFETY: our own bitmap, no longer selected anywhere.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(b.0));
            }
        }
        // SAFETY: our own windows.
        unsafe {
            let _ = DestroyWindow(e.card);
            let _ = DestroyWindow(e.veil);
        }
    }

    /// Re-hook LOCATIONCHANGE for exactly the processes we cover.
    fn sync_hooks(&mut self) {
        let mut pids: Vec<u32> = self
            .entries
            .iter()
            .map(|e| {
                let mut pid = 0;
                // SAFETY: out-pointer to a local.
                unsafe { GetWindowThreadProcessId(e.target, Some(&mut pid)) };
                pid
            })
            .filter(|&p| p != 0)
            .collect();
        pids.sort_unstable();
        pids.dedup();
        TARGETS.with(|t| {
            *t.borrow_mut() = self.entries.iter().map(|e| e.target.0 as isize).collect();
        });
        // SAFETY: hooks are created and removed on this thread.
        unsafe {
            self.loc_hooks.retain(|(pid, h)| {
                let keep = pids.contains(pid);
                if !keep {
                    let _ = UnhookWinEvent(*h);
                }
                keep
            });
            for pid in pids {
                if self.loc_hooks.iter().any(|(p, _)| *p == pid) {
                    continue;
                }
                let h = SetWinEventHook(
                    EVENT_OBJECT_LOCATIONCHANGE,
                    EVENT_OBJECT_LOCATIONCHANGE,
                    None,
                    Some(on_location),
                    pid,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                );
                if !h.is_invalid() {
                    self.loc_hooks.push((pid, h));
                }
            }
        }
    }

    fn show_blur(&mut self, rects: &[Rect]) -> PlatformResult<()> {
        if rects.is_empty() {
            if let Some(h) = self.blur.take() {
                // SAFETY: our own window.
                unsafe {
                    let _ = DestroyWindow(h);
                }
            }
            return Ok(());
        }
        let h = match self.blur {
            Some(h) => h,
            None => {
                let h = self.make_window(BLUR_CLASS, true)?;
                self.blur = Some(h);
                h
            }
        };
        let (x0, y0) = (
            rects.iter().map(|r| r.x).min().unwrap_or(0),
            rects.iter().map(|r| r.y).min().unwrap_or(0),
        );
        let x1 = rects.iter().map(|r| r.x + r.w as i32).max().unwrap_or(0);
        let y1 = rects.iter().map(|r| r.y + r.h as i32).max().unwrap_or(0);
        BLUR_RECTS.set(
            rects
                .iter()
                .map(|r| RECT {
                    left: r.x - x0,
                    top: r.y - y0,
                    right: r.x - x0 + r.w as i32,
                    bottom: r.y - y0 + r.h as i32,
                })
                .collect(),
        );
        // SAFETY: GDI region calls; the system owns the region after
        // SetWindowRgn succeeds.
        unsafe {
            let rgn = CreateRectRgn(0, 0, 0, 0);
            for r in rects {
                // Rounded (S16b word boxes); +1: the right/bottom edges
                // of a round-rect region are exclusive.
                let one = CreateRoundRectRgn(
                    r.x - x0,
                    r.y - y0,
                    r.x - x0 + r.w as i32 + 1,
                    r.y - y0 + r.h as i32 + 1,
                    BLUR_RADIUS,
                    BLUR_RADIUS,
                );
                CombineRgn(Some(rgn), Some(rgn), Some(one), RGN_OR);
                let _ = DeleteObject(HGDIOBJ(one.0));
            }
            let _ = SetWindowPos(
                h,
                Some(HWND_TOPMOST),
                x0,
                y0,
                x1 - x0,
                y1 - y0,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            if SetWindowRgn(h, Some(rgn), true) == 0 {
                let _ = DeleteObject(HGDIOBJ(rgn.0));
            }
            // New boxes, maybe the same window size: paint them.
            let _ = InvalidateRect(Some(h), None, false);
        }
        Ok(())
    }

    /// S16b: the always-works shortcut. Gets out of the covered window in
    /// front, else of the topmost covered window that is showing. Returns
    /// which window it acted on. `minimise`: minimise even a browser (keys
    /// still held would turn Ctrl+W into another shortcut).
    pub fn get_out(&mut self, minimise: bool) -> Option<WindowId> {
        // SAFETY: plain Win32 query.
        let fg = unsafe { GetForegroundWindow() };
        let e = self
            .entries
            .iter()
            .find(|e| e.target == fg)
            .or_else(|| self.entries.iter().find(|e| e.shown))?;
        let (id, browser) = (e.id, e.browser && !minimise);
        self.close(id, browser).ok()?;
        self.events.push(OverlayEvent::Closed(id));
        Some(id)
    }

    /// Mouse input recorded by the card window procedure.
    pub fn handle_input(&mut self) {
        let inputs = INPUTS.with(|q| std::mem::take(&mut *q.borrow_mut()));
        for i in inputs {
            let (key, pos) = match i {
                Input::Move(k, x, y) | Input::Click(k, x, y) => (k, Some((x, y))),
                Input::Leave(k) => (k, None),
            };
            let Some(idx) = self.entries.iter().position(|e| e.card.0 as isize == key) else {
                continue;
            };
            let e = &self.entries[idx];
            let over = pos.and_then(|(x, y)| {
                e.buttons
                    .iter()
                    .find(|(_, r)| contains(r, x, y))
                    .map(|(b, _)| *b)
            });
            if let Input::Click(..) = i {
                let (id, browser) = (e.id, e.browser);
                match over {
                    Some(Button::Close) => {
                        if self.close(id, browser).is_ok() {
                            self.events.push(OverlayEvent::Closed(id));
                        }
                    }
                    Some(Button::Wrong) => self.events.push(OverlayEvent::Wrong(id)),
                    Some(Button::Struggling) => self.events.push(OverlayEvent::Struggling(id)),
                    None => {}
                }
            } else if self.entries[idx].hover != over {
                self.entries[idx].hover = over;
                self.place(idx);
            }
        }
    }

    /// Position (and if needed redraw) one entry.
    fn place(&mut self, idx: usize) {
        let target = self.entries[idx].target;
        let geom = visible_region(target, &self.entries);
        let e = &mut self.entries[idx];
        let Some((frame, rgn)) = geom else {
            if e.shown {
                // SAFETY: our own windows.
                unsafe {
                    let _ = ShowWindow(e.card, SW_HIDE);
                    let _ = ShowWindow(e.veil, SW_HIDE);
                }
                e.shown = false;
            }
            return;
        };
        let dpi = monitor_dpi(target);
        let fw = frame.right - frame.left;
        let fh = frame.bottom - frame.top;
        let needs_render = e
            .rendered
            .is_none_or(|(_, d, hov)| d != dpi || hov != e.hover);
        if needs_render {
            let fresh = self.gfx.is_none();
            if fresh {
                match Gfx::new() {
                    Ok(g) => self.gfx = Some(g),
                    Err(err) => eprintln!("blockit-agent: card graphics: {err}"),
                }
            }
            let e = &mut self.entries[idx];
            if let Some(g) = &self.gfx {
                match render_card(g, e, dpi, fw) {
                    // A ULW window only honours the affinity once it has
                    // content, so (re)apply it after every render.
                    Ok(()) if self.exclude => exclude_from_capture(e.card),
                    Ok(()) => {}
                    Err(err) => eprintln!("blockit-agent: card render: {err}"),
                }
            }
            if fresh {
                // D2D/DirectWrite start-up touches ~13 MB (S8 `--demo`)
                // that drawing the card never needs again.
                super::trim_working_set();
            }
        }
        let e = &mut self.entries[idx];
        let size = e.rendered.map_or(SIZE::default(), |(s, _, _)| s);
        let cx = frame.left + (fw - size.cx) / 2;
        let cy = frame.top + (fh - size.cy) / 2;
        // SAFETY: our own windows; GDI regions are owned by the system once
        // SetWindowRgn succeeds, deleted by us otherwise.
        unsafe {
            // Card region = card rect ∩ visible part of the target.
            let card_rgn = CreateRectRgn(0, 0, 0, 0);
            CombineRgn(Some(card_rgn), Some(rgn), None, RGN_COPY);
            OffsetRgn(card_rgn, frame.left - cx, frame.top - cy);
            let clip = CreateRectRgn(0, 0, size.cx, size.cy);
            CombineRgn(Some(card_rgn), Some(card_rgn), Some(clip), RGN_AND);
            let _ = DeleteObject(HGDIOBJ(clip.0));

            let _ = SetWindowPos(
                e.card,
                Some(HWND_TOPMOST),
                cx,
                cy,
                size.cx,
                size.cy,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = SetWindowPos(
                e.veil,
                Some(e.card),
                frame.left,
                frame.top,
                fw,
                fh,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            if SetWindowRgn(e.veil, Some(rgn), true) == 0 {
                let _ = DeleteObject(HGDIOBJ(rgn.0));
            }
            if SetWindowRgn(e.card, Some(card_rgn), true) == 0 {
                let _ = DeleteObject(HGDIOBJ(card_rgn.0));
            }
        }
        e.shown = true;
    }
}

/// Hide `h` from screen capture (DXGI duplication, BitBlt, recorders).
fn exclude_from_capture(h: HWND) {
    // SAFETY: our own window.
    unsafe {
        if SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE).is_err() {
            // Pre-2004 Windows: shows black in captures instead of nothing.
            // Still never classified as explicit.
            let _ = SetWindowDisplayAffinity(h, WDA_MONITOR);
        }
    }
}

fn monitor_dpi(target: HWND) -> u32 {
    let (mut x, mut y) = (96, 96);
    // SAFETY: out-pointers to locals.
    unsafe {
        let mon = MonitorFromWindow(target, MONITOR_DEFAULTTONEAREST);
        if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut x, &mut y).is_err() {
            x = 96;
        }
    }
    x.clamp(96, 96 * 4)
}

/// Visible frame bounds of a window (DWM, without the invisible resize
/// border), or `None` if it isn't on screen.
fn frame_rect(h: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    // SAFETY: out-pointers to locals.
    unsafe {
        if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
            return None;
        }
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(
            h,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
            return None;
        }
        if DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut RECT as *mut _,
            size_of::<RECT>() as u32,
        )
        .is_err()
            && GetWindowRect(h, &mut r).is_err()
        {
            return None;
        }
    }
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

/// The target's frame and the region (frame-relative) of it that is not
/// hidden by a normal window above it. Conservative on purpose: topmost,
/// layered, click-through and tool windows (overlays, shadows, tooltips) and
/// the target's own popups never *uncover* anything, so a transparent window
/// can't be used to peek through.
fn visible_region(target: HWND, ours: &[Entry]) -> Option<(RECT, HRGN)> {
    let frame = frame_rect(target)?;
    // SAFETY: Win32 queries + GDI regions (returned region is owned by the
    // caller).
    unsafe {
        let rgn = CreateRectRgn(0, 0, frame.right - frame.left, frame.bottom - frame.top);
        let mut w = GetWindow(target, GW_HWNDPREV).ok();
        let mut guard = 0;
        while let Some(h) = w {
            guard += 1;
            if guard > 512 || h.is_invalid() {
                break;
            }
            let mine = ours.iter().any(|e| e.veil == h || e.card == h);
            let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(h, GWL_EXSTYLE) as u32);
            let skip = mine
                || ex.contains(WS_EX_TOPMOST)
                || ex.contains(WS_EX_LAYERED)
                || ex.contains(WS_EX_TRANSPARENT)
                || ex.contains(WS_EX_TOOLWINDOW)
                || GetWindow(h, GW_OWNER).ok() == Some(target);
            if !skip && let Some(r) = frame_rect(h) {
                let hole = CreateRectRgn(
                    r.left - frame.left,
                    r.top - frame.top,
                    r.right - frame.left,
                    r.bottom - frame.top,
                );
                CombineRgn(Some(rgn), Some(rgn), Some(hole), RGN_DIFF);
                let _ = DeleteObject(HGDIOBJ(hole.0));
            }
            w = GetWindow(h, GW_HWNDPREV).ok();
        }
        // Region empty → fully hidden.
        let probe = CreateRectRgn(0, 0, 0, 0);
        let kind = CombineRgn(Some(probe), Some(rgn), None, RGN_COPY);
        let _ = DeleteObject(HGDIOBJ(probe.0));
        if kind == NULLREGION {
            let _ = DeleteObject(HGDIOBJ(rgn.0));
            return None;
        }
        Some((frame, rgn))
    }
}

/// Draw the card for `e` at `dpi` and push it to its layered window.
fn render_card(g: &Gfx, e: &mut Entry, dpi: u32, frame_w: i32) -> PlatformResult<()> {
    let s = dpi as f32 / 96.0;
    // Fit narrow windows (16 DIP margin each side), but never below 280.
    let card_w = CARD_W.min((frame_w as f32 / s - 32.0).max(280.0));
    let inner = card_w - 2.0 * PAD;

    let brand = g.layout("block it.", 22.0, 900, inner, 1.0, -0.03)?;
    let eyebrow = g.layout("BLOCKED", 13.0, 700, inner, 1.0, 0.14)?;
    let heading = g.layout(&e.text.heading, 34.0, 900, inner, 1.02, -0.035)?;
    let body = g.layout(&e.text.body, 17.0, 400, inner, 1.6, 0.0)?;
    let mut labels = vec![(
        Button::Close,
        g.layout(&e.text.close_label, 17.0, 800, inner, 1.0, -0.01)?,
    )];
    if let Some(w) = &e.text.wrong_label {
        labels.push((Button::Wrong, g.layout(w, 17.0, 800, inner, 1.0, -0.01)?));
    }
    if e.text.show_struggling {
        labels.push((
            Button::Struggling,
            g.layout("I'm struggling", 17.0, 800, inner, 1.0, -0.01)?,
        ));
    }
    // S15: the quote, with a red rule on its left and the attribution under it.
    const Q_INDENT: f32 = 18.0;
    let quote = match &e.text.quote {
        Some(q) => {
            let text = g.layout(
                &format!("\u{201C}{}\u{201D}", q.text),
                17.0,
                500,
                inner - Q_INDENT,
                1.5,
                0.0,
            )?;
            let by = if q.attribution.is_empty() {
                None
            } else {
                Some(g.layout(
                    &format!("\u{2014} {}", q.attribution),
                    14.0,
                    700,
                    inner - Q_INDENT,
                    1.3,
                    0.0,
                )?)
            };
            Some((text, by))
        }
        None => None,
    };

    let mb = metrics(&brand);
    let mh = metrics(&heading);
    let mbody = metrics(&body);
    let me = metrics(&eyebrow);
    // Buttons: in a row if they fit, else stacked.
    let widths: Vec<f32> = labels
        .iter()
        .map(|(_, l)| metrics(l).width + 2.0 * BTN_PAD)
        .collect();
    let row = widths.iter().sum::<f32>() + BTN_GAP * (widths.len() as f32 - 1.0) <= inner;
    let btn_block = if row {
        BTN_H
    } else {
        BTN_H * widths.len() as f32 + BTN_GAP * (widths.len() as f32 - 1.0)
    };

    let mut y = PAD;
    let y_brand = y;
    y += mb.height.max(22.0) + 18.0;
    let y_eyebrow = y;
    y += me.height + 12.0;
    let y_heading = y;
    y += mh.height + 10.0;
    let y_body = y;
    y += mbody.height + 24.0;
    let y_quote = y;
    let quote_h = quote.as_ref().map_or(0.0, |(t, by)| {
        metrics(t).height + by.as_ref().map_or(0.0, |b| 6.0 + metrics(b).height)
    });
    if quote.is_some() {
        y += quote_h + 24.0;
    }
    let y_btn = y;
    y += btn_block;
    // S16b: the always-works shortcut, small, under the buttons.
    let hint = match &e.text.hint {
        Some(h) => Some(g.layout(h, 14.0, 500, inner, 1.3, 0.0)?),
        None => None,
    };
    let y_hint = y + 16.0;
    if let Some(h) = &hint {
        y += 16.0 + metrics(h).height;
    }
    y += PAD;
    let card_h = y;

    let px_w = (card_w * s).ceil() as i32;
    let px_h = (card_h * s).ceil() as i32;
    let mut btn_rects = Vec::new();
    {
        let mut x = PAD;
        let mut by = y_btn;
        for (i, (b, _)) in labels.iter().enumerate() {
            let w = if row { widths[i] } else { inner };
            btn_rects.push((
                *b,
                D2D_RECT_F {
                    left: x,
                    top: by,
                    right: x + w,
                    bottom: by + BTN_H,
                },
            ));
            if row {
                x += w + BTN_GAP;
            } else {
                by += BTN_H + BTN_GAP;
            }
        }
    }

    // SAFETY: GDI/D2D calls on objects created here; the DIB is kept in
    // BITMAPS for WM_PAINT (freed on the next render or on destroy).
    unsafe {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: px_w,
                biHeight: -px_h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = CreateCompatibleDC(None);
        let mut bits = std::ptr::null_mut();
        let bmp = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0);
        let bmp = match bmp {
            Ok(b) => b,
            Err(x) => {
                let _ = DeleteDC(dc);
                return Err(err(x));
            }
        };
        let old = SelectObject(dc, HGDIOBJ(bmp.0));
        let result = (|| -> windows::core::Result<()> {
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 0.0,
                dpiY: 0.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let rt: ID2D1DCRenderTarget = g.d2d.CreateDCRenderTarget(&props)?;
            let rect = RECT {
                left: 0,
                top: 0,
                right: px_w,
                bottom: px_h,
            };
            rt.BindDC(dc, &rect)?;
            rt.SetDpi(dpi as f32, dpi as f32);
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = |c: D2D1_COLOR_F| -> windows::core::Result<ID2D1SolidColorBrush> {
                rt.CreateSolidColorBrush(&c, None)
            };
            let red = brush(color(RED, 1.0))?;
            let ink = brush(color(INK, 1.0))?;
            let paper = brush(color(PAPER, 1.0))?;
            let soft = brush(color(INK, SOFT_ALPHA))?;

            rt.BeginDraw();
            // Opaque: the corners outside the rounded card show the veil's
            // tint, exactly what is behind the card anyway.
            rt.Clear(Some(&color(TINT, 1.0)));
            let half = BORDER / 2.0;
            let card = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: half,
                    top: half,
                    right: card_w - half,
                    bottom: card_h - half,
                },
                radiusX: RADIUS,
                radiusY: RADIUS,
            };
            rt.FillRoundedRectangle(&card, &paper);
            rt.DrawRoundedRectangle(&card, &ink, BORDER, None);

            // Icon placeholder (red dot) + wordmark with a red full stop.
            let dot = 11.0;
            rt.FillEllipse(
                &D2D1_ELLIPSE {
                    point: windows_numerics::Vector2 {
                        X: PAD + dot,
                        Y: y_brand + mb.height / 2.0,
                    },
                    radiusX: dot,
                    radiusY: dot,
                },
                &red,
            );
            let _ = brand.SetDrawingEffect(
                &red,
                DWRITE_TEXT_RANGE {
                    startPosition: 8,
                    length: 1,
                },
            );
            let v = |x: f32, y: f32| windows_numerics::Vector2 { X: x, Y: y };
            rt.DrawTextLayout(
                v(PAD + 2.0 * dot + 10.0, y_brand),
                &brand,
                &ink,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );

            // Eyebrow: 28×2 red rule + red caps.
            rt.FillRectangle(
                &D2D_RECT_F {
                    left: PAD,
                    top: y_eyebrow + me.height / 2.0 - 1.0,
                    right: PAD + 28.0,
                    bottom: y_eyebrow + me.height / 2.0 + 1.0,
                },
                &red,
            );
            rt.DrawTextLayout(
                v(PAD + 38.0, y_eyebrow),
                &eyebrow,
                &red,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            rt.DrawTextLayout(
                v(PAD, y_heading),
                &heading,
                &ink,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            rt.DrawTextLayout(v(PAD, y_body), &body, &soft, D2D1_DRAW_TEXT_OPTIONS_NONE);
            if let Some((qt, by)) = &quote {
                rt.FillRectangle(
                    &D2D_RECT_F {
                        left: PAD,
                        top: y_quote + 2.0,
                        right: PAD + 2.0,
                        bottom: y_quote + quote_h - 2.0,
                    },
                    &red,
                );
                rt.DrawTextLayout(
                    v(PAD + Q_INDENT, y_quote),
                    qt,
                    &ink,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                if let Some(b) = by {
                    let yb = y_quote + metrics(qt).height + 6.0;
                    rt.DrawTextLayout(v(PAD + Q_INDENT, yb), b, &soft, D2D1_DRAW_TEXT_OPTIONS_NONE);
                }
            }

            for ((b, r), (_, label)) in btn_rects.iter().zip(&labels) {
                let hover = e.hover == Some(*b);
                let pill = D2D1_ROUNDED_RECT {
                    rect: *r,
                    radiusX: BTN_H / 2.0,
                    radiusY: BTN_H / 2.0,
                };
                let primary = *b == Button::Close;
                let (fill, text) = match (primary, hover) {
                    (_, true) => (&ink, &paper),
                    (true, false) => (&red, &paper),
                    (false, false) => (&paper, &ink),
                };
                rt.FillRoundedRectangle(&pill, fill);
                if !primary || hover {
                    let inset = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: r.left + 1.0,
                            top: r.top + 1.0,
                            right: r.right - 1.0,
                            bottom: r.bottom - 1.0,
                        },
                        radiusX: BTN_H / 2.0 - 1.0,
                        radiusY: BTN_H / 2.0 - 1.0,
                    };
                    rt.DrawRoundedRectangle(&inset, &ink, 2.0, None);
                }
                let m = metrics(label);
                let lx = r.left + (r.right - r.left - m.width) / 2.0;
                let ly = r.top + (BTN_H - m.height) / 2.0;
                rt.DrawTextLayout(v(lx, ly), label, text, D2D1_DRAW_TEXT_OPTIONS_NONE);
            }
            if let Some(h) = &hint {
                rt.DrawTextLayout(v(PAD, y_hint), h, &soft, D2D1_DRAW_TEXT_OPTIONS_NONE);
            }
            rt.EndDraw(None, None)?;

            Ok(())
        })();
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
        if let Err(x) = result {
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            return Err(err(x));
        }
        // Keep the bitmap for WM_PAINT; free the previous one.
        let prev = BITMAPS.with(|b| b.borrow_mut().insert(e.card.0 as isize, bmp));
        if let Some(p) = prev {
            let _ = DeleteObject(HGDIOBJ(p.0));
        }
        let _ = InvalidateRect(Some(e.card), None, false);
    }

    let px = |r: &D2D_RECT_F| RECT {
        left: (r.left * s) as i32,
        top: (r.top * s) as i32,
        right: (r.right * s) as i32,
        bottom: (r.bottom * s) as i32,
    };
    e.buttons = btn_rects.iter().map(|(b, r)| (*b, px(r))).collect();
    HOT.with(|h| {
        h.borrow_mut().insert(
            e.card.0 as isize,
            e.buttons.iter().map(|(_, r)| *r).collect(),
        );
    });
    e.rendered = Some((SIZE { cx: px_w, cy: px_h }, dpi, e.hover));
    Ok(())
}

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

impl Overlay for WinOverlay {
    fn show(&mut self, covers: &[Cover]) -> PlatformResult<()> {
        let mut blur = Vec::new();
        let mut wanted: Vec<(WindowId, bool, &CardText)> = Vec::new();
        for c in covers {
            match c {
                Cover::Blur(r) => blur.push(*r),
                Cover::BlockCard {
                    window,
                    browser,
                    text,
                } => wanted.push((*window, *browser, text)),
            }
        }
        // Drop entries no longer wanted.
        self.entries.retain(|e| {
            let keep = wanted.iter().any(|(w, _, _)| *w == e.id);
            if !keep {
                Self::destroy(e);
            }
            keep
        });
        let mut first_err = None;
        for (id, browser, text) in wanted {
            if let Some(e) = self.entries.iter_mut().find(|e| e.id == id) {
                e.browser = browser;
                if e.text != *text {
                    e.text = text.clone();
                    e.rendered = None;
                }
                continue;
            }
            let target = hwnd_of(id);
            // Veil first (cheap, instant), card on top of it.
            let made = self.make_window(VEIL_CLASS, true).and_then(|veil| {
                self.make_window(CARD_CLASS, false)
                    .map(|card| (veil, card))
                    .inspect_err(|_| {
                        // SAFETY: our own window.
                        unsafe {
                            let _ = DestroyWindow(veil);
                        }
                    })
            });
            match made {
                Ok((veil, card)) => self.entries.push(Entry {
                    id,
                    target,
                    text: text.clone(),
                    veil,
                    card,
                    rendered: None,
                    buttons: Vec::new(),
                    hover: None,
                    browser,
                    shown: false,
                }),
                Err(e) => first_err = first_err.or(Some(e)),
            }
        }
        self.sync_hooks();
        self.show_blur(&blur)?;
        self.refresh()?;
        first_err.map_or(Ok(()), Err)
    }

    fn refresh(&mut self) -> PlatformResult<()> {
        GEOMETRY_PENDING.set(false);
        // Covered windows that closed.
        let mut gone = Vec::new();
        self.entries.retain(|e| {
            // SAFETY: IsWindow accepts any handle.
            let alive = unsafe { IsWindow(Some(e.target)).as_bool() };
            if !alive {
                Self::destroy(e);
                gone.push(e.id);
            }
            alive
        });
        if !gone.is_empty() {
            self.sync_hooks();
            self.events
                .extend(gone.into_iter().map(OverlayEvent::WindowGone));
        }
        for i in 0..self.entries.len() {
            self.place(i);
        }
        if self.entries.is_empty() && self.gfx.take().is_some() {
            // Last card gone: free the graphics objects (rebuilt on the
            // next block) and hand their pages back.
            super::trim_working_set();
        }
        if let Some(h) = self.blur {
            // SAFETY: our own window; keep it above newly raised topmost ones.
            unsafe {
                let _ = SetWindowPos(
                    h,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                );
            }
        }
        Ok(())
    }

    /// "Get me out" (S16b: must always work). Browsers: Ctrl+W closes the
    /// tab when the window can be brought in front, else the window is
    /// minimised. Apps: minimised, without asking the app (games and hung
    /// apps can ignore a minimise request).
    fn close(&mut self, window: WindowId, browser: bool) -> PlatformResult<()> {
        let h = hwnd_of(window);
        // SAFETY: Win32 calls on a foreign window handle (validated first).
        unsafe {
            if !IsWindow(Some(h)).as_bool() {
                return Err(PlatformError::Other("window is gone".into()));
            }
            let minimise = || {
                if !ShowWindowAsync(h, SW_MINIMIZE).as_bool() && !IsIconic(h).as_bool() {
                    let _ = ShowWindowAsync(h, SW_FORCEMINIMIZE);
                }
                Ok(())
            };
            if !browser {
                return minimise();
            }
            if GetForegroundWindow() != h {
                let _ = SetForegroundWindow(h);
            }
            // Never send Ctrl+W to anything but the blocked window.
            if GetForegroundWindow() != h {
                return minimise();
            }
            let w = VIRTUAL_KEY(b'W' as u16);
            let seq = [
                key(VK_CONTROL, false),
                key(w, false),
                key(w, true),
                key(VK_CONTROL, true),
            ];
            if SendInput(&seq, size_of::<INPUT>() as i32) != seq.len() as u32 {
                return Err(err(windows::core::Error::from_thread()));
            }
        }
        Ok(())
    }

    fn take_events(&mut self) -> Vec<OverlayEvent> {
        std::mem::take(&mut self.events)
    }
}

impl Drop for WinOverlay {
    fn drop(&mut self) {
        let _ = self.show(&[]);
        for (_, h) in self.loc_hooks.drain(..) {
            // SAFETY: our own hooks.
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
    }
}
