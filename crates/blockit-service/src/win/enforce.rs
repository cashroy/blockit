//! System protections (S10), the Windows part: keeps the hosts file, the
//! browser policies and the adapters' DNS servers the way
//! [`crate::protect`] says, and puts them back when someone changes them.
//!
//! One thread, asleep almost always. It wakes on: a config change (the
//! settings app), a change in the `etc` folder (hosts), anything under
//! `HKLM\SOFTWARE\Policies`, anything under the TCP/IP interface keys
//! (DNS servers, new adapters), and otherwise once a minute (schedules
//! that change the strictness, a missed notification). Each wake reads the
//! three parts (~1 ms) and writes only what differs, so its own writes
//! wake it once more and find nothing to do.
//!
//! `--console` runs a **preview** unless `--enforce` is given: nothing on
//! the system changes; what would be written goes to `hosts.preview`,
//! `policies.preview.txt` and `dns.preview.txt` in the data folder.

use crate::protect::{
    self, DnsBackup, FAMILY_DNS_V4, FAMILY_DNS_V6, POLICIES_ROOT, RegValue, RestoreLimit, Target,
};
use crate::slog;
use crate::state::{Record, unix_ms};
use crate::win::run::Ctx;
use blockit_core::config::{Protection, Strictness};
use blockit_core::pipe::{Event, Waited, wait_any, wide};
use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS, HANDLE, WIN32_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{
    DNS_INTERFACE_SETTINGS, DNS_INTERFACE_SETTINGS_VERSION1, DNS_SETTING_IPV6,
    DNS_SETTING_NAMESERVER, FreeInterfaceDnsSettings, GAA_FLAG_SKIP_ANYCAST,
    GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_FRIENDLY_NAME, GAA_FLAG_SKIP_MULTICAST,
    GAA_FLAG_SKIP_UNICAST, GetAdaptersAddresses, GetInterfaceDnsSettings, IP_ADAPTER_ADDRESSES_LH,
    SetInterfaceDnsSettings,
};
use windows::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_NOTIFY, KEY_READ, KEY_WRITE, REG_DWORD,
    REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME, REG_OPTION_NON_VOLATILE, REG_SZ,
    REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteValueW,
    RegNotifyChangeKeyValue, RegOpenKeyExW, RegQueryInfoKeyW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::{GUID, PCWSTR, PWSTR, s, w};

/// Fallback check when nothing wakes us.
const CHECK_EVERY_MS: u32 = 60_000;
/// Let a burst of changes settle before reading.
const SETTLE_MS: u32 = 500;
/// Re-resolve the SafeSearch addresses this often (on failure: sooner).
const RESOLVE_EVERY: Duration = Duration::from_secs(24 * 3600);
const RESOLVE_RETRY: Duration = Duration::from_secs(600);
/// Ethernet, Wi-Fi, mobile broadband.
const DNS_IF_TYPES: [u32; 4] = [6, 71, 243, 244];
const TCPIP_IFACES: [&str; 2] = [
    r"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters\Interfaces",
    r"SYSTEM\CurrentControlSet\Services\Tcpip6\Parameters\Interfaces",
];

/// What one part's check did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Same,
    /// Brought in line with a new config (or the first time).
    Applied,
    /// Someone else had changed it; put back.
    Restored,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Hosts,
    Policies,
    Dns,
}

impl Part {
    const ALL: [Part; 3] = [Part::Hosts, Part::Policies, Part::Dns];

    fn name(self) -> &'static str {
        match self {
            Part::Hosts => "hosts",
            Part::Policies => "browser_policies",
            Part::Dns => "dns",
        }
    }

    fn idx(self) -> usize {
        self as usize
    }
}

/// What the parts were last brought in line with. A part that drifts while
/// this stays the same was changed by someone else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Wanted {
    protection: Protection,
    strictness: Strictness,
    /// Bumped when the resolved SafeSearch addresses change.
    ips_gen: u32,
}

#[derive(Debug)]
pub struct Enforcer {
    /// `false`: preview only (dev console).
    real: bool,
    data: PathBuf,
    hosts_path: PathBuf,
    ips: BTreeMap<Target, Vec<IpAddr>>,
    ips_gen: u32,
    next_resolve: Option<Instant>,
    /// Per part: the wanted state it was last brought in line with.
    applied: [Option<Wanted>; 3],
    limits: [RestoreLimit; 3],
    resting: [bool; 3],
    last_error: [Option<String>; 3],
    backup: DnsBackup,
    preview: BTreeMap<&'static str, String>,
}

