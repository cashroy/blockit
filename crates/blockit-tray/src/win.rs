//! Windows side: the hidden window, the icon, the menu and the status
//! worker.

use blockit_core::ipc::{PIPE_NAME, PROTOCOL_VERSION, ServiceToUi, Status, UiToService};
use blockit_core::pipe::{Next, Pipe, Reader, process_image, same_path, wide};
use blockit_core::tray;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject, HGDIOBJ,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_SYSTEM_AWARE, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIIF_RESPECT_QUIET_TIME,
    NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICON_VERSION_4, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, EnumWindows, GetCursorPos, GetMessageW,
    GetSystemMetrics, GetWindowTextW, GetWindowThreadProcessId, HICON, ICONINFO, IsIconic,
    IsWindowVisible, MF_DISABLED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, PostMessageW,
    PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SM_CXSMICON, SW_RESTORE,
    SetForegroundWindow, SetMenuDefaultItem, ShowWindow, TPM_BOTTOMALIGN, TPM_RIGHTBUTTON,
    TrackPopupMenuEx, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_CONTEXTMENU,
    WM_DESTROY, WM_NULL, WNDCLASSW, WS_OVERLAPPED,
};
use windows::core::{BOOL, PCWSTR};

/// The icon's callback message.
const WM_TRAY: u32 = WM_APP + 1;
/// The worker has a new [`View`].
const WM_STATUS: u32 = WM_APP + 2;
const ICON_ID: u32 = 1;
/// shellapi.h: `NIN_SELECT` (WM_USER) and `NIN_KEYSELECT` (| NINF_KEY).
const NIN_SELECT: u32 = 0x400;
const NIN_KEYSELECT: u32 = 0x401;
const POLL: Duration = Duration::from_secs(15);

const ID_OPEN: usize = 10;
const ID_PAUSE: usize = 11;
const ID_STRUGGLING: usize = 12;
const ID_QUIT: usize = 13;
const ID_UPDATE: usize = 14;

/// S21: the update checker found a newer release (show the notice).
const WM_UPDATE: u32 = WM_APP + 3;
/// shellapi.h: the notice was clicked.
const NIN_BALLOONUSERCLICK: u32 = 0x405;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum View {
    #[default]
    Unknown,
    Protecting,
    Paused {
        until_ms: i64,
    },
    /// The service is unreachable or no screen watcher is connected.
    Off,
}

impl View {
    fn from_status(s: &Status) -> View {
        let now = now_ms();
        match s.paused_until_ms {
            Some(u) if u > now => View::Paused { until_ms: u },
            _ if s.agents_connected > 0 => View::Protecting,
            _ => View::Off,
        }
    }

    /// The app's own words (Home).
    fn line(self) -> String {
        match self {
            View::Unknown => "Checking…".into(),
            View::Protecting => "Protecting".into(),
            View::Paused { until_ms } => {
                let min = ((until_ms - now_ms()).max(0) + 59_999) / 60_000;
                format!("Paused, {min} min left")
            }
            View::Off => "Not running".into(),
        }
    }
}

static VIEW: Mutex<View> = Mutex::new(View::Unknown);
/// S17c: Parent mode's "Pause only from the phone" (no Pause item).
static PHONE_PAUSE: AtomicBool = AtomicBool::new(false);
static WINDOW: AtomicIsize = AtomicIsize::new(0);
static WAKE: OnceLock<Mutex<Sender<()>>> = OnceLock::new();
static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();
static ICONS: OnceLock<Icons> = OnceLock::new();
/// S21: a newer release than this build (menu item + notice).
static NEW_VERSION: Mutex<Option<String>> = Mutex::new(None);

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn view() -> View {
    *VIEW.lock().unwrap_or_else(|p| p.into_inner())
}

fn here() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(PathBuf::from))
        .unwrap_or_default()
}

