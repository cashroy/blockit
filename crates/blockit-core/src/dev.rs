//! S16d developer mode: frames the user marked "This is wrong", kept on
//! this PC for `tools/eval` (an extra false-positive set), and the numbers-
//! only "Help improve block it." samples.
//!
//! A dev frame is the agent's own half-scale thumbnail of the monitor (the
//! pixels the scan saw) plus [`DevMeta`]. Plain form:
//! `BDV1` · u32 LE meta length · meta JSON · deflate(BGR rows). On disk it is
//! sealed by a [`SecretStore`] (DPAPI machine scope on Windows) behind
//! [`FILE_MAGIC`], in an admin-only folder capped at [`DEV_CAP_BYTES`].
//! Nothing here ever leaves the device.

use crate::config::Strictness;
use crate::event::{Category, Source};
use crate::platform::SecretStore;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

/// Dev folder cap; the oldest frames go first.
pub const DEV_CAP_BYTES: u64 = 500 * 1024 * 1024;
/// Raw bytes per [`crate::ipc::AgentToService::DevFrame`] chunk (base64
/// makes it 4/3 bigger; stays well under the 1 MiB frame limit).
pub const DEV_CHUNK: usize = 512 * 1024;
/// Largest plain frame the service assembles (a 4K monitor's half-scale
/// BGR is ~6 MB before deflate).
pub const DEV_MAX_FRAME: usize = 12 * 1024 * 1024;
/// Plain-frame magic.
pub const PLAIN_MAGIC: &[u8; 4] = b"BDV1";
/// File magic: what follows is the sealed plain frame.
pub const FILE_MAGIC: &[u8; 4] = b"BDS1";
pub const FILE_EXT: &str = "bdev";

/// Scores of one scanned crop (thumbnail px).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DevCrop {
    pub rect: [i32; 4],
    /// Classifier: drawings, hentai, neutral, porn, sexy.
    pub classes: [f32; 5],
    pub det: Option<[f32; 3]>,
    pub check: Option<f32>,
    /// 0 clean, 1 weak, 2 positive.
    pub verdict: u8,
}

/// What was known when the user pressed "This is wrong".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DevMeta {
    pub at_ms: i64,
    pub app: String,
    /// The signal that blocked.
    pub source: Source,
    pub category: Category,
    /// That signal's score (`None` for a blocklisted domain).
    pub score: Option<f32>,
    pub strictness: Strictness,
    pub width: u32,
    pub height: u32,
    /// The blocked window, in thumbnail px of this frame.
    pub window: Option<[i32; 4]>,
    /// A fresh scan of the saved frame (pixel signals only).
    #[serde(default)]
    pub crops: Vec<DevCrop>,
}

/// Checker score at or above which a block counts as strong (S16d safety
/// rule): the second classifier is all but sure.
pub const DEV_STRONG_CHECK: f32 = 0.9;

/// The levels a block is judged against (the thresholds the agent used).
#[derive(Debug, Clone, Copy)]
pub struct StrongLevels {
    /// Classifier explicit score that blocks without the detector.
    pub sure: f32,
    /// Detector score that confirms a flag.
    pub detector: f32,
    /// Detector tier (index into [`DevCrop::det`]).
    pub tier: usize,
}

/// S16d safety rule: "This is wrong" can be pressed on a real block, so a
/// frame keeps its pixels only for a **borderline** image block. Numbers
/// only for: a strong image block (a detector-confirmed hit, a classifier
/// score at "sure", or a checker score at [`DEV_STRONG_CHECK`] or above, in
/// the hit or in any crop of the fresh scan) and every block that wasn't
/// an image check (title, text, site, app: pixel tuning can't fix those).
pub fn is_strong(meta: &DevMeta, l: &StrongLevels) -> bool {
    let hit = match (meta.source, meta.score) {
        (_, None) => true,
        (_, Some(s)) if !s.is_finite() => true,
        (Source::Detector, _) => true,
        (Source::Classifier, Some(s)) => s >= l.sure,
        _ => true,
    };
    hit || meta.crops.iter().any(|c| {
        c.classes[1] + c.classes[3] >= l.sure
            || c.det.is_some_and(|d| d.get(l.tier).is_some_and(|&x| x >= l.detector))
            || c.check.is_some_and(|x| x >= DEV_STRONG_CHECK)
    })
}

