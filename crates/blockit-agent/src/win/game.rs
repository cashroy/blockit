//! Windows facts for Game mode / stream mode / battery mode (rules live in
//! `crate::game`): Game Bar's known games, process image paths, whether a
//! streaming/recording app runs, AC vs battery.

use crate::game::{is_capture_app, is_game, norm_path};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW,
    RegOpenKeyExW,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::core::{PCWSTR, PWSTR, w};

/// Re-read Game Bar's list this often (new games get added while running).
const KNOWN_TTL: Duration = Duration::from_secs(600);
/// Look for streaming apps this often.
const CAPTURE_EVERY: Duration = Duration::from_secs(5);

/// Game Bar's known games: `HKCU\System\GameConfigStore\Children\*\MatchedExeFullPath`.
pub fn known_games() -> Vec<String> {
    let mut out = Vec::new();
    // SAFETY: key handles are closed before returning; buffers sized as passed.
    unsafe {
        let mut root = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!(r"System\GameConfigStore\Children"),
            Some(0),
            KEY_READ,
            &mut root,
        ) != ERROR_SUCCESS
        {
            return out;
        }
        for i in 0..4096u32 {
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            if RegEnumKeyExW(
                root,
                i,
                Some(PWSTR(name.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            ) != ERROR_SUCCESS
            {
                break;
            }
            let mut buf = [0u16; 1024];
            let mut bytes = (buf.len() * 2) as u32;
            if RegGetValueW(
                root,
                PCWSTR(name.as_ptr()),
                w!("MatchedExeFullPath"),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut bytes),
            ) == ERROR_SUCCESS
            {
                let n = (bytes as usize / 2).saturating_sub(1).min(buf.len());
                let p = String::from_utf16_lossy(&buf[..n]);
                let p = p.trim_end_matches('\0');
                if !p.is_empty() {
                    out.push(norm_path(p));
                }
            }
        }
        let _ = RegCloseKey(root);
    }
    out
}

/// Full image path of a process.
pub fn image_path(pid: u32) -> Option<String> {
    // SAFETY: handle is closed before returning; buffer length is passed in.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let r =
            QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        r.ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// Is any streaming/recording app running? (one process snapshot, ~1 ms)
pub fn capture_app_running() -> bool {
    // SAFETY: snapshot handle closed before returning; entry sized as required.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return false;
        };
        let mut e = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = false;
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let n = e
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(e.szExeFile.len());
            if is_capture_app(&String::from_utf16_lossy(&e.szExeFile[..n])) {
                found = true;
                break;
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        found
    }
}

/// Running on battery (no AC)?
pub fn on_battery() -> bool {
    let mut s = SYSTEM_POWER_STATUS::default();
    // SAFETY: out-pointer to a local.
    unsafe { GetSystemPowerStatus(&mut s) }.is_ok() && s.ACLineStatus == 0
}

/// Caches the facts the watcher asks for every poll.
#[derive(Debug)]
pub struct Facts {
    known: Vec<String>,
    known_at: Instant,
    /// pid → is a game (process image paths don't change).
    games: HashMap<u32, bool>,
    capture: bool,
    capture_at: Option<Instant>,
}

impl Default for Facts {
    fn default() -> Self {
        Self::new()
    }
}

impl Facts {
    pub fn new() -> Self {
        Self {
            known: known_games(),
            known_at: Instant::now(),
            games: HashMap::new(),
            capture: false,
            capture_at: None,
        }
    }

    pub fn is_game(&mut self, pid: u32, user: &[String]) -> bool {
        if self.known_at.elapsed() >= KNOWN_TTL {
            self.known = known_games();
            self.known_at = Instant::now();
            self.games.clear();
        }
        if let Some(&g) = self.games.get(&pid) {
            return g;
        }
        let g = image_path(pid).is_some_and(|p| is_game(&p, &self.known, user));
        if self.games.len() > 256 {
            self.games.clear();
        }
        self.games.insert(pid, g);
        g
    }

    pub fn capture_app(&mut self) -> bool {
        if self.capture_at.is_none_or(|t| t.elapsed() >= CAPTURE_EVERY) {
            self.capture = capture_app_running();
            self.capture_at = Some(Instant::now());
        }
        self.capture
    }
}