fn hosts_path() -> PathBuf {
    let root =
        std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    root.join(r"System32\drivers\etc\hosts")
}

impl Enforcer {
    pub fn new(real: bool, data: PathBuf) -> Self {
        let backup = std::fs::read(data.join("dns_backup.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let limit = || RestoreLimit::new(6, Duration::from_secs(600));
        Self {
            real,
            data,
            hosts_path: hosts_path(),
            ips: BTreeMap::new(),
            ips_gen: 0,
            next_resolve: None,
            applied: [None; 3],
            limits: [limit(), limit(), limit()],
            resting: [false; 3],
            last_error: [None, None, None],
            backup,
            preview: BTreeMap::new(),
        }
    }

    /// Bring every part in line with `p`. Returns the parts that had been
    /// changed by someone else and were put back.
    pub fn check(&mut self, p: Protection, s: Strictness) -> Vec<&'static str> {
        let now = Instant::now();
        if p.safe_search && self.next_resolve.is_none_or(|t| now >= t) {
            self.resolve(now);
        }
        let want = Wanted {
            protection: p,
            strictness: s,
            ips_gen: self.ips_gen,
        };
        let mut restored = Vec::new();
        for part in Part::ALL {
            let i = part.idx();
            let drift = self.applied[i] == Some(want);
            let r = match part {
                Part::Hosts => self.hosts(&p, s, drift, now),
                Part::Policies => self.policies(&p, s, drift, now),
                Part::Dns => self.dns(&p, drift, now),
            };
            match r {
                Ok(change) => {
                    if self.last_error[i].take().is_some() {
                        slog!("protection {}: working again", part.name());
                    }
                    if change == Change::Restored && self.real {
                        slog!(
                            "protection {}: changed outside block it.; put back",
                            part.name()
                        );
                        restored.push(part.name());
                    }
                    self.applied[i] = Some(want);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => {
                    let msg = e.to_string();
                    if self.last_error[i].as_deref() != Some(&msg) {
                        slog!("protection {}: {msg}", part.name());
                        self.last_error[i] = Some(msg);
                    }
                    // Not in line: the next success isn't a restore.
                    self.applied[i] = None;
                }
            }
        }
        restored
    }

    /// Remove everything (uninstall, or leaving the dev console).
    pub fn clear(&mut self) {
        let off = Protection {
            safe_search: false,
            allow_youtube: false,
            family_dns: false,
            disable_browser_doh: false,
            block_incognito: false,
            close_tab: false,
            phone_pause_only: false,
        };
        self.applied = [None; 3];
        self.check(off, Strictness::Standard);
        slog!("protection: hosts block, browser policies and family DNS removed");
    }

    /// May a drifted part be put back now? (Rests a part that keeps being
    /// undone instead of fighting over it.)
    fn may_restore(&mut self, part: Part, drift: bool, now: Instant) -> io::Result<()> {
        if !drift || !self.real {
            return Ok(());
        }
        let i = part.idx();
        if self.limits[i].allow(now) {
            self.resting[i] = false;
            return Ok(());
        }
        if !self.resting[i] {
            self.resting[i] = true;
            slog!(
                "protection {}: undone {} times in {} min; waiting before putting it back again",
                part.name(),
                self.limits[i].max,
                self.limits[i].window.as_secs() / 60
            );
        }
        Err(io::ErrorKind::WouldBlock.into())
    }

    fn resolve(&mut self, now: Instant) {
        let mut all_ok = true;
        let mut ips = BTreeMap::new();
        for t in Target::ALL {
            let mut got: Vec<IpAddr> = (t.host(), 443)
                .to_socket_addrs()
                .map(|a| a.map(|s| s.ip()).filter(protect::usable_ip).collect())
                .unwrap_or_default();
            if got.iter().all(IpAddr::is_ipv6) {
                // No IPv4 answer at all: the lookup failed.
                all_ok = false;
            }
            let known = self.ips.get(&t).cloned().unwrap_or_else(|| t.fallback());
            ips.insert(t, protect::per_family(&mut got, &known));
        }
        if ips != self.ips {
            self.ips = ips;
            self.ips_gen += 1;
        }
        self.next_resolve = Some(now + if all_ok { RESOLVE_EVERY } else { RESOLVE_RETRY });
    }

    fn write_preview(&mut self, file: &'static str, text: String) -> io::Result<()> {
        if self.preview.get(file) == Some(&text) {
            return Ok(());
        }
        std::fs::write(self.data.join(file), &text)?;
        slog!("protection preview: wrote {file} (nothing on the system was changed)");
        self.preview.insert(file, text);
        Ok(())
    }

    // ---- hosts ---------------------------------------------------------

    fn hosts(
        &mut self,
        p: &Protection,
        s: Strictness,
        drift: bool,
        now: Instant,
    ) -> io::Result<Change> {
        let bytes = match std::fs::read(&self.hosts_path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(io::Error::new(e.kind(), format!("reading hosts: {e}"))),
        };
        let (text, utf8) = decode(&bytes);
        let entries = protect::hosts_entries(p, s);
        let nl = protect::line_ending(&text);
        let block = protect::render_block(
            &entries,
            |t| self.ips.get(&t).cloned().unwrap_or_else(|| t.fallback()),
            nl,
        );
        let managed = protect::managed_names(&entries);
        let new = protect::merge_hosts(&text, block.as_deref(), &managed);
        if new == text {
            return Ok(Change::Same);
        }
        if !self.real {
            self.write_preview("hosts.preview", new)?;
            return Ok(Change::Applied);
        }
        self.may_restore(Part::Hosts, drift, now)?;
        write_hosts(&self.hosts_path, &encode(&new, utf8))?;
        flush_dns_cache();
        if !drift {
            match &block {
                Some(_) => slog!(
                    "protection hosts: SafeSearch block written ({} names)",
                    entries.len()
                ),
                None => slog!("protection hosts: SafeSearch block removed"),
            }
        }
        Ok(changed(drift))
    }

    // ---- browser policies ---------------------------------------------

    fn policies(
        &mut self,
        p: &Protection,
        s: Strictness,
        drift: bool,
        now: Instant,
    ) -> io::Result<Change> {
        let want = protect::policies(p, s);
        let mut sets = Vec::new();
        let mut dels = Vec::new();
        for pol in &want {
            if reg_get(pol.key, pol.name).as_ref() != Some(&pol.value) {
                sets.push(pol.clone());
            }
        }
        for ((key, name), ours) in protect::managed_policies() {
            if want.iter().any(|x| x.key == key && x.name == name) {
                continue;
            }
            if reg_get(key, name).is_some_and(|v| ours.contains(&v)) {
                dels.push((key, name));
            }
        }
        if sets.is_empty() && dels.is_empty() {
            return Ok(Change::Same);
        }
        if !self.real {
            let mut t = String::from("HKLM\\SOFTWARE\\Policies changes block it. would make:\r\n");
            for x in &sets {
                t += &format!("set    {}\\{} = {:?}\r\n", x.key, x.name, x.value);
            }
            for (k, n) in &dels {
                t += &format!("delete {k}\\{n}\r\n");
            }
            self.write_preview("policies.preview.txt", t)?;
            return Ok(Change::Applied);
        }
        self.may_restore(Part::Policies, drift, now)?;
        for x in &sets {
            reg_set(x.key, x.name, &x.value).map_err(|e| {
                io::Error::new(e.kind(), format!("setting {}\\{}: {e}", x.key, x.name))
            })?;
        }
        for (k, n) in &dels {
            reg_delete(k, n)
                .map_err(|e| io::Error::new(e.kind(), format!("removing {k}\\{n}: {e}")))?;
        }
        if !drift {
            slog!(
                "protection browser policies: {} set, {} removed",
                sets.len(),
                dels.len()
            );
        }
        Ok(changed(drift))
    }

    // ---- family DNS ----------------------------------------------------

    fn save_backup(&self) -> io::Result<()> {
        let path = self.data.join("dns_backup.json");
        if self.backup.adapters.is_empty() {
            return match std::fs::remove_file(&path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        std::fs::write(&path, serde_json::to_vec_pretty(&self.backup)?)
    }

    fn dns(&mut self, p: &Protection, drift: bool, now: Instant) -> io::Result<Change> {
        let adapters = adapters()?;
        // An adapter we had set before was changed back (a new adapter
        // getting family DNS isn't someone undoing it).
        let mut undone = false;
        // (guid, v4, v6) to set.
        let mut plan: Vec<(String, GUID, String, String)> = Vec::new();
        let mut gone = Vec::new();
        if p.family_dns {
            for (name, guid) in &adapters {
                let (v4, v6) = (get_dns(*guid, false)?, get_dns(*guid, true)?);
                if !protect::same_servers(&v4, FAMILY_DNS_V4)
                    || !protect::same_servers(&v6, FAMILY_DNS_V6)
                {
                    if self.real && !self.backup.remember(name, &v4, &v6) {
                        undone = true;
                    }
                    plan.push((
                        name.clone(),
                        *guid,
                        FAMILY_DNS_V4.into(),
                        FAMILY_DNS_V6.into(),
                    ));
                }
            }
        } else {
            for (name, prev) in &self.backup.adapters {
                let Some((_, guid)) = adapters.iter().find(|(n, _)| n == name) else {
                    gone.push(name.clone());
                    continue;
                };
                let (v4, v6) = (get_dns(*guid, false)?, get_dns(*guid, true)?);
                // Put back only what is still ours.
                let v4 = if protect::same_servers(&v4, FAMILY_DNS_V4) {
                    prev.v4.clone()
                } else {
                    v4
                };
                let v6 = if protect::same_servers(&v6, FAMILY_DNS_V6) {
                    prev.v6.clone()
                } else {
                    v6
                };
                plan.push((name.clone(), *guid, v4, v6));
            }
        }
        if plan.is_empty() && gone.is_empty() {
            return Ok(Change::Same);
        }
        if !self.real {
            let mut t = String::from("DNS changes block it. would make:\r\n");
            for (n, _, v4, v6) in &plan {
                t += &format!("{n}: IPv4 [{v4}] IPv6 [{v6}]\r\n");
            }
            self.write_preview("dns.preview.txt", t)?;
            return Ok(Change::Applied);
        }
        let drift = drift && undone;
        self.may_restore(Part::Dns, drift, now)?;
        // The backup is on disk before any adapter changes.
        self.save_backup()?;
        for (name, guid, v4, v6) in &plan {
            set_dns(*guid, false, v4)?;
            set_dns(*guid, true, v6)?;
            if !p.family_dns {
                self.backup.adapters.remove(name);
            }
        }
        for g in &gone {
            self.backup.adapters.remove(g);
        }
        self.save_backup()?;
        flush_dns_cache();
        if !drift && !plan.is_empty() {
            if p.family_dns {
                slog!(
                    "protection dns: family DNS set on {} adapter(s)",
                    plan.len()
                );
            } else {
                slog!(
                    "protection dns: previous DNS put back on {} adapter(s)",
                    plan.len()
                );
            }
        }
        Ok(changed(drift))
    }
}

fn changed(drift: bool) -> Change {
    if drift {
        Change::Restored
    } else {
        Change::Applied
    }
}

/// Hosts files are ASCII in practice; anything that isn't UTF-8 is kept
/// byte for byte (as Latin-1).
fn decode(b: &[u8]) -> (String, bool) {
    match std::str::from_utf8(b) {
        Ok(s) => (s.to_string(), true),
        Err(_) => (b.iter().map(|&c| c as char).collect(), false),
    }
}

fn encode(s: &str, utf8: bool) -> Vec<u8> {
    if utf8 {
        s.as_bytes().to_vec()
    } else {
        s.chars()
            .map(|c| u8::try_from(c as u32).unwrap_or(b'?'))
            .collect()
    }
}

/// In place (keeps the file's ACL and identity); clears read-only for the
/// write and sets it again after.
fn write_hosts(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let ro = std::fs::metadata(path)
        .map(|m| m.permissions().readonly())
        .unwrap_or(false);
    let set_ro = |on: bool| -> io::Result<()> {
        let mut perm = std::fs::metadata(path)?.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(on);
        std::fs::set_permissions(path, perm)
    };
    if ro {
        set_ro(false)?;
    }
    let r = std::fs::write(path, bytes);
    if ro {
        let _ = set_ro(true);
    }
    r.map_err(|e| io::Error::new(e.kind(), format!("writing hosts: {e}")))
}

/// `DnsFlushResolverCache` (exported by dnsapi.dll, not in the SDK
/// headers), so new answers apply now rather than after the cached TTLs.
fn flush_dns_cache() {
    // SAFETY: the export takes no arguments and returns a BOOL.
    unsafe {
        if let Ok(m) = LoadLibraryW(w!("dnsapi.dll"))
            && let Some(f) = GetProcAddress(m, s!("DnsFlushResolverCache"))
        {
            let f: unsafe extern "system" fn() -> i32 = std::mem::transmute(f);
            f();
        }
    }
}

// ---- registry ------------------------------------------------------------

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: we own the handle.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn os_err(e: WIN32_ERROR) -> io::Error {
    io::Error::from_raw_os_error(e.0 as i32)
}

fn policy_path(key: &str) -> Vec<u16> {
    wide(&format!(r"{POLICIES_ROOT}\{key}"))
}

fn open(path: &[u16], access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> Option<Key> {
    let mut h = HKEY::default();
    // SAFETY: valid nul-terminated path; out-param.
    let r = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(path.as_ptr()),
            Some(0),
            access,
            &mut h,
        )
    };
    (r == ERROR_SUCCESS).then_some(Key(h))
}

fn reg_get(key: &str, name: &str) -> Option<RegValue> {
    let k = open(&policy_path(key), KEY_READ)?;
    let n = wide(name);
    let mut ty = REG_VALUE_TYPE::default();
    let mut buf = [0u8; 512];
    let mut len = buf.len() as u32;
    // SAFETY: valid key and name; buffer sized as passed.
    let r = unsafe {
        RegQueryValueExW(
            k.0,
            PCWSTR(n.as_ptr()),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
    };
    if r != ERROR_SUCCESS {
        return None;
    }
    let data = &buf[..len as usize];
    if ty == REG_DWORD && data.len() == 4 {
        Some(RegValue::Dword(u32::from_le_bytes([
            data[0], data[1], data[2], data[3],
        ])))
    } else if ty == REG_SZ {
        let u: Vec<u16> = data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        Some(RegValue::Sz(
            String::from_utf16_lossy(&u)
                .trim_end_matches('\0')
                .to_string(),
        ))
    } else {
        // Some other type: not ours (it gets overwritten if we want it).
        Some(RegValue::Sz(format!("<type {}>", ty.0)))
    }
}

fn reg_set(key: &str, name: &str, v: &RegValue) -> io::Result<()> {
    let path = policy_path(key);
    let mut h = HKEY::default();
    // SAFETY: valid path; out-param.
    let r = unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(path.as_ptr()),
            Some(0),
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_READ | KEY_WRITE,
            None,
            &mut h,
            None,
        )
    };
    if r != ERROR_SUCCESS {
        return Err(os_err(r));
    }
    let k = Key(h);
    let n = wide(name);
    let (ty, bytes) = match v {
        RegValue::Dword(d) => (REG_DWORD, d.to_le_bytes().to_vec()),
        RegValue::Sz(s) => (
            REG_SZ,
            wide(s).iter().flat_map(|c| c.to_le_bytes()).collect(),
        ),
    };
    // SAFETY: valid key, name and data.
    let r = unsafe { RegSetValueExW(k.0, PCWSTR(n.as_ptr()), Some(0), ty, Some(&bytes)) };
    if r == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(os_err(r))
    }
}

fn reg_delete(key: &str, name: &str) -> io::Result<()> {
    let Some(k) = open(&policy_path(key), KEY_WRITE) else {
        return Ok(());
    };
    let n = wide(name);
    // SAFETY: valid key and name.
    let r = unsafe { RegDeleteValueW(k.0, PCWSTR(n.as_ptr())) };
    if r == ERROR_SUCCESS || r.0 == 2 {
        Ok(())
    } else {
        Err(os_err(r))
    }
}

/// Policy keys our policies may have created, deepest first (S11
/// uninstall). Each is deleted only when it has no values and no subkeys
/// left, so someone else's policies stay.
const POLICY_KEYS: [&str; 8] = [
    r"Mozilla\Firefox\DNSOverHTTPS",
    r"Mozilla\Firefox",
    "Mozilla",
    r"BraveSoftware\Brave",
    "BraveSoftware",
    r"Google\Chrome",
    "Google",
    r"Microsoft\Edge",
];

/// Remove the policy keys left empty once our values are gone.
pub fn remove_empty_policy_keys() {
    for key in POLICY_KEYS {
        let empty = open(&policy_path(key), KEY_READ).is_some_and(|k| {
            let (mut subkeys, mut values) = (0u32, 0u32);
            // SAFETY: valid key; out-params.
            let r = unsafe {
                RegQueryInfoKeyW(
                    k.0,
                    None,
                    None,
                    None,
                    Some(&mut subkeys),
                    None,
                    None,
                    Some(&mut values),
                    None,
                    None,
                    None,
                    None,
                )
            };
            r == ERROR_SUCCESS && subkeys == 0 && values == 0
        });
        if empty {
            let path = policy_path(key);
            // SAFETY: valid path; RegDeleteKeyW only deletes a key with no
            // subkeys.
            let r = unsafe { RegDeleteKeyW(HKEY_LOCAL_MACHINE, PCWSTR(path.as_ptr())) };
            if r == ERROR_SUCCESS {
                slog!("protection: removed empty policy key {key}");
            }
        }
    }
}

// ---- adapters + DNS ------------------------------------------------------

/// Ethernet / Wi-Fi / mobile adapters: (`{GUID}` name, GUID).
fn adapters() -> io::Result<Vec<(String, GUID)>> {
    let flags = GAA_FLAG_SKIP_UNICAST
        | GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_DNS_SERVER
        | GAA_FLAG_SKIP_FRIENDLY_NAME;
    let mut len: u32 = 16 * 1024;
    for _ in 0..4 {
        // u64 for the struct's alignment.
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        let p = buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: buffer of `len` bytes; out-param.
        let r = unsafe { GetAdaptersAddresses(0, flags, None, Some(p), &mut len) };
        if r == ERROR_BUFFER_OVERFLOW.0 {
            continue;
        }
        if r == 232 {
            // ERROR_NO_DATA: no adapters.
            return Ok(Vec::new());
        }
        if r != 0 {
            return Err(io::Error::from_raw_os_error(r as i32));
        }
        let mut out = Vec::new();
        let mut cur = p;
        while !cur.is_null() {
            // SAFETY: a list node inside `buf`.
            let a = unsafe { &*cur };
            if DNS_IF_TYPES.contains(&a.IfType) {
                // SAFETY: nul-terminated ANSI string inside `buf`.
                let name = unsafe { a.AdapterName.to_string() }.unwrap_or_default();
                if let Ok(g) = GUID::try_from(name.trim_matches(['{', '}'])) {
                    out.push((name, g));
                }
            }
            cur = a.Next;
        }
        return Ok(out);
    }
    Err(io::Error::other("adapter list kept growing"))
}

fn get_dns(guid: GUID, v6: bool) -> io::Result<String> {
    let mut s = DNS_INTERFACE_SETTINGS {
        Version: DNS_INTERFACE_SETTINGS_VERSION1,
        Flags: if v6 { DNS_SETTING_IPV6 as u64 } else { 0 },
        ..Default::default()
    };
    // SAFETY: out-param; freed below.
    let r = unsafe { GetInterfaceDnsSettings(guid, &mut s) };
    if r != ERROR_SUCCESS {
        return Err(os_err(r));
    }
    // SAFETY: null or a nul-terminated string owned by `s`.
    let ns = if s.NameServer.is_null() {
        String::new()
    } else {
        unsafe { s.NameServer.to_string() }.unwrap_or_default()
    };
    // SAFETY: filled by GetInterfaceDnsSettings.
    unsafe { FreeInterfaceDnsSettings(&mut s) };
    Ok(ns)
}

/// Static servers, or automatic for an empty list.
fn set_dns(guid: GUID, v6: bool, servers: &str) -> io::Result<()> {
    let mut ns = wide(servers);
    let s = DNS_INTERFACE_SETTINGS {
        Version: DNS_INTERFACE_SETTINGS_VERSION1,
        Flags: DNS_SETTING_NAMESERVER as u64 | if v6 { DNS_SETTING_IPV6 as u64 } else { 0 },
        NameServer: PWSTR(ns.as_mut_ptr()),
        ..Default::default()
    };
    // SAFETY: valid settings; `ns` outlives the call.
    let r = unsafe { SetInterfaceDnsSettings(guid, &s) };
    if r == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::new(
            os_err(r).kind(),
            format!("setting DNS: {}", os_err(r)),
        ))
    }
}

