//! S16d: the dev set, frames saved on this PC by dev mode when the user
//! pressed "This is wrong" (`%ProgramData%\blockit\dev`, sealed with
//! machine-scope DPAPI, admin-only). Every frame is a **false block**, so
//! they are extra negatives: an FPR set of real screens from this PC.
//!
//! Frames are decrypted here, in memory, and never written out. The report
//! names only the app, the signal and the saved time.

use crate::sweep::{self, Count, Trial};
use crate::{data::Label, screen::Placement};
use blockit_core::config::Strictness;
use blockit_core::dev::{DevMeta, DevStore, decode_plain, open_file};
use blockit_core::platform::SecretStore;
use blockit_core::platform::{ImageView, PixelFormat};
use blockit_detect::image::{Pipeline, Thresholds};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub struct DevTrial {
    /// Saved file name (time + counter; no content).
    pub file: String,
    pub meta: DevMeta,
    pub trial: Trial,
}

/// Where the service keeps dev frames.
pub fn default_dir() -> PathBuf {
    std::env::var_os("ProgramData")
        .map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from)
        .join("blockit")
        .join("dev")
}

/// Decrypt and scan every dev frame (full frame, like a still screen; the
/// crops the scan had no room for are scanned too).
pub fn load(
    dir: &Path,
    seal: &dyn SecretStore,
    p: &mut Pipeline,
    rec_t: &Thresholds,
) -> Vec<DevTrial> {
    let store = DevStore::new(dir.to_path_buf());
    let mut out = Vec::new();
    let mut bad = 0;
    let mut numbers = 0;
    for (path, _) in store.list() {
        let file = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let plain = std::fs::read(&path)
            .map_err(|e| e.to_string())
            .and_then(|b| open_file(&b, seal).map_err(|e| e.to_string()))
            .and_then(|p| decode_plain(&p).map_err(|e| e.to_string()));
        let (meta, bgr) = match plain {
            Ok(x) => x,
            Err(e) => {
                bad += 1;
                eprintln!("dev frame {file}: {e}");
                continue;
            }
        };
        // Strong blocks are saved without pixels (S16d safety rule).
        if !meta.has_pixels() {
            numbers += 1;
            continue;
        }
        let bgra = to_bgra(&bgr);
        let view = ImageView {
            width: meta.width,
            height: meta.height,
            stride: meta.width * 4,
            format: PixelFormat::Bgra8,
            data: &bgra,
        };
        let mut rec = Vec::new();
        match p.scan(&view, &[], rec_t) {
            Ok(r) => {
                rec.extend(crate::record(&r));
                while let Ok(Some(more)) = p.scan_pending(rec_t) {
                    rec.extend(crate::record(&more));
                }
            }
            Err(e) => eprintln!("scan dev frame {file}: {e}"),
        }
        let trial = Trial {
            item: usize::MAX,
            label: Label::Normal,
            category: format!("dev/{}", meta.app),
            placement: Placement::Full,
            scans: vec![rec],
        };
        out.push(DevTrial { file, meta, trial });
    }
    if numbers > 0 {
        eprintln!("{numbers} dev records are numbers only (strong blocks keep no pixels); not scanned");
    }
    if bad > 0 {
        eprintln!(
            "{bad} dev frames unreadable (run from an administrator terminal on the PC that saved them)"
        );
    }
    out
}

fn to_bgra(bgr: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(bgr.len() / 3 * 4);
    for px in bgr.as_chunks::<3>().0 {
        v.extend_from_slice(px);
        v.push(255);
    }
    v
}

/// The thresholds the agent used for that frame's screen.
fn thresholds(m: &DevMeta, at: Option<Strictness>) -> Thresholds {
    Thresholds::for_screen(at.unwrap_or(m.strictness))
}

#[derive(Debug, Default, serde::Serialize)]
pub struct DevReport {
    pub frames: Count,
    pub by_app: BTreeMap<String, Count>,
    /// By the signal that blocked when it was saved.
    pub by_source: BTreeMap<String, Count>,
    /// Files the pixel check still blocks (local only).
    pub blocked: BTreeSet<String>,
}

/// Which dev frames pixels would still block. `at`: one strictness for all,
/// or `None` for the strictness each frame was saved at.
pub fn evaluate(dev: &[DevTrial], at: Option<Strictness>) -> DevReport {
    let mut r = DevReport::default();
    for d in dev {
        let b = sweep::blocked_at(&d.trial, &thresholds(&d.meta, at)).is_some();
        let add = |c: &mut Count| {
            c.n += 1;
            c.blocked += b as u32;
        };
        add(&mut r.frames);
        add(r.by_app.entry(d.meta.app.clone()).or_default());
        add(r
            .by_source
            .entry(format!("{:?}", d.meta.source))
            .or_default());
        if b {
            r.blocked.insert(d.file.clone());
        }
    }
    r
}