pub fn run() {
    let Some(_held) = tray::claim() else {
        return;
    };
    // SAFETY: plain calls on this thread, which owns the window and runs
    // its message loop; strings outlive the calls.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE);
        let tb = wide("TaskbarCreated");
        let _ = TASKBAR_CREATED.set(RegisterWindowMessageW(PCWSTR(tb.as_ptr())));
        let _ = ICONS.set(Icons::new(GetSystemMetrics(SM_CXSMICON).clamp(16, 64)));

        let class = wide(tray::WINDOW_CLASS);
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return;
        }
        let title = wide("block it. tray");
        // A plain hidden top-level window (never shown): the agent finds it
        // with FindWindow, which skips message-only windows.
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        ) else {
            return;
        };
        WINDOW.store(hwnd.0 as isize, Ordering::Relaxed);
        add_icon(hwnd);

        let (tx, rx) = channel();
        let _ = WAKE.set(Mutex::new(tx));
        std::thread::spawn(move || worker(rx));
        std::thread::spawn(update_loop);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn wake_worker() {
    if let Some(w) = WAKE.get() {
        let _ = w.lock().unwrap_or_else(|p| p.into_inner()).send(());
    }
}

// ---- icon ----------------------------------------------------------------

#[derive(Debug)]
struct Icons {
    on: HICON,
    paused: HICON,
    off: HICON,
}

// SAFETY: icon handles are process-wide GDI/USER objects.
unsafe impl Send for Icons {}
unsafe impl Sync for Icons {}

impl Icons {
    fn new(size: i32) -> Icons {
        // Placeholder until the owner's icon: the brand's red dot (--red
        // #e10600). Paused: a red ring. Not running: a grey dot.
        Icons {
            on: dot(size, 0xe1, 0x06, 0x00, None),
            paused: dot(size, 0xe1, 0x06, 0x00, Some(0.2)),
            off: dot(size, 0x8a, 0x8a, 0x8a, None),
        }
    }

    fn for_view(&self, v: View) -> HICON {
        match v {
            View::Protecting | View::Unknown => self.on,
            View::Paused { .. } => self.paused,
            View::Off => self.off,
        }
    }
}

impl Drop for Icons {
    fn drop(&mut self) {
        // SAFETY: we made them.
        unsafe {
            let _ = DestroyIcon(self.on);
            let _ = DestroyIcon(self.paused);
            let _ = DestroyIcon(self.off);
        }
    }
}

/// An antialiased dot (or a ring of `ring` × size thickness) in a square
/// `size` icon, drawn into a 32-bit ARGB bitmap.
fn dot(size: i32, r: u8, g: u8, b: u8, ring: Option<f32>) -> HICON {
    let n = size as usize;
    let radius = size as f32 * 0.4;
    let inner = ring.map(|t| radius - size as f32 * t);
    let c = size as f32 / 2.0;
    let mut px = vec![0u32; n * n];
    const SS: usize = 4;
    for y in 0..n {
        for x in 0..n {
            let mut hit = 0;
            for sy in 0..SS {
                for sx in 0..SS {
                    let fx = x as f32 + (sx as f32 + 0.5) / SS as f32 - c;
                    let fy = y as f32 + (sy as f32 + 0.5) / SS as f32 - c;
                    let d = (fx * fx + fy * fy).sqrt();
                    if d <= radius && inner.is_none_or(|i| d >= i) {
                        hit += 1;
                    }
                }
            }
            let a = (hit * 255 / (SS * SS)) as u32;
            // Straight (not premultiplied) BGRA, as in an .ico file.
            px[y * n + x] = (a << 24) | ((r as u32) << 16) | ((g as u32) << 8) | b as u32;
        }
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    // SAFETY: the bitmap is `size`² 32-bit pixels; we copy exactly that
    // many; both bitmaps are deleted once the icon has its own copies.
    unsafe {
        let Ok(color) = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            return HICON::default();
        };
        std::ptr::copy_nonoverlapping(px.as_ptr(), bits.cast::<u32>(), n * n);
        let mask_bits = vec![0u8; n.div_ceil(16) * 2 * n];
        let mask = CreateBitmap(size, size, 1, 1, Some(mask_bits.as_ptr().cast()));
        let info = ICONINFO {
            fIcon: true.into(),
            hbmMask: mask,
            hbmColor: color,
            ..Default::default()
        };
        let icon = CreateIconIndirect(&info).unwrap_or_default();
        let _ = DeleteObject(HGDIOBJ(color.0));
        let _ = DeleteObject(HGDIOBJ(mask.0));
        icon
    }
}

