//! System protections (S10), the pure part: what the hosts file, the
//! browser policies and the adapters' DNS servers should look like for a
//! given `protection` config. The Windows side (`win::enforce`) reads the
//! real state, compares it with this plan and fixes what differs.
//!
//! - **SafeSearch via hosts**: Google (every search domain), YouTube, Bing
//!   and DuckDuckGo names point at their SafeSearch addresses, in one
//!   marked block at the top of the hosts file. Lines elsewhere in the file
//!   that map one of those names are commented out (and restored when
//!   SafeSearch is turned off).
//! - **Browser policies** (`HKLM\SOFTWARE\Policies`): Chrome, Edge, Brave
//!   and Firefox: DNS-over-HTTPS off, private windows off, and the
//!   browsers' own SafeSearch switches.
//! - **Family DNS**: Cloudflare for Families (1.1.1.3, malware + adult
//!   content) on every Ethernet / Wi-Fi / mobile adapter; the previous
//!   servers are kept so turning it off restores them.

use blockit_core::config::{Protection, Strictness};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::time::{Duration, Instant};

pub const HOSTS_BEGIN: &str =
    "# >>> block it. SafeSearch (kept by the block it. service; edits here are undone) >>>";
pub const HOSTS_END: &str = "# <<< block it. <<<";
/// Prefix for a foreign line that maps a name we manage.
pub const HOSTS_DISABLED: &str = "# block it. disabled: ";

const GOOGLE_DOMAINS: &str = include_str!("../lists/google_domains.txt");

/// Cloudflare for Families, malware + adult content.
pub const FAMILY_DNS_V4: &str = "1.1.1.3,1.0.0.3";
pub const FAMILY_DNS_V6: &str = "2606:4700:4700::1113,2606:4700:4700::1003";

/// A SafeSearch address that names point at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Target {
    Google,
    YouTubeStrict,
    YouTubeModerate,
    Bing,
    DuckDuckGo,
}

impl Target {
    pub const ALL: [Target; 5] = [
        Target::Google,
        Target::YouTubeStrict,
        Target::YouTubeModerate,
        Target::Bing,
        Target::DuckDuckGo,
    ];

    /// The name the provider publishes for its SafeSearch address.
    pub fn host(self) -> &'static str {
        match self {
            Target::Google => "forcesafesearch.google.com",
            Target::YouTubeStrict => "restrict.youtube.com",
            Target::YouTubeModerate => "restrictmoderate.youtube.com",
            Target::Bing => "strict.bing.com",
            Target::DuckDuckGo => "safe.duckduckgo.com",
        }
    }

    /// Used when resolving [`Target::host`] fails (no network at boot).
    /// Resolved 2026-11-26.
    pub fn fallback(self) -> Vec<IpAddr> {
        let s: &[&str] = match self {
            Target::Google | Target::YouTubeStrict => &["216.239.38.120", "2001:4860:4802:32::78"],
            Target::YouTubeModerate => &["216.239.38.119", "2001:4860:4802:32::77"],
            Target::Bing => &[
                "150.171.27.16",
                "150.171.28.16",
                "2620:1ec:33::16",
                "2620:1ec:33:1::16",
            ],
            Target::DuckDuckGo => &["20.43.109.14"],
        };
        s.iter().filter_map(|a| a.parse().ok()).collect()
    }
}

/// Only public unicast addresses are accepted from DNS (a filtering
/// resolver may answer 0.0.0.0 or a block page on the LAN).
pub fn usable_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            !(a.is_unspecified()
                || a.is_loopback()
                || a.is_private()
                || a.is_link_local()
                || a.is_broadcast()
                || a.is_multicast()
                || a.octets()[0] == 100 && a.octets()[1] & 0xC0 == 64)
        }
        IpAddr::V6(a) => {
            let s = a.segments();
            !(a.is_unspecified()
                || a.is_loopback()
                || a.is_multicast()
                || s[0] & 0xFE00 == 0xFC00
                || s[0] & 0xFFC0 == 0xFE80
                || a.to_ipv4_mapped().is_some())
        }
    }
}