pub fn print(r: &DevReport) {
    println!(
        "dev set: {} false-block frames, pixels still block {} ({})",
        r.frames.n,
        r.frames.blocked,
        crate::pct(r.frames.rate())
    );
    println!("  by app:");
    for (app, c) in &r.by_app {
        println!(
            "      {app:<28} {} of {} blocked",
            crate::pct(c.rate()),
            c.n
        );
    }
    println!("  by signal that blocked then:");
    for (s, c) in &r.by_source {
        println!(
            "      {s:<28} {} of {} blocked by pixels now",
            crate::pct(c.rate()),
            c.n
        );
    }
    println!(
        "  (frames blocked by text, a title or a site can't be fixed by pixel changes; they're listed so you can see them)"
    );
}

/// Gate: nothing that was let through before is blocked now. Frames saved
/// after the baseline are judged against "not blocked". Returns the files
/// that newly block.
pub fn regressions(r: &DevReport, baseline: Option<&BTreeSet<String>>) -> Vec<String> {
    match baseline {
        Some(b) => r.blocked.difference(b).cloned().collect(),
        None => Vec::new(),
    }
}

pub fn read_baseline(path: &Path) -> Option<BTreeSet<String>> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

pub fn write_baseline(path: &Path, r: &DevReport) -> std::io::Result<()> {
    std::fs::write(
        path,
        serde_json::to_string_pretty(&r.blocked).unwrap_or_default(),
    )
}

/// Dev frames decrypted with the machine key (Windows only).
#[cfg(windows)]
pub fn seal() -> Option<Box<dyn SecretStore>> {
    Some(Box::new(blockit_core::dpapi::DpapiMachine))
}

#[cfg(not(windows))]
pub fn seal() -> Option<Box<dyn SecretStore>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sweep::CropRec;
    use blockit_core::event::{Category, Source};

    fn dt(file: &str, app: &str, explicit: f32) -> DevTrial {
        DevTrial {
            file: file.into(),
            meta: DevMeta {
                at_ms: 0,
                app: app.into(),
                source: Source::Detector,
                category: Category::ExplicitImage,
                score: Some(0.9),
                strictness: Strictness::Standard,
                width: 4,
                height: 4,
                window: None,
                crops: Vec::new(),
            },
            trial: Trial {
                item: usize::MAX,
                label: Label::Normal,
                category: format!("dev/{app}"),
                placement: Placement::Full,
                scans: vec![vec![CropRec {
                    explicit,
                    sexy: 0.0,
                    det: Some([1.0; 3]),
                    check: Some(1.0),
                }]],
            },
        }
    }

    #[test]
    fn report_and_gate() {
        let dev = [
            dt("a", "chrome.exe", 0.999),
            dt("b", "chrome.exe", 0.0),
            dt("c", "game.exe", 0.0),
        ];
        let r = evaluate(&dev, Some(Strictness::Standard));
        assert_eq!((r.frames.n, r.frames.blocked), (3, 1));
        assert_eq!(r.by_app["chrome.exe"].n, 2);
        assert!(r.blocked.contains("a"));
        // No baseline: nothing to compare. Same set: fine. A new one: caught.
        assert!(regressions(&r, None).is_empty());
        let same: BTreeSet<String> = ["a".to_string()].into();
        assert!(regressions(&r, Some(&same)).is_empty());
        let empty = BTreeSet::new();
        assert_eq!(regressions(&r, Some(&empty)), vec!["a".to_string()]);
    }
}

/// Writes dev frames from ordinary normal screens, for trying the dev path
/// end to end without dev mode: `BLOCKIT_DEV_FIXTURE=<out dir>
/// BLOCKIT_DEV_FROM=<dir of normal screenshots> cargo test -p blockit-eval
/// fixture -- --ignored`.
#[cfg(all(test, windows))]
mod fixture {
    use super::*;

    #[test]
    #[ignore]
    fn fixture() {
        let out = PathBuf::from(std::env::var("BLOCKIT_DEV_FIXTURE").expect("BLOCKIT_DEV_FIXTURE"));
        let from = PathBuf::from(std::env::var("BLOCKIT_DEV_FROM").expect("BLOCKIT_DEV_FROM"));
        let store = DevStore::new(out);
        let mut n = 0;
        for e in std::fs::read_dir(from).unwrap().flatten().take(5) {
            let Ok(img) = image::open(e.path()) else {
                continue;
            };
            let rgb = image::imageops::resize(
                &img.to_rgb8(),
                1920,
                1080,
                image::imageops::FilterType::Triangle,
            );
            let (buf, w, h) = crate::screen::to_thumb(&rgb);
            let meta = DevMeta {
                at_ms: 1_700_000_000_000 + n,
                app: if n % 2 == 0 { "chrome.exe" } else { "game.exe" }.into(),
                source: blockit_core::event::Source::Classifier,
                category: blockit_core::event::Category::ExplicitImage,
                score: Some(0.8),
                strictness: Strictness::Standard,
                width: w,
                height: h,
                window: Some([0, 0, w as i32, h as i32]),
                crops: Vec::new(),
            };
            let plain = blockit_core::dev::encode_plain(&meta, &buf, w as usize * 4).unwrap();
            store
                .save(&plain, meta.at_ms, &blockit_core::dpapi::DpapiMachine)
                .unwrap();
            n += 1;
        }
        assert!(n > 0);
    }
}