fn icon_data(hwnd: HWND, v: View) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP,
        uCallbackMessage: WM_TRAY,
        hIcon: ICONS.get().map(|i| i.for_view(v)).unwrap_or_default(),
        ..Default::default()
    };
    let tip = format!("block it. · {}", v.line());
    for (d, s) in nid.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
        *d = s;
    }
    nid
}

fn add_icon(hwnd: HWND) {
    let mut nid = icon_data(hwnd, view());
    nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    // SAFETY: `nid` is fully set up for our window.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
    }
}

fn update_icon(hwnd: HWND) {
    let nid = icon_data(hwnd, view());
    // SAFETY: as above.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn remove_icon(hwnd: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        ..Default::default()
    };
    // SAFETY: as above.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

// ---- window + menu ---------------------------------------------------------

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            // Version 4: the event is in LOWORD(lParam), the point in wParam.
            let event = (lp.0 & 0xffff) as u32;
            if event == WM_CONTEXTMENU {
                let x = (wp.0 & 0xffff) as i16 as i32;
                let y = ((wp.0 >> 16) & 0xffff) as i16 as i32;
                show_menu(hwnd, x, y);
            } else if event == NIN_SELECT || event == NIN_KEYSELECT || event == NIN_BALLOONUSERCLICK
            {
                open_app(None);
            }
            LRESULT(0)
        }
        WM_STATUS => {
            update_icon(hwnd);
            LRESULT(0)
        }
        WM_UPDATE => {
            show_update_notice(hwnd);
            LRESULT(0)
        }
        WM_CLOSE => {
            // From the agent (uninstall/update) or Quit: same clean exit.
            // SAFETY: our own window.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            remove_icon(hwnd);
            // SAFETY: plain call on the window's thread.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        m if Some(&m) == TASKBAR_CREATED.get() => {
            // Explorer restarted: the icon must be added again.
            add_icon(hwnd);
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn show_menu(hwnd: HWND, x: i32, y: i32) {
    wake_worker();
    let v = view();
    let paused = matches!(v, View::Paused { .. });
    // SAFETY: the menu is ours and destroyed below; strings outlive the
    // calls. SetForegroundWindow + WM_NULL is the documented way to make a
    // tray menu close when you click elsewhere.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let item = |flags, id: usize, text: &str| {
            let w = wide(text);
            let _ = AppendMenuW(menu, flags, id, PCWSTR(w.as_ptr()));
        };
        item(MF_STRING | MF_DISABLED | MF_GRAYED, 0, &v.line());
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        item(MF_STRING, ID_OPEN, "Open block it.");
        if let Some(v) = new_version() {
            item(MF_STRING, ID_UPDATE, &format!("Update to {v}…"));
        }
        // Resume stays (it protects); Pause can be phone-only (S17c).
        if paused || !PHONE_PAUSE.load(Ordering::Relaxed) {
            item(
                MF_STRING,
                ID_PAUSE,
                if paused { "Resume…" } else { "Pause…" },
            );
        }
        item(MF_STRING, ID_STRUGGLING, "I'm struggling");
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        item(MF_STRING, ID_QUIT, "Quit");
        let _ = SetMenuDefaultItem(menu, ID_OPEN as u32, 0);

        let (mut x, mut y) = (x, y);
        if x == 0 && y == 0 {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            (x, y) = (p.x, p.y);
        }
        let _ = SetForegroundWindow(hwnd);
        let flags = TPM_RIGHTBUTTON
            | TPM_BOTTOMALIGN
            | windows::Win32::UI::WindowsAndMessaging::TPM_RETURNCMD;
        let cmd = TrackPopupMenuEx(menu, flags.0, x, y, hwnd, None).0 as usize;
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        match cmd {
            ID_OPEN | ID_UPDATE => open_app(None),
            ID_PAUSE => open_app(Some("--pause")),
            ID_STRUGGLING => open_app(Some("--struggling")),
            ID_QUIT => {
                // Until the next sign-in (or until the app is opened).
                tray::set_quit(true);
                let _ = DestroyWindow(hwnd);
            }
            _ => {}
        }
    }
}