/// Numbers only: no pixels, no window box.
pub fn numbers_only(mut meta: DevMeta) -> DevMeta {
    meta.width = 0;
    meta.height = 0;
    meta.window = None;
    meta
}

impl DevMeta {
    /// Saved without pixels ([`is_strong`]).
    pub fn has_pixels(&self) -> bool {
        self.width > 0 && self.height > 0
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DevError {
    #[error("not a block it. dev frame")]
    Format,
    #[error("frame too large")]
    TooLarge,
    #[error("meta: {0}")]
    Json(#[from] serde_json::Error),
    #[error("seal: {0}")]
    Seal(String),
    #[error("I/O: {0}")]
    Io(#[from] io::Error),
}

/// BGRA rows → plain frame (alpha dropped, rows deflated).
pub fn encode_plain(meta: &DevMeta, bgra: &[u8], stride: usize) -> Result<Vec<u8>, DevError> {
    let (w, h) = (meta.width as usize, meta.height as usize);
    if stride < w * 4 || bgra.len() < stride * h.saturating_sub(1) + w * 4 {
        return Err(DevError::Format);
    }
    let mut bgr = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for px in bgra[y * stride..y * stride + w * 4].as_chunks::<4>().0 {
            bgr.extend_from_slice(&px[..3]);
        }
    }
    let meta_json = serde_json::to_vec(meta)?;
    let packed = miniz_oxide::deflate::compress_to_vec(&bgr, 3);
    let mut out = Vec::with_capacity(8 + meta_json.len() + packed.len());
    out.extend_from_slice(PLAIN_MAGIC);
    out.extend_from_slice(&(meta_json.len() as u32).to_le_bytes());
    out.extend_from_slice(&meta_json);
    out.extend_from_slice(&packed);
    if out.len() > DEV_MAX_FRAME {
        return Err(DevError::TooLarge);
    }
    Ok(out)
}

/// Meta only (no inflate): what the service checks before saving.
pub fn peek_meta(plain: &[u8]) -> Result<DevMeta, DevError> {
    if plain.len() < 8 || &plain[..4] != PLAIN_MAGIC {
        return Err(DevError::Format);
    }
    let n = u32::from_le_bytes(plain[4..8].try_into().map_err(|_| DevError::Format)?) as usize;
    let meta = plain.get(8..8 + n).ok_or(DevError::Format)?;
    Ok(serde_json::from_slice(meta)?)
}

/// Plain frame → meta + BGR rows (`width * 3` bytes each).
pub fn decode_plain(plain: &[u8]) -> Result<(DevMeta, Vec<u8>), DevError> {
    let meta = peek_meta(plain)?;
    let n = u32::from_le_bytes(plain[4..8].try_into().map_err(|_| DevError::Format)?) as usize;
    if meta.width == 0 && meta.height == 0 {
        return Ok((meta, Vec::new()));
    }
    let want = meta.width as usize * meta.height as usize * 3;
    if want == 0 || want > 64 * 1024 * 1024 {
        return Err(DevError::Format);
    }
    let bgr = miniz_oxide::inflate::decompress_to_vec_with_limit(&plain[8 + n..], want)
        .map_err(|_| DevError::Format)?;
    if bgr.len() != want {
        return Err(DevError::Format);
    }
    Ok((meta, bgr))
}

/// Joins [`crate::ipc::AgentToService::DevFrame`] chunks from one agent.
#[derive(Debug, Default)]
pub struct Assembler {
    parts: HashMap<u64, (u32, Vec<u8>)>,
}

impl Assembler {
    /// Add chunk `part` of `parts`. Returns the whole frame when the last
    /// one arrives. Chunks come in order on one pipe; anything else (or an
    /// oversized frame) drops that frame.
    pub fn add(&mut self, id: u64, part: u32, parts: u32, data: &[u8]) -> Option<Vec<u8>> {
        if parts == 0 || part >= parts || parts as usize > DEV_MAX_FRAME / DEV_CHUNK + 1 {
            self.parts.remove(&id);
            return None;
        }
        if part == 0 {
            // Only one frame in flight per agent.
            self.parts.clear();
            self.parts.insert(id, (0, Vec::new()));
        }
        let (next, buf) = self.parts.get_mut(&id)?;
        if *next != part || buf.len() + data.len() > DEV_MAX_FRAME {
            self.parts.remove(&id);
            return None;
        }
        buf.extend_from_slice(data);
        *next += 1;
        if *next == parts {
            return self.parts.remove(&id).map(|(_, b)| b);
        }
        None
    }
}

/// The capped, sealed folder of dev frames.
#[derive(Debug, Clone)]
pub struct DevStore {
    pub dir: PathBuf,
    pub cap: u64,
}

/// Count and size of the saved frames.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DevUsage {
    pub frames: u32,
    pub bytes: u64,
}

impl DevStore {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            cap: DEV_CAP_BYTES,
        }
    }

