//! S16d Storage page: everything block it. keeps on disk, with sizes, caps
//! and a delete per store. OS-neutral: each OS works out the paths
//! ([`ServicePaths`]) and this module only sizes and deletes files. Sizes
//! are worked out only when the page asks (no background work).
//!
//! The words for each store live in the app (same in self and parent mode).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// One kind of stored data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreId {
    /// Dev-mode frames (sealed, admin-only).
    DevFrames,
    /// The service's own log.
    ServiceLog,
    /// The block/incident history (counts only).
    Events,
    /// Streaks, daily counts and the recall tally.
    Stats,
    /// Settings, sign-in and protection data (sealed): needed. Everything
    /// in the data folder that no other row counts.
    Settings,
    /// Bible verse pack: needed.
    Packs,
    /// Detection models: needed.
    Models,
    /// The screen checker's log on this Windows account (app side).
    AgentLog,
    /// The app window's browser cache (app side).
    AppCache,
}

/// One row of the Storage page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoreItem {
    pub id: StoreId,
    pub bytes: u64,
    pub files: u32,
    /// Size cap (oldest dropped first), if the store has one.
    pub cap_bytes: Option<u64>,
    /// Age cap in days, if the store has one.
    pub cap_days: Option<u32>,
    /// block it. can't run without it: no Delete.
    pub needed: bool,
}

/// Service log cap: the live file plus one rotation.
pub const SERVICE_LOG_CAP: u64 = 2 * 512 * 1024;
/// Event log cap: the live file plus one rotation.
pub const EVENTS_CAP: u64 = 2 * 1024 * 1024;
/// Agent log cap per run (this run + the previous one kept).
pub const AGENT_LOG_MAX: u64 = 1024 * 1024;
/// Agent log cap shown: this run + the previous one.
pub const AGENT_LOG_CAP: u64 = 2 * AGENT_LOG_MAX;

/// Where the service's stores are (filled in by the OS code).
#[derive(Debug, Clone)]
pub struct ServicePaths {
    pub data: PathBuf,
    pub install: PathBuf,
}

impl ServicePaths {
    pub fn files(&self, id: StoreId) -> Vec<PathBuf> {
        let d = |n: &str| self.data.join(n);
        match id {
            StoreId::ServiceLog => vec![d("service.log"), d("service.1.log")],
            StoreId::Events => vec![d("events.jsonl"), d("events.1.jsonl")],
            StoreId::Stats => vec![d("stats.json"), d("recall.json")],
            StoreId::Packs => vec![self.install.join(crate::bible::PACK_FILE)],
            _ => Vec::new(),
        }
    }

    /// The service-side rows. `dev_cap`: the dev folder's cap.
    pub fn inventory(&self, dev_cap: u64, stats_days: u32) -> Vec<StoreItem> {
        let mut out = Vec::new();
        let (b, n) = dir_usage(&self.data.join("dev"));
        out.push(item(StoreId::DevFrames, (b, n), Some(dev_cap), None, false));
        for (id, cap, days, needed) in [
            (StoreId::ServiceLog, Some(SERVICE_LOG_CAP), None, false),
            (StoreId::Events, Some(EVENTS_CAP), None, false),
            (StoreId::Stats, None, Some(stats_days), false),
            (StoreId::Packs, None, None, true),
        ] {
            out.push(item(id, files_usage(&self.files(id)), cap, days, needed));
        }
        // The rest of the data folder (settings, sign-in, DNS backup).
        let all = dir_usage(&self.data);
        let counted = out.iter().filter(|i| i.id != StoreId::Packs).fold((0, 0), |a, i| (a.0 + i.bytes, a.1 + i.files));
        let rest = (all.0.saturating_sub(counted.0), all.1.saturating_sub(counted.1));
        out.push(item(StoreId::Settings, rest, None, None, true));
        out.push(item(
            StoreId::Models,
            dir_usage(&self.install.join("models")),
            None,
            None,
            true,
        ));
        out
    }
}

fn item(id: StoreId, (bytes, files): (u64, u32), cap_bytes: Option<u64>, cap_days: Option<u32>, needed: bool) -> StoreItem {
    StoreItem {
        id,
        bytes,
        files,
        cap_bytes,
        cap_days,
        needed,
    }
}

/// Total size and file count of these files (missing ones count as 0).
pub fn files_usage(paths: &[PathBuf]) -> (u64, u32) {
    paths
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok().filter(|m| m.is_file()))
        .fold((0, 0), |(b, n), m| (b + m.len(), n + 1))
}

/// Total size and file count under `dir` (links aren't followed).
pub fn dir_usage(dir: &Path) -> (u64, u32) {
    let mut total = (0u64, 0u32);
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                stack.push(e.path());
            } else if let Ok(m) = e.metadata() {
                total.0 += m.len();
                total.1 += 1;
            }
        }
    }
    total
}

/// Delete these files; a file another process holds open is emptied
/// instead. Returns how many were removed or emptied.
pub fn delete_files(paths: &[PathBuf]) -> u32 {
    let mut n = 0;
    for p in paths {
        if !p.is_file() {
            continue;
        }
        if std::fs::remove_file(p).is_ok()
            || std::fs::OpenOptions::new()
                .write(true)
                .open(p)
                .and_then(|f| f.set_len(0))
                .is_ok()
        {
            n += 1;
        }
    }
    n
}