/// Fresh addresses for a target, family by family: Windows doesn't return
/// IPv6 answers on a PC without an IPv6 route, but the hosts block still
/// needs the IPv6 lines for when it has one, so a family DNS didn't answer
/// for keeps the `known` (last or built-in) addresses. Sorted, no repeats.
pub fn per_family(resolved: &mut Vec<IpAddr>, known: &[IpAddr]) -> Vec<IpAddr> {
    resolved.retain(usable_ip);
    let mut out = Vec::new();
    for v6 in [false, true] {
        let fresh: Vec<IpAddr> = resolved
            .iter()
            .copied()
            .filter(|a| a.is_ipv6() == v6)
            .collect();
        if fresh.is_empty() {
            out.extend(known.iter().copied().filter(|a| a.is_ipv6() == v6));
        } else {
            out.extend(fresh);
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Which hosts-file names point at which target.
pub fn hosts_entries(p: &Protection, s: Strictness) -> Vec<(String, Target)> {
    if !p.safe_search {
        return Vec::new();
    }
    let mut v = Vec::new();
    for d in GOOGLE_DOMAINS
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        v.push((d.to_string(), Target::Google));
        v.push((format!("www.{d}"), Target::Google));
    }
    let yt = if s == Strictness::Strict {
        Target::YouTubeStrict
    } else {
        Target::YouTubeModerate
    };
    if !p.allow_youtube {
        for n in [
            "www.youtube.com",
            "m.youtube.com",
            "youtubei.googleapis.com",
            "youtube.googleapis.com",
            "www.youtube-nocookie.com",
        ] {
            v.push((n.into(), yt));
        }
    }
    v.push(("www.bing.com".into(), Target::Bing));
    for n in [
        "duckduckgo.com",
        "www.duckduckgo.com",
        "start.duckduckgo.com",
    ] {
        v.push((n.into(), Target::DuckDuckGo));
    }
    v
}

/// The marked block (without a trailing newline), or `None` when nothing
/// is to be forced. `ips` gives each target's addresses; a target with
/// none is left out.
pub fn render_block(
    entries: &[(String, Target)],
    ips: impl Fn(Target) -> Vec<IpAddr>,
    nl: &str,
) -> Option<String> {
    if entries.is_empty() {
        return None;
    }
    let mut cache: BTreeMap<Target, Vec<IpAddr>> = BTreeMap::new();
    let mut out = vec![HOSTS_BEGIN.to_string()];
    for (name, t) in entries {
        let addrs = cache.entry(*t).or_insert_with(|| {
            let mut a = ips(*t);
            a.sort();
            a.dedup();
            a
        });
        for a in addrs.iter() {
            out.push(format!("{a} {name}"));
        }
    }
    out.push(HOSTS_END.into());
    Some(out.join(nl))
}

/// The names a hosts line maps, or `None` for comments, blank lines and
/// anything that doesn't start with an address.
fn mapping(line: &str) -> Option<Vec<String>> {
    let body = line.split('#').next().unwrap_or("");
    let mut it = body.split_whitespace();
    it.next()?.parse::<IpAddr>().ok()?;
    Some(it.map(str::to_ascii_lowercase).collect())
}

/// The line ending a file uses (CRLF unless it only has LF).
pub fn line_ending(text: &str) -> &'static str {
    if text.contains('\n') && !text.contains("\r\n") {
        "\n"
    } else {
        "\r\n"
    }
}

/// `existing` with our block replaced by `block` (put at the top, so it
/// wins over anything below), or removed when `block` is `None`. With a
/// block, foreign lines mapping any of `managed` are commented out; without
/// one, lines we commented out earlier are restored.
pub fn merge_hosts(existing: &str, block: Option<&str>, managed: &BTreeSet<String>) -> String {
    let nl = line_ending(existing);
    let ours = all_managed_names();
    let mut kept: Vec<String> = Vec::new();
    let mut inside = false;
    // The blank line we put after our block.
    let mut after_end = false;
    for line in existing.lines() {
        let t = line.trim_end_matches('\r');
        if t.trim() == HOSTS_BEGIN {
            inside = true;
            continue;
        }
        if t.trim() == HOSTS_END {
            inside = false;
            after_end = true;
            continue;
        }
        if std::mem::take(&mut after_end) && t.trim().is_empty() {
            continue;
        }
        if inside {
            // Our block only holds our mappings; anything else inside it
            // (its end marker was deleted, say) is someone's own line.
            let ours_only = mapping(t).is_some_and(|n| n.iter().all(|n| ours.contains(n)));
            if t.trim().is_empty() || ours_only {
                continue;
            }
        }
        // A line we disabled earlier is judged again as it was.
        let line = t.strip_prefix(HOSTS_DISABLED).unwrap_or(t);
        let clashes = mapping(line).is_some_and(|n| n.iter().any(|n| managed.contains(n)));
        if block.is_some() && clashes {
            kept.push(format!("{HOSTS_DISABLED}{line}"));
        } else {
            kept.push(line.to_string());
        }
    }
    let mut out = String::new();
    if let Some(b) = block {
        out.push_str(b);
        out.push_str(nl);
        if !kept.is_empty() {
            out.push_str(nl);
        }
    }
    for l in &kept {
        out.push_str(l);
        out.push_str(nl);
    }
    out
}

/// The names in `entries`, lower case.
pub fn managed_names(entries: &[(String, Target)]) -> BTreeSet<String> {
    entries
        .iter()
        .map(|(n, _)| n.to_ascii_lowercase())
        .collect()
}

/// Every name SafeSearch can manage (for removing clash markers when it's
/// turned off).
pub fn all_managed_names() -> BTreeSet<String> {
    let on = Protection {
        safe_search: true,
        ..Protection::default()
    };
    let mut s = managed_names(&hosts_entries(&on, Strictness::Strict));
    s.extend(managed_names(&hosts_entries(&on, Strictness::Standard)));
    s
}

/// A registry value under `HKLM\SOFTWARE\Policies`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum RegValue {
    Dword(u32),
    Sz(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    /// Under `HKLM\SOFTWARE\Policies`.
    pub key: &'static str,
    pub name: &'static str,
    pub value: RegValue,
}

pub const POLICIES_ROOT: &str = r"SOFTWARE\Policies";
const CHROME: &str = r"Google\Chrome";
const EDGE: &str = r"Microsoft\Edge";
const BRAVE: &str = r"BraveSoftware\Brave";
const FIREFOX: &str = r"Mozilla\Firefox";
const FIREFOX_DOH: &str = r"Mozilla\Firefox\DNSOverHTTPS";

fn pol(key: &'static str, name: &'static str, value: RegValue) -> Policy {
    Policy { key, name, value }
}

/// The browser policies `p` asks for.
pub fn policies(p: &Protection, s: Strictness) -> Vec<Policy> {
    use RegValue::{Dword, Sz};
    let mut v = Vec::new();
    if p.disable_browser_doh {
        for k in [CHROME, EDGE, BRAVE] {
            v.push(pol(k, "DnsOverHttpsMode", Sz("off".into())));
        }
        v.push(pol(FIREFOX_DOH, "Enabled", Dword(0)));
        v.push(pol(FIREFOX_DOH, "Locked", Dword(1)));
    }
    if p.block_incognito {
        // 1 = private windows unavailable.
        v.push(pol(CHROME, "IncognitoModeAvailability", Dword(1)));
        v.push(pol(BRAVE, "IncognitoModeAvailability", Dword(1)));
        v.push(pol(BRAVE, "TorDisabled", Dword(1)));
        v.push(pol(EDGE, "InPrivateModeAvailability", Dword(1)));
        v.push(pol(FIREFOX, "DisablePrivateBrowsing", Dword(1)));
    }
    if p.safe_search {
        // YouTube: 1 = moderate, 2 = strict (same as the hosts block).
        let yt = if s == Strictness::Strict { 2 } else { 1 };
        for k in [CHROME, EDGE, BRAVE] {
            v.push(pol(k, "ForceGoogleSafeSearch", Dword(1)));
            if !p.allow_youtube {
                v.push(pol(k, "ForceYouTubeRestrict", Dword(yt)));
            }
        }
        // 2 = strict.
        v.push(pol(EDGE, "ForceBingSafeSearch", Dword(2)));
    }
    v
}

/// Every (key, name) we may set, with every value we may set it to: a
/// value we no longer want is deleted only if it still holds one of ours
/// (a policy someone set themselves is left alone).
pub fn managed_policies() -> BTreeMap<(&'static str, &'static str), BTreeSet<RegValue>> {
    let all = Protection {
        safe_search: true,
        allow_youtube: false,
        family_dns: false,
        disable_browser_doh: true,
        block_incognito: true,
        close_tab: false,
        phone_pause_only: false,
    };
    let mut m: BTreeMap<_, BTreeSet<RegValue>> = BTreeMap::new();
    for s in [
        Strictness::Relaxed,
        Strictness::Standard,
        Strictness::Strict,
    ] {
        for p in policies(&all, s) {
            m.entry((p.key, p.name)).or_default().insert(p.value);
        }
    }
    m
}

/// Do two DNS server lists (comma/space separated) hold the same servers?
pub fn same_servers(a: &str, b: &str) -> bool {
    let set = |s: &str| -> BTreeSet<String> {
        s.split([',', ' ', ';'])
            .map(|x| x.trim().to_ascii_lowercase())
            .filter(|x| !x.is_empty())
            .collect()
    };
    set(a) == set(b)
}

/// An adapter's DNS servers before we set family DNS. Empty = automatic
/// (DHCP / router).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrevDns {
    pub v4: String,
    pub v6: String,
}