/// Bring the open app to the front, or start it (`--pause`: the unlock
/// screen says why; `--struggling`: the support screen, like the card's
/// button, always a fresh window).
fn open_app(arg: Option<&str>) {
    let exe = here().join("blockit.exe");
    if arg != Some("--struggling")
        && let Some(w) = find_app_window(&exe)
    {
        // SAFETY: a window handle we just found; the tray had the click, so
        // Windows lets it hand the foreground on.
        unsafe {
            if IsIconic(w).as_bool() {
                let _ = ShowWindow(w, SW_RESTORE);
            }
            let _ = SetForegroundWindow(w);
        }
        return;
    }
    let mut cmd = std::process::Command::new(&exe);
    cmd.current_dir(here());
    if let Some(a) = arg {
        cmd.arg(a);
    }
    let _ = cmd.spawn();
}

fn find_app_window(exe: &std::path::Path) -> Option<HWND> {
    struct Find<'a> {
        exe: &'a std::path::Path,
        found: Option<HWND>,
    }
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: `lp` is the `Find` below, alive for the whole EnumWindows.
        let f = unsafe { &mut *(lp.0 as *mut Find<'_>) };
        // SAFETY: plain queries on a window handle.
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                return true.into();
            }
            let mut buf = [0u16; 32];
            let n = GetWindowTextW(hwnd, &mut buf).max(0) as usize;
            if String::from_utf16_lossy(&buf[..n]) != "block it." {
                return true.into();
            }
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if process_image(pid).is_some_and(|p| same_path(&p, f.exe)) {
                f.found = Some(hwnd);
                return false.into();
            }
        }
        true.into()
    }
    let mut f = Find { exe, found: None };
    // SAFETY: the callback only uses `f` during this call.
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut f as *mut Find<'_> as isize));
    }
    f.found
}

// ---- status worker -------------------------------------------------------

#[derive(Debug)]
struct Conn {
    pipe: Arc<Pipe>,
    reader: Reader,
}

/// The real service only (session 0), or in `--console` dev mode our own
/// `blockit-service.exe` next to us. Nothing secret is sent, but a fake
/// server shouldn't be able to show "Protecting".
fn trusted(p: &Pipe) -> bool {
    if p.server_session().ok() == Some(0) {
        return true;
    }
    let sibling = here().join("blockit-service.exe");
    p.server_pid()
        .ok()
        .and_then(process_image)
        .is_some_and(|a| same_path(&a, &sibling))
}

fn connect() -> Option<Conn> {
    let pipe = Pipe::connect(PIPE_NAME, 1000).ok()?;
    if !trusted(&pipe) {
        return None;
    }
    let pipe = Arc::new(pipe);
    let mut reader = Reader::new(pipe.clone()).ok()?;
    pipe.send(
        &UiToService::Hello {
            protocol: PROTOCOL_VERSION,
            ui_version: blockit_core::VERSION.into(),
        },
        3000,
    )
    .ok()?;
    match reader.next::<ServiceToUi>(&[], 5000) {
        Ok(Next::Msg(ServiceToUi::Welcome { protocol, .. })) if protocol == PROTOCOL_VERSION => {
            Some(Conn { pipe, reader })
        }
        _ => None,
    }
}

fn status(c: &mut Conn) -> Option<Status> {
    c.pipe.send(&UiToService::GetStatus, 3000).ok()?;
    match c.reader.next::<ServiceToUi>(&[], 5000) {
        Ok(Next::Msg(ServiceToUi::Status(s))) => Some(s),
        _ => None,
    }
}