    /// Seal and save one plain frame (named by its time, so names sort
    /// oldest first), then prune to the cap. Returns the file.
    pub fn save(
        &self,
        plain: &[u8],
        at_ms: i64,
        seal: &dyn SecretStore,
    ) -> Result<PathBuf, DevError> {
        peek_meta(plain)?;
        std::fs::create_dir_all(&self.dir)?;
        let sealed = seal
            .seal(plain)
            .map_err(|e| DevError::Seal(e.to_string()))?;
        let mut bytes = Vec::with_capacity(4 + sealed.len());
        bytes.extend_from_slice(FILE_MAGIC);
        bytes.extend_from_slice(&sealed);
        // Unique, not secret: nanoseconds plus a counter.
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = self.dir.join(format!(
            "{:013}-{nanos:09}{n:04}.{FILE_EXT}",
            at_ms.max(0),
        ));
        std::fs::write(&path, bytes)?;
        self.prune();
        Ok(path)
    }

    /// Frame files, oldest first, with sizes.
    pub fn list(&self) -> Vec<(PathBuf, u64)> {
        let Ok(rd) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut v: Vec<(PathBuf, u64)> = rd
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == FILE_EXT))
            .filter_map(|e| Some((e.path(), e.metadata().ok()?.len())))
            .collect();
        v.sort();
        v
    }

    pub fn usage(&self) -> DevUsage {
        let l = self.list();
        DevUsage {
            frames: l.len() as u32,
            bytes: l.iter().map(|(_, n)| n).sum(),
        }
    }

    /// Delete the oldest frames until the folder fits the cap.
    pub fn prune(&self) {
        let files = self.list();
        for p in prune_plan(&files, self.cap) {
            let _ = std::fs::remove_file(p);
        }
    }

    /// Delete one frame by its file name (nothing else: no paths).
    pub fn delete(&self, name: &str) -> bool {
        let ok = name.len() <= 64
            && name.strip_suffix(&format!(".{FILE_EXT}")).is_some_and(|stem| {
                !stem.is_empty() && stem.bytes().all(|b| b.is_ascii_digit() || b == b'-')
            });
        ok && std::fs::remove_file(self.dir.join(name)).is_ok()
    }

    /// Delete every frame. Returns how many were removed.
    pub fn clear(&self) -> u32 {
        let mut n = 0;
        for (p, _) in self.list() {
            if std::fs::remove_file(p).is_ok() {
                n += 1;
            }
        }
        n
    }
}

/// Which files (oldest first) to delete so the rest fit `cap`.
pub fn prune_plan(files: &[(PathBuf, u64)], cap: u64) -> Vec<&Path> {
    let mut total: u64 = files.iter().map(|(_, n)| n).sum();
    let mut out = Vec::new();
    for (p, n) in files {
        if total <= cap {
            break;
        }
        total -= n;
        out.push(p.as_path());
    }
    out
}

/// Read one saved file back to its plain frame (eval, in an admin terminal).
pub fn open_file(bytes: &[u8], seal: &dyn SecretStore) -> Result<Vec<u8>, DevError> {
    if bytes.len() < 4 || &bytes[..4] != FILE_MAGIC {
        return Err(DevError::Format);
    }
    seal.unseal(&bytes[4..])
        .map_err(|e| DevError::Seal(e.to_string()))
}