/// `dns_backup.json` in the data folder: adapter GUID → previous servers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DnsBackup {
    pub adapters: BTreeMap<String, PrevDns>,
}

impl DnsBackup {
    /// Remember an adapter's servers (once; a value that's already ours,
    /// e.g. after a crash, is remembered as automatic).
    pub fn remember(&mut self, guid: &str, v4: &str, v6: &str) -> bool {
        if self.adapters.contains_key(guid) {
            return false;
        }
        let keep = |cur: &str, ours: &str| {
            if same_servers(cur, ours) {
                String::new()
            } else {
                cur.to_string()
            }
        };
        self.adapters.insert(
            guid.to_string(),
            PrevDns {
                v4: keep(v4, FAMILY_DNS_V4),
                v6: keep(v6, FAMILY_DNS_V6),
            },
        );
        true
    }
}

/// Stops the service from fighting something that keeps undoing one part
/// (an antivirus "cleaning" the hosts file, say): at most `max` restores
/// in `window`, then that part rests until the window has passed.
#[derive(Debug, Clone)]
pub struct RestoreLimit {
    pub max: usize,
    pub window: Duration,
    times: Vec<Instant>,
}

impl RestoreLimit {
    pub fn new(max: usize, window: Duration) -> Self {
        Self {
            max,
            window,
            times: Vec::new(),
        }
    }