/// Keep the event-log lines not yet sent online (`at_ms` after `cursor`;
/// `None` = not online, nothing waits) and the last line (the clean-stop
/// check reads it).
pub fn trim_events(text: &str, cursor: Option<i64>) -> String {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let at = |l: &str| {
        serde_json::from_str::<serde_json::Value>(l)
            .ok()
            .and_then(|v| v.get("at_ms").and_then(serde_json::Value::as_i64))
    };
    let mut out = String::new();
    for (i, l) in lines.iter().enumerate() {
        let unsent = cursor.is_some_and(|c| at(l).is_some_and(|t| t > c));
        if unsent || i + 1 == lines.len() {
            out.push_str(l);
            out.push('\n');
        }
    }
    out
}

/// A small thumbnail as PNG bytes: BGR rows (`w * 3` each) scaled to at
/// most `max_w` wide (box filter).
pub fn thumb_png(bgr: &[u8], w: u32, h: u32, max_w: u32) -> Option<Vec<u8>> {
    if w == 0 || h == 0 || bgr.len() < (w * h * 3) as usize {
        return None;
    }
    let tw = w.min(max_w).max(1);
    let th = ((u64::from(h) * u64::from(tw)) / u64::from(w)).max(1) as u32;
    let mut rgb = Vec::with_capacity((tw * th * 3) as usize);
    for ty in 0..th {
        let (y0, y1) = (ty * h / th, ((ty + 1) * h / th).max(ty * h / th + 1));
        for tx in 0..tw {
            let (x0, x1) = (tx * w / tw, ((tx + 1) * w / tw).max(tx * w / tw + 1));
            let mut acc = [0u32; 3];
            let mut n = 0;
            for y in y0..y1.min(h) {
                for x in x0..x1.min(w) {
                    let i = ((y * w + x) * 3) as usize;
                    acc[0] += u32::from(bgr[i + 2]);
                    acc[1] += u32::from(bgr[i + 1]);
                    acc[2] += u32::from(bgr[i]);
                    n += 1;
                }
            }
            let n = n.max(1);
            rgb.extend(acc.iter().map(|v| (v / n) as u8));
        }
    }
    Some(png_rgb(&rgb, tw, th))
}

/// Minimal 8-bit RGB PNG.
fn png_rgb(rgb: &[u8], w: u32, h: u32) -> Vec<u8> {
    let mut raw = Vec::with_capacity(rgb.len() + h as usize);
    for row in rgb.chunks_exact(w as usize * 3) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6));
    chunk(&mut out, b"IEND", &[]);
    out
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn crc32(b: &[u8]) -> u32 {
    let mut c = !0u32;
    for &x in b {
        c ^= u32::from(x);
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_the_png_spec() {
        // CRC of "IEND" with no data.
        assert_eq!(crc32(b"IEND"), 0xAE42_6082);
    }

    #[test]
    fn thumb_is_a_png_of_the_right_size() {
        let (w, h) = (40, 20);
        let bgr: Vec<u8> = (0..w * h * 3).map(|i| (i % 251) as u8).collect();
        let png = thumb_png(&bgr, w, h, 10).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[16..24], &[0, 0, 0, 10, 0, 0, 0, 5]);
        assert!(thumb_png(&bgr, w, h + 1, 10).is_none());
    }

    #[test]
    fn trim_keeps_unsent_and_last() {
        let t = "{\"at_ms\":1}\n{\"at_ms\":5}\n{\"at_ms\":9}\n{\"at_ms\":3}\n";
        assert_eq!(trim_events(t, Some(4)), "{\"at_ms\":5}\n{\"at_ms\":9}\n{\"at_ms\":3}\n");
        assert_eq!(trim_events(t, None), "{\"at_ms\":3}\n");
        assert_eq!(trim_events("", None), "");
    }

    #[test]
    fn inventory_sizes_and_deletes() {
        let root = std::env::temp_dir().join(format!("blockit-storage-{}", std::process::id()));
        let data = root.join("data");
        let install = root.join("install");
        std::fs::create_dir_all(data.join("dev")).unwrap();
        std::fs::create_dir_all(install.join("models")).unwrap();
        std::fs::write(data.join("dev/a.bdev"), [0; 10]).unwrap();
        std::fs::write(data.join("service.log"), [0; 7]).unwrap();
        std::fs::write(data.join("stats.json"), [0; 3]).unwrap();
        std::fs::write(data.join("config.dat"), [0; 20]).unwrap();
        std::fs::write(install.join("models/m.onnx"), [0; 100]).unwrap();
        let p = ServicePaths { data: data.clone(), install };
        let inv = p.inventory(500, 120);
        let get = |id| inv.iter().find(|i| i.id == id).unwrap().clone();
        assert_eq!((get(StoreId::DevFrames).bytes, get(StoreId::DevFrames).files), (10, 1));
        assert_eq!(get(StoreId::ServiceLog).bytes, 7);
        assert_eq!(get(StoreId::Stats).cap_days, Some(120));
        assert!(get(StoreId::Models).needed && get(StoreId::Models).bytes == 100);
        assert!(!get(StoreId::Events).needed && get(StoreId::Events).bytes == 0);
        assert_eq!((get(StoreId::Settings).bytes, get(StoreId::Settings).files), (20, 1));
        assert_eq!(delete_files(&p.files(StoreId::ServiceLog)), 1);
        assert_eq!(files_usage(&p.files(StoreId::ServiceLog)).0, 0);
        let _ = std::fs::remove_dir_all(root);
    }
}