fn worker(wake: Receiver<()>) {
    let mut conn: Option<Conn> = None;
    loop {
        if conn.is_none() {
            conn = connect();
        }
        let s = conn.as_mut().and_then(status);
        if s.is_none() {
            conn = None;
        }
        let v = s.as_ref().map_or(View::Off, View::from_status);
        PHONE_PAUSE.store(
            s.as_ref().is_some_and(|s| s.pause_phone_only),
            Ordering::Relaxed,
        );
        let changed = {
            let mut g = VIEW.lock().unwrap_or_else(|p| p.into_inner());
            let changed = *g != v || matches!(v, View::Paused { .. });
            *g = v;
            changed
        };
        if changed {
            let hwnd = HWND(WINDOW.load(Ordering::Relaxed) as *mut _);
            // SAFETY: plain post to our window.
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_STATUS, WPARAM(0), LPARAM(0));
            }
        }
        // While paused, tick each minute (the tip counts down) and right
        // when the pause ends.
        let wait = match v {
            View::Paused { until_ms } => {
                let left = (until_ms - now_ms()).max(0) as u64;
                Duration::from_millis(left % 60_000 + 200).min(POLL)
            }
            _ => POLL,
        };
        match wake.recv_timeout(wait) {
            Ok(()) => {
                // A burst of wakes (menu opened twice) is one refresh.
                while wake.try_recv().is_ok() {}
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

// ---- S21: update check -----------------------------------------------------

/// First check a few minutes after sign-in (never slows the start), then at
/// most once a day. One small GET to GitHub's public API: no personal data.
const UPDATE_FIRST: Duration = Duration::from_secs(3 * 60);
const UPDATE_EVERY_MS: i64 = 24 * 60 * 60 * 1000;
const UPDATE_RECHECK: Duration = Duration::from_secs(60 * 60);

fn update_state_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(
        PathBuf::from(base)
            .join("blockit")
            .join("update-check.json"),
    )
}

fn read_update_state() -> serde_json::Value {
    update_state_path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| serde_json::json!({}))
}

fn write_update_state(v: &serde_json::Value) {
    if let Some(p) = update_state_path() {
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, v.to_string());
    }
}

fn set_new_version(v: Option<String>) {
    *NEW_VERSION.lock().unwrap_or_else(|p| p.into_inner()) = v;
}

fn new_version() -> Option<String> {
    NEW_VERSION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

fn update_loop() {
    use blockit_cloud::update::{Platform, check, is_newer};
    let current = blockit_core::VERSION;
    // A release seen yesterday still shows in the menu after a restart.
    let st = read_update_state();
    if let Some(l) = st["latest"].as_str()
        && is_newer(l, current)
    {
        set_new_version(Some(l.to_string()));
    }
    std::thread::sleep(UPDATE_FIRST);
    loop {
        let mut st = read_update_state();
        let last = st["checked_ms"].as_i64().unwrap_or(0);
        let now = now_ms();
        if now - last >= UPDATE_EVERY_MS || now < last {
            let http = blockit_cloud::winhttp::WinHttp::with_timeout(8000).ok();
            // Offline or rate limited: try again in an hour.
            if let Some(Ok(found)) = http.map(|h| check(&h, current, Platform::Windows)) {
                st["checked_ms"] = now.into();
                st["latest"] = found
                    .as_ref()
                    .map_or(serde_json::Value::Null, |r| r.version.clone().into());
                let fresh = found
                    .as_ref()
                    .filter(|r| st["notified"].as_str() != Some(r.version.as_str()))
                    .map(|r| r.version.clone());
                set_new_version(found.map(|r| r.version));
                if let Some(v) = fresh {
                    st["notified"] = v.into();
                    let hwnd = HWND(WINDOW.load(Ordering::Relaxed) as *mut _);
                    // SAFETY: plain post to our window.
                    unsafe {
                        let _ = PostMessageW(Some(hwnd), WM_UPDATE, WPARAM(0), LPARAM(0));
                    }
                }
                write_update_state(&st);
            }
        }
        std::thread::sleep(UPDATE_RECHECK);
    }
}

/// One Windows notification per new release (Focus Assist is respected).
fn show_update_notice(hwnd: HWND) {
    let Some(v) = new_version() else {
        return;
    };
    let mut nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        uFlags: NIF_INFO,
        dwInfoFlags: NIIF_INFO | NIIF_RESPECT_QUIET_TIME,
        ..Default::default()
    };
    let title = "Update available";
    let text = format!(
        "block it. {v} is ready. Open block it. and press Update (it asks for the password)."
    );
    for (d, s) in nid
        .szInfoTitle
        .iter_mut()
        .zip(title.encode_utf16().take(63))
    {
        *d = s;
    }
    for (d, s) in nid.szInfo.iter_mut().zip(text.encode_utf16().take(255)) {
        *d = s;
    }
    // SAFETY: `nid` is fully set up for our icon.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}