    /// May we restore now? Records the restore if so.
    pub fn allow(&mut self, now: Instant) -> bool {
        self.times.retain(|t| now.duration_since(*t) < self.window);
        if self.times.len() >= self.max {
            return false;
        }
        self.times.push(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on() -> Protection {
        Protection {
            safe_search: true,
            allow_youtube: false,
            family_dns: true,
            disable_browser_doh: true,
            block_incognito: true,
            close_tab: false,
            phone_pause_only: false,
        }
    }

    fn ips(t: Target) -> Vec<IpAddr> {
        t.fallback()
    }

    #[test]
    fn fallbacks_parse_and_are_usable() {
        for t in Target::ALL {
            let f = t.fallback();
            assert!(!f.is_empty(), "{t:?}");
            assert!(f.iter().all(usable_ip), "{t:?}");
        }
    }

    #[test]
    fn rejects_filtered_answers() {
        for a in [
            "0.0.0.0",
            "127.0.0.1",
            "192.168.1.1",
            "10.0.0.1",
            "100.64.0.1",
            "::",
            "::1",
            "fe80::1",
            "fd00::1",
            "::ffff:1.2.3.4",
        ] {
            assert!(!usable_ip(&a.parse().unwrap()), "{a}");
        }
        assert!(usable_ip(&"216.239.38.120".parse().unwrap()));
    }

    #[test]
    fn per_family_keeps_known_v6_without_an_answer() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let known = Target::Bing.fallback();
        let mut got = vec![ip("150.171.27.99"), ip("0.0.0.0")];
        let out = per_family(&mut got, &known);
        assert!(out.contains(&ip("150.171.27.99")));
        assert!(
            !out.contains(&ip("150.171.27.16")),
            "fresh v4 replaces known v4"
        );
        assert!(out.contains(&ip("2620:1ec:33::16")), "known v6 kept");
        assert!(!out.contains(&ip("0.0.0.0")));
        assert_eq!(per_family(&mut Vec::new(), &known), {
            let mut k = known.clone();
            k.sort();
            k
        });
    }

    #[test]
    fn entries_cover_search_engines() {
        let e = hosts_entries(&on(), Strictness::Standard);
        let names = managed_names(&e);
        for n in [
            "google.com",
            "www.google.com",
            "www.google.co.uk",
            "www.bing.com",
            "duckduckgo.com",
            "www.youtube.com",
        ] {
            assert!(names.contains(n), "{n}");
        }
        assert!(e.contains(&("www.youtube.com".into(), Target::YouTubeModerate)));
        let strict = hosts_entries(&on(), Strictness::Strict);
        assert!(strict.contains(&("www.youtube.com".into(), Target::YouTubeStrict)));
        assert!(names.len() > 370, "{}", names.len());
        assert!(hosts_entries(&Protection::default(), Strictness::Standard).len() > 1);
        let off = Protection {
            safe_search: false,
            ..on()
        };
        assert!(hosts_entries(&off, Strictness::Strict).is_empty());
    }

    #[test]
    fn block_has_v4_and_v6_lines() {
        let e = hosts_entries(&on(), Strictness::Standard);
        let b = render_block(&e, ips, "\r\n").unwrap();
        assert!(b.starts_with(HOSTS_BEGIN));
        assert!(b.ends_with(HOSTS_END));
        assert!(b.contains("\r\n216.239.38.120 www.google.com\r\n"));
        assert!(b.contains("\r\n2001:4860:4802:32::78 www.google.com\r\n"));
        assert!(b.contains("216.239.38.119 www.youtube.com"));
        assert!(b.contains("150.171.27.16 www.bing.com"));
        assert!(render_block(&[], ips, "\n").is_none());
    }

    const STOCK: &str = "# Copyright (c) 1993-2009 Microsoft Corp.\r\n#\r\n# localhost name resolution is handled within DNS itself.\r\n#\t127.0.0.1       localhost\r\n";

    #[test]
    fn merge_adds_then_removes_cleanly() {
        let e = hosts_entries(&on(), Strictness::Standard);
        let m = managed_names(&e);
        let b = render_block(&e, ips, "\r\n").unwrap();
        let with = merge_hosts(STOCK, Some(&b), &m);
        assert!(with.starts_with(HOSTS_BEGIN));
        assert!(with.ends_with(STOCK), "user lines kept below");
        // Idempotent.
        assert_eq!(merge_hosts(&with, Some(&b), &m), with);
        // Off: back to the original, byte for byte.
        assert_eq!(merge_hosts(&with, None, &all_managed_names()), STOCK);
        // Nothing to remove: unchanged.
        assert_eq!(merge_hosts(STOCK, None, &all_managed_names()), STOCK);
    }

    #[test]
    fn merge_disables_clashing_lines_and_restores_them() {
        let e = hosts_entries(&on(), Strictness::Standard);
        let m = managed_names(&e);
        let b = render_block(&e, ips, "\n").unwrap();
        let mine = "127.0.0.1 localhost\n142.250.1.1 www.google.com  # mine\n10.0.0.5 nas.local\n";
        let with = merge_hosts(mine, Some(&b), &m);
        assert!(with.contains(&format!(
            "{HOSTS_DISABLED}142.250.1.1 www.google.com  # mine\n"
        )));
        assert!(with.contains("\n127.0.0.1 localhost\n"));
        assert!(with.contains("\n10.0.0.5 nas.local\n"));
        assert!(!with.contains("\r\n"), "keeps LF files LF");
        assert_eq!(merge_hosts(&with, Some(&b), &m), with);
        assert_eq!(merge_hosts(&with, None, &all_managed_names()), mine);
    }

    #[test]
    fn merge_replaces_a_tampered_block() {
        let e = hosts_entries(&on(), Strictness::Standard);
        let m = managed_names(&e);
        let b = render_block(&e, ips, "\r\n").unwrap();
        let with = merge_hosts(STOCK, Some(&b), &m);
        // Someone deletes half the block (and its end marker).
        let cut = &with[..with.len() / 3];
        let cut = &cut[..cut.rfind('\n').unwrap() + 1];
        assert_eq!(merge_hosts(cut, Some(&b), &m), format!("{b}\r\n"));
        // ... and its end marker, with the user's lines still below.
        let no_end = with.replace(&format!("{HOSTS_END}\r\n"), "");
        assert_eq!(merge_hosts(&no_end, Some(&b), &m), with);
        // Someone edits a line inside the block.
        let edited = with.replacen(
            "216.239.38.120 www.google.com",
            "142.250.1.1 www.google.com",
            1,
        );
        assert_eq!(merge_hosts(&edited, Some(&b), &m), with);
    }

    #[test]
    fn allow_youtube_frees_only_youtube() {
        let yt = Protection {
            allow_youtube: true,
            ..on()
        };
        for s in [Strictness::Relaxed, Strictness::Standard, Strictness::Strict] {
            let (before, after) = (hosts_entries(&on(), s), hosts_entries(&yt, s));
            assert!(!after.iter().any(|(n, _)| n.contains("youtube")));
            let rest: Vec<_> = before
                .into_iter()
                .filter(|(n, _)| !n.contains("youtube"))
                .collect();
            assert_eq!(after, rest, "every other name stays forced");
            let p = policies(&yt, s);
            assert!(!p.iter().any(|x| x.name == "ForceYouTubeRestrict"));
            assert!(p.iter().any(|x| x.name == "ForceGoogleSafeSearch"));
            assert!(p.iter().any(|x| x.name == "ForceBingSafeSearch"));
        }
        // Still ours to remove from the registry, and to clean from hosts.
        assert!(managed_policies().contains_key(&(CHROME, "ForceYouTubeRestrict")));
        assert!(all_managed_names().contains("www.youtube.com"));
        // Switching takes our YouTube lines out and leaves the rest.
        let merge = |old: &str, p: &Protection| {
            let e = hosts_entries(p, Strictness::Standard);
            merge_hosts(old, render_block(&e, ips, "\r\n").as_deref(), &managed_names(&e))
        };
        let held = merge("", &on());
        let freed = merge(&held, &yt);
        assert!(held.contains("www.youtube.com") && !freed.contains("youtube"));
        assert!(freed.contains("www.google.com"));
    }

    #[test]
    fn policies_follow_toggles() {
        let none = Protection {
            safe_search: false,
            allow_youtube: false,
            family_dns: false,
            disable_browser_doh: false,
            block_incognito: false,
            close_tab: true,
            phone_pause_only: false,
        };
        assert!(policies(&none, Strictness::Strict).is_empty());
        let p = policies(&on(), Strictness::Strict);
        let has = |k: &str, n: &str, v: RegValue| {
            p.iter().any(|x| x.key == k && x.name == n && x.value == v)
        };
        assert!(has(CHROME, "DnsOverHttpsMode", RegValue::Sz("off".into())));
        assert!(has(EDGE, "InPrivateModeAvailability", RegValue::Dword(1)));
        assert!(has(FIREFOX_DOH, "Enabled", RegValue::Dword(0)));
        assert!(has(CHROME, "ForceYouTubeRestrict", RegValue::Dword(2)));
        let std = policies(&on(), Strictness::Standard);
        assert!(
            std.iter()
                .any(|x| x.name == "ForceYouTubeRestrict" && x.value == RegValue::Dword(1))
        );
        // Default config: DoH off + SafeSearch, private windows allowed.
        let d = policies(&Protection::default(), Strictness::Standard);
        assert!(d.iter().any(|x| x.name == "DnsOverHttpsMode"));
        assert!(!d.iter().any(|x| x.name == "IncognitoModeAvailability"));
        let m = managed_policies();
        assert_eq!(m[&(CHROME, "ForceYouTubeRestrict")].len(), 2);
        for x in &p {
            assert!(m[&(x.key, x.name)].contains(&x.value));
        }
    }

    #[test]
    fn dns_backup_keeps_the_first_value() {
        assert!(same_servers("1.0.0.3, 1.1.1.3", FAMILY_DNS_V4));
        assert!(!same_servers("8.8.8.8", FAMILY_DNS_V4));
        let mut b = DnsBackup::default();
        assert!(b.remember("{a}", "8.8.8.8,8.8.4.4", ""));
        assert!(!b.remember("{a}", FAMILY_DNS_V4, FAMILY_DNS_V6));
        assert_eq!(b.adapters["{a}"].v4, "8.8.8.8,8.8.4.4");
        // Already ours (crash before the backup was written): automatic.
        b.remember("{b}", FAMILY_DNS_V4, FAMILY_DNS_V6);
        assert_eq!(b.adapters["{b}"], PrevDns::default());
    }

    #[test]
    fn restore_limit_rests_then_recovers() {
        let mut l = RestoreLimit::new(2, Duration::from_secs(60));
        let t = Instant::now();
        assert!(l.allow(t));
        assert!(l.allow(t + Duration::from_secs(1)));
        assert!(!l.allow(t + Duration::from_secs(2)));
        assert!(l.allow(t + Duration::from_secs(62)));
    }
}