// ---- change notifications -----------------------------------------------

/// A registry subtree we watch: a key opened for notify, and its event.
struct RegWatch {
    key: Key,
    event: Event,
}

impl RegWatch {
    fn new(path: &str) -> Option<Self> {
        let key = open(&wide(path), KEY_NOTIFY)?;
        let event = Event::new().ok()?;
        let w = Self { key, event };
        w.arm().then_some(w)
    }

    fn arm(&self) -> bool {
        self.event.reset();
        // SAFETY: valid key and event; asynchronous, tied to this thread.
        let r = unsafe {
            RegNotifyChangeKeyValue(
                self.key.0,
                true,
                REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET,
                Some(self.event.raw()),
                true,
            )
        };
        r == ERROR_SUCCESS
    }
}

struct DirWatch(HANDLE);

impl DirWatch {
    fn new(dir: &Path) -> Option<Self> {
        let w = wide(&dir.to_string_lossy());
        // SAFETY: valid path.
        unsafe {
            FindFirstChangeNotificationW(
                PCWSTR(w.as_ptr()),
                false,
                FILE_NOTIFY_CHANGE_LAST_WRITE
                    | FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_ATTRIBUTES,
            )
        }
        .ok()
        .map(Self)
    }

    fn arm(&self) -> bool {
        // SAFETY: valid change handle.
        unsafe { FindNextChangeNotification(self.0) }.is_ok()
    }
}