/// A score fit for JSON (domain hits carry infinity).
pub fn finite(x: f32) -> Option<f32> {
    x.is_finite().then_some(x)
}

/// S16d "Help improve block it.": one sample. Numbers only: never a
/// screenshot, a title, a URL or screen text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImproveSample {
    pub at_ms: i64,
    /// Process name, e.g. `chrome.exe`.
    pub app: String,
    pub source: Source,
    pub category: Category,
    pub score: Option<f32>,
    pub strictness: Strictness,
    /// The user pressed "This is wrong" (otherwise: a block).
    pub wrong: bool,
}

impl ImproveSample {
    /// Clamp what goes to the server (app names are short; scores finite).
    pub fn cleaned(mut self) -> Self {
        self.app = self
            .app
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || "._- ".contains(*c))
            .take(64)
            .collect::<String>()
            .to_ascii_lowercase();
        self.score = self.score.and_then(finite).map(|s| (s * 1000.0).round() / 1000.0);
        self
    }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { B64[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { B64[n as usize & 63] as char } else { '=' });
    }
    out
}

pub fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim_end_matches('=');
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for b in s.bytes() {
        let v = B64.iter().position(|&a| a == b)? as u32;
        acc = acc << 6 | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::PlatformResult;

    fn meta(w: u32, h: u32) -> DevMeta {
        DevMeta {
            at_ms: 1_700_000_000_000,
            app: "chrome.exe".into(),
            source: Source::Classifier,
            category: Category::ExplicitImage,
            score: Some(0.91),
            strictness: Strictness::Standard,
            width: w,
            height: h,
            window: Some([0, 0, w as i32, h as i32]),
            crops: vec![DevCrop {
                rect: [0, 0, 4, 2],
                classes: [0.0, 0.1, 0.2, 0.6, 0.1],
                det: Some([0.1, 0.2, 0.3]),
                check: None,
                verdict: 2,
            }],
        }
    }

    #[test]
    fn strong_blocks_keep_numbers_only() {
        let l = StrongLevels { sure: 0.95, detector: 0.5, tier: 1 };
        // Borderline: classifier 0.91 < sure, det 0.2 < 0.5, no checker.
        let m = meta(4, 2);
        assert!(!is_strong(&m, &l));
        let with = |f: &dyn Fn(&mut DevMeta)| {
            let mut m = meta(4, 2);
            f(&mut m);
            is_strong(&m, &l)
        };
        assert!(with(&|m| m.source = Source::Detector));
        assert!(with(&|m| m.score = Some(0.97)));
        assert!(with(&|m| m.score = None));
        assert!(with(&|m| m.score = Some(f32::INFINITY)));
        assert!(with(&|m| m.crops[0].det = Some([0.0, 0.6, 0.0])));
        assert!(with(&|m| m.crops[0].check = Some(0.92)));
        assert!(with(&|m| m.crops[0].classes = [0.0, 0.5, 0.0, 0.5, 0.0]));
        // Not an image check: numbers only.
        assert!(with(&|m| {
            m.source = Source::Ocr;
            m.score = Some(3.0);
        }));
        // Numbers only round-trips with no pixels.
        let n = numbers_only(meta(4, 2));
        assert!(!n.has_pixels() && n.window.is_none());
        let p = encode_plain(&n, &[], 0).unwrap();
        let (back, px) = decode_plain(&p).unwrap();
        assert_eq!((back, px.len()), (n, 0));
    }

    /// XOR "seal" so the tests run anywhere.
    struct Xor;
    impl SecretStore for Xor {
        fn seal(&self, p: &[u8]) -> PlatformResult<Vec<u8>> {
            Ok(p.iter().map(|b| b ^ 0x5a).collect())
        }
        fn unseal(&self, s: &[u8]) -> PlatformResult<Vec<u8>> {
            Ok(s.iter().map(|b| b ^ 0x5a).collect())
        }
    }

    #[test]
    fn plain_round_trip_drops_alpha_and_padding() {
        let (w, h, stride) = (4u32, 2u32, 20usize);
        let mut bgra = vec![0u8; stride * h as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let i = y * stride + x * 4;
                bgra[i..i + 4].copy_from_slice(&[x as u8, y as u8, 7, 255]);
            }
        }
        let plain = encode_plain(&meta(w, h), &bgra, stride).unwrap();
        assert_eq!(peek_meta(&plain).unwrap(), meta(w, h));
        let (m, bgr) = decode_plain(&plain).unwrap();
        assert_eq!(m.width, 4);
        assert_eq!(bgr.len(), 4 * 2 * 3);
        assert_eq!(&bgr[3 * 5..3 * 6], &[1, 1, 7]);
        assert!(decode_plain(b"nope").is_err());
        assert!(encode_plain(&meta(w, h), &bgra[..10], stride).is_err());
    }

    #[test]
    fn assembler_in_order_only() {
        let mut a = Assembler::default();
        assert_eq!(a.add(1, 0, 3, b"ab"), None);
        assert_eq!(a.add(1, 1, 3, b"cd"), None);
        assert_eq!(a.add(1, 2, 3, b"e").as_deref(), Some(&b"abcde"[..]));
        // Out of order: dropped.
        assert_eq!(a.add(2, 0, 2, b"x"), None);
        assert_eq!(a.add(2, 2, 2, b"y"), None);
        assert_eq!(a.add(2, 1, 2, b"y"), None);
        // Single chunk.
        assert_eq!(a.add(3, 0, 1, b"z").as_deref(), Some(&b"z"[..]));
        // Bad counts.
        assert_eq!(a.add(4, 0, 0, b"z"), None);
        assert_eq!(a.add(4, 0, 1000, b"z"), None);
    }

    #[test]
    fn store_save_prune_clear() {
        let dir = std::env::temp_dir().join(format!("blockit-dev-test-{}", std::process::id()));
        let mut store = DevStore::new(dir.clone());
        let px = vec![9u8; 4 * 2 * 4];
        let plain = encode_plain(&meta(4, 2), &px, 16).unwrap();
        let first = store.save(&plain, 1000, &Xor).unwrap();
        let one = std::fs::metadata(&first).unwrap().len();
        store.cap = one * 2;
        store.save(&plain, 2000, &Xor).unwrap();
        store.save(&plain, 3000, &Xor).unwrap();
        let l = store.list();
        assert_eq!(l.len(), 2);
        assert!(!first.exists(), "oldest went first");
        let bytes = std::fs::read(&l[0].0).unwrap();
        assert!(!bytes.windows(10).any(|w| w == b"chrome.exe"));
        let back = open_file(&bytes, &Xor).unwrap();
        assert_eq!(back, plain);
        assert!(store.save(b"junk", 1, &Xor).is_err());
        assert_eq!(store.usage().frames, 2);
        // Delete one, by name only.
        let name = l[0].0.file_name().unwrap().to_str().unwrap().to_owned();
        assert!(!store.delete("../config.dat"));
        assert!(!store.delete(&format!("..\\{name}")));
        assert!(store.delete(&name));
        assert!(!store.delete(&name));
        assert_eq!(store.clear(), 1);
        assert_eq!(store.usage(), DevUsage::default());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn prune_plan_oldest_first() {
        let f = |n: &str, s| (PathBuf::from(n), s);
        let files = [f("a", 10), f("b", 10), f("c", 10)];
        assert_eq!(prune_plan(&files, 30).len(), 0);
        assert_eq!(prune_plan(&files, 25), vec![Path::new("a")]);
        assert_eq!(prune_plan(&files, 0).len(), 3);
    }

    #[test]
    fn base64_round_trip() {
        for n in 0..20 {
            let d: Vec<u8> = (0..n).map(|i| (i * 37) as u8).collect();
            assert_eq!(b64_decode(&b64_encode(&d)).unwrap(), d);
        }
        assert_eq!(b64_encode(b"hi"), "aGk=");
        assert!(b64_decode("a*b").is_none());
    }

    #[test]
    fn improve_sample_is_cleaned() {
        let s = ImproveSample {
            at_ms: 1,
            app: "Chrome.EXE\n<script>".into(),
            source: Source::BrowserUrl,
            category: Category::AdultDomain,
            score: Some(f32::INFINITY),
            strictness: Strictness::Strict,
            wrong: true,
        }
        .cleaned();
        assert_eq!(s.app, "chrome.exescript");
        assert_eq!(s.score, None);
    }
}