impl Drop for DirWatch {
    fn drop(&mut self) {
        // SAFETY: we own the handle.
        unsafe {
            let _ = FindCloseChangeNotification(self.0);
        }
    }
}

/// The protection thread: runs until `ctx.stop`.
pub fn run(ctx: Arc<Ctx>) {
    let real = ctx.enforce;
    let mut e = Enforcer::new(real, ctx.data.clone());
    if !real {
        slog!("protection: preview only (--console without --enforce); see *.preview files");
    }
    let hosts_dir = e
        .hosts_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let dir = DirWatch::new(&hosts_dir);
    let mut regs: Vec<RegWatch> = std::iter::once(POLICIES_ROOT)
        .chain(TCPIP_IFACES)
        .filter_map(RegWatch::new)
        .collect();
    if dir.is_none() || regs.len() < 3 {
        slog!("protection: some change notifications are unavailable; checking every minute");
    }
    loop {
        let (p, s) = ctx.protection();
        for part in e.check(p, s) {
            ctx.record(&Record::ProtectionRestored {
                at_ms: unix_ms(),
                part: part.into(),
            });
        }
        let mut handles = vec![ctx.stop.raw(), ctx.protect_wake.raw()];
        handles.extend(dir.as_ref().map(|d| d.0));
        let first_reg = handles.len();
        handles.extend(regs.iter().map(|r| r.event.raw()));
        let w = wait_any(&handles, CHECK_EVERY_MS);
        if ctx.stop.is_set() {
            break;
        }
        match w {
            Waited::Index(1) => ctx.protect_wake.reset(),
            Waited::Index(i) if i >= first_reg => {
                let r = &regs[i - first_reg];
                if !r.arm() {
                    regs.remove(i - first_reg);
                }
            }
            Waited::Index(_) => {
                if let Some(d) = &dir {
                    d.arm();
                }
            }
            Waited::Failed => std::thread::sleep(Duration::from_millis(CHECK_EVERY_MS as u64)),
            Waited::Timeout => {}
        }
        if wait_any(&[ctx.stop.raw()], SETTLE_MS) == Waited::Index(0) {
            break;
        }
    }
    if real && ctx.clear_protection_on_exit() {
        e.clear();
    } else if real {
        slog!("protection: stopping; protections stay in place");
    }
}
