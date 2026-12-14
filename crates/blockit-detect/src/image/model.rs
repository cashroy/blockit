//! ONNX Runtime sessions for the classifier and detector, and the per-frame
//! [`Pipeline`] (tiling → classifier → detector on flagged crops → checker
//! veto on what the cascade would block).
//!
//! ONNX Runtime is loaded at run time from our own `onnxruntime.dll` (the
//! DirectML build), never the old copy Windows keeps in System32. The
//! runtime, `DirectML.dll` and the models live in one folder ([`ModelPaths`]).

use super::blocks::{BlockConfig, find as find_blocks};
use super::plan::{PlanConfig, plan_all, source_in};
use super::prep::{Fit, Layout, Placement, sample};
use super::score::{
    ClassScores, CropVerdict, DETECTOR_LABELS, Detection, Thresholds, apply_check,
    explicit_by_tier, explicit_tier, judge, parse_yolo,
};
use blockit_core::platform::{ImageView, PixelFormat, Rect};
use ort::ep;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::TensorRef;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub const CLASSIFIER_FILE: &str = "nsfw_mobilenet_v2_140_224.onnx";
pub const CLASSIFIER_INT8_FILE: &str = "nsfw_mobilenet_v2_140_224.int8.onnx";
pub const DETECTOR_FILE: &str = "nudenet_320n.onnx";
pub const DETECTOR_INT8_FILE: &str = "nudenet_320n.int8.onnx";
/// S16 second opinion (OpenNSFW2, same I/O as the classifier), optional.
pub const CHECKER_FILE: &str = "nsfw_checker.onnx";
pub const CHECKER_INT8_FILE: &str = "nsfw_checker.int8.onnx";
#[cfg(windows)]
pub const RUNTIME_FILE: &str = "onnxruntime.dll";
#[cfg(target_os = "macos")]
pub const RUNTIME_FILE: &str = "libonnxruntime.dylib";
#[cfg(not(any(windows, target_os = "macos")))]
pub const RUNTIME_FILE: &str = "libonnxruntime.so";
pub const CLASSIFIER_SIZE: u32 = 224;
pub const DETECTOR_SIZE: u32 = 320;
/// Detector boxes below this are ignored (NudeNet uses 0.2 + NMS 0.45).
pub const DETECTOR_MIN_SCORE: f32 = 0.2;
/// In record mode (eval), the detector runs on every crop scoring at least
/// this, so any flag threshold above it can be evaluated offline.
pub const RECORD_FLOOR: f32 = 0.02;

#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("model files not found (looked in: {0})")]
    NotFound(String),
    #[error("onnx runtime: {0}")]
    Runtime(String),
    #[error("bad model output: {0}")]
    Output(String),
}

impl<T> From<ort::Error<T>> for ModelError {
    fn from(e: ort::Error<T>) -> Self {
        Self::Runtime(e.to_string())
    }
}

pub type ModelResult<T> = Result<T, ModelError>;

/// Where the runtime and models are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelPaths {
    pub runtime: PathBuf,
    /// `DirectML.dll` next to the runtime (newer than the System32 one).
    pub directml: Option<PathBuf>,
    pub classifier: PathBuf,
    /// Confirm stage; optional (AGPL-3.0, may not ship: see models/MODELS.md).
    pub detector: Option<PathBuf>,
    /// Veto stage (S16); optional: without it the cascade is v1's.
    pub checker: Option<PathBuf>,
}

impl ModelPaths {
    /// First folder in `dirs` that has the runtime and a classifier. Prefers
    /// the int8 models (`tools/models/quantize.py`) when `int8` and present.
    pub fn find(dirs: &[PathBuf], int8: bool) -> ModelResult<Self> {
        for d in dirs {
            let runtime = d.join(RUNTIME_FILE);
            let fp32 = d.join(CLASSIFIER_FILE);
            let q = d.join(CLASSIFIER_INT8_FILE);
            let classifier = if int8 && q.is_file() { q } else { fp32 };
            if runtime.is_file() && classifier.is_file() {
                let some = |p: PathBuf| p.is_file().then_some(p);
                let det_q = d.join(DETECTOR_INT8_FILE);
                let chk_q = d.join(CHECKER_INT8_FILE);
                return Ok(Self {
                    runtime,
                    directml: some(d.join("DirectML.dll")),
                    classifier,
                    detector: if int8 && det_q.is_file() {
                        Some(det_q)
                    } else {
                        some(d.join(DETECTOR_FILE))
                    },
                    checker: if int8 && chk_q.is_file() {
                        Some(chk_q)
                    } else {
                        some(d.join(CHECKER_FILE))
                    },
                });
            }
        }
        Err(ModelError::NotFound(
            dirs.iter()
                .map(|d| d.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
        ))
    }

    /// Default search order: `$BLOCKIT_MODELS`, `<exe dir>/models`,
    /// `<exe dir>`, then the repo's `models/` (dev builds in `target/*/`).
    pub fn default_dirs() -> Vec<PathBuf> {
        let mut v = Vec::new();
        if let Some(d) = std::env::var_os("BLOCKIT_MODELS") {
            v.push(PathBuf::from(d));
        }
        if let Some(exe_dir) = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
        {
            v.push(exe_dir.join("models"));
            v.push(exe_dir.clone());
            // target/{debug,release}/ → repo root
            if let Some(root) = exe_dir.parent().and_then(Path::parent) {
                v.push(root.join("models"));
            }
        }
        v
    }
}

/// Which hardware runs inference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Device {
    /// DirectML (any DX12 GPU); falls back to CPU if it can't start.
    pub gpu: bool,
    /// CPU threads per session (1 keeps the background budget predictable).
    pub threads: usize,
    /// Trade some speed for RAM (no CPU memory arena).
    pub low_memory: bool,
}

impl Default for Device {
    fn default() -> Self {
        Self {
            gpu: false,
            threads: 1,
            low_memory: false,
        }
    }
}

static RUNTIME: OnceLock<Result<ort::environment::Environment, String>> = OnceLock::new();

/// Load ONNX Runtime once per process. `DirectML.dll` is only loaded when the
/// GPU is wanted. The device can't change without a restart, so the first
/// caller decides.
fn runtime(paths: &ModelPaths, gpu: bool) -> ModelResult<&'static ort::environment::Environment> {
    RUNTIME
        .get_or_init(|| {
            if gpu && let Some(dml) = &paths.directml {
                // Must be loaded before ORT looks for it by name.
                let _ = ort::util::preload_dylib(dml);
            }
            ort::init_from(&paths.runtime)
                .map_err(|e| e.to_string())?
                .with_name("blockit")
                .build()
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(|e| ModelError::Runtime(e.clone()))
}

fn session(
    paths: &ModelPaths,
    model: &Path,
    dev: Device,
    dims: &[(&str, i64)],
) -> ModelResult<(Session, bool)> {
    let env = runtime(paths, dev.gpu)?;
    let build = |gpu: bool| -> ModelResult<Session> {
        let mut b = Session::builder(env)?
            .with_optimization_level(GraphOptimizationLevel::All)?
            .with_intra_threads(dev.threads)?
            .with_inter_threads(1)?
            .with_intra_op_spinning(false)?
            .with_inter_op_spinning(false)?;
        for (name, v) in dims {
            b = b.with_dimension_override(*name, *v)?;
        }
        if dev.low_memory && !gpu {
            // No CPU arena: frees ~5 MB (int8) to ~30 MB (fp32) of retained
            // buffers for ~10-25% more time per run.
            b = b
                .with_memory_pattern(false)?
                .with_execution_providers([ep::CPU::default()
                    .with_arena_allocator(false)
                    .build()])?;
        }
        if gpu {
            // DirectML needs these two off.
            b = b
                .with_memory_pattern(false)?
                .with_parallel_execution(false)?
                .with_execution_providers([ep::DirectML::default().build().error_on_failure()])?;
        }
        Ok(b.commit_from_file(model)?)
    };
    if dev.gpu {
        match build(true) {
            Ok(s) => return Ok((s, true)),
            Err(e) => eprintln!("blockit: DirectML unavailable ({e}); using CPU"),
        }
    }
    Ok((build(false)?, false))
}

/// GantMan nsfw_model: `[1,224,224,3]` RGB 0..1 → 5-class softmax.
#[derive(Debug)]
pub struct Classifier {
    session: Session,
    buf: Vec<f32>,
    pub on_gpu: bool,
}

impl Classifier {
    pub fn load(paths: &ModelPaths, dev: Device) -> ModelResult<Self> {
        Self::load_file(paths, &paths.classifier, dev)
    }

    /// Another model with the same I/O (the S16 checker).
    pub fn load_file(paths: &ModelPaths, model: &Path, dev: Device) -> ModelResult<Self> {
        let (session, on_gpu) = session(paths, model, dev, &[])?;
        Ok(Self {
            session,
            buf: vec![0.0; (3 * CLASSIFIER_SIZE * CLASSIFIER_SIZE) as usize],
            on_gpu,
        })
    }

    pub fn classify(
        &mut self,
        img: &ImageView<'_>,
        crop: Rect,
    ) -> ModelResult<Option<ClassScores>> {
        let s = CLASSIFIER_SIZE;
        if sample(img, crop, s, Fit::Stretch, Layout::Nhwc, &mut self.buf).is_none() {
            return Ok(None);
        }
        let input =
            TensorRef::from_array_view(([1usize, s as usize, s as usize, 3], &self.buf[..]))?;
        let out = self.session.run(ort::inputs![input])?;
        let (_, probs) = out[0].try_extract_tensor::<f32>()?;
        if probs.len() < 5 {
            return Err(ModelError::Output(format!(
                "classifier gave {} values",
                probs.len()
            )));
        }
        Ok(Some(ClassScores::from_probs(probs)))
    }
}

/// NudeNet 320n (YOLOv8n): `[1,3,320,320]` RGB 0..1, letterboxed.
#[derive(Debug)]
pub struct Detector {
    session: Session,
    buf: Vec<f32>,
    pub on_gpu: bool,
}

impl Detector {
    pub fn load(paths: &ModelPaths, model: &Path, dev: Device) -> ModelResult<Self> {
        let s = DETECTOR_SIZE as i64;
        let (session, on_gpu) = session(
            paths,
            model,
            dev,
            &[("batch", 1), ("height", s), ("width", s)],
        )?;
        Ok(Self {
            session,
            buf: vec![0.0; (3 * DETECTOR_SIZE * DETECTOR_SIZE) as usize],
            on_gpu,
        })
    }

    /// Detections in `img` px (boxes mapped back through the letterbox).
    pub fn detect(
        &mut self,
        img: &ImageView<'_>,
        crop: Rect,
    ) -> ModelResult<Vec<(Detection, Rect)>> {
        let s = DETECTOR_SIZE as usize;
        let Some(place): Option<Placement> = sample(
            img,
            crop,
            DETECTOR_SIZE,
            Fit::Letterbox,
            Layout::Nchw,
            &mut self.buf,
        ) else {
            return Ok(Vec::new());
        };
        let input = TensorRef::from_array_view(([1usize, 3, s, s], &self.buf[..]))?;
        let out = self.session.run(ort::inputs![input])?;
        let (_, raw) = out[0].try_extract_tensor::<f32>()?;
        Ok(
            parse_yolo(raw, DETECTOR_LABELS.len(), DETECTOR_MIN_SCORE, 0.45)
                .into_iter()
                .map(|d| (d, place.to_source(d.bbox)))
                .collect(),
        )
    }
}

/// One classified crop.
#[derive(Debug, Clone, PartialEq)]
pub struct CropResult {
    /// Frame px.
    pub crop: Rect,
    pub scores: ClassScores,
    /// Detector's explicit score per tier, if it ran.
    pub det: Option<[f32; 3]>,
    /// Explicit detector boxes (frame px).
    pub boxes: Vec<Rect>,
    /// S16e: the image block, changed region or whole-frame tile this crop
    /// was cut from (frame px); the crop itself when unknown.
    pub source: Rect,
    /// Checker's explicit score, if it ran (only on crops the cascade flags).
    pub check: Option<f32>,
    pub verdict: CropVerdict,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScanResult {
    pub crops: Vec<CropResult>,
    /// Crops whose scores came from [`CleanCache`] (no model run).
    pub cached: u32,
    pub classify_time: Duration,
    pub detect_time: Duration,
    pub detector_runs: u32,
    pub check_time: Duration,
    pub checker_runs: u32,
}

impl ScanResult {
    pub fn verdict(&self) -> CropVerdict {
        self.crops
            .iter()
            .map(|c| c.verdict)
            .max()
            .unwrap_or_default()
    }
}

/// The detector is only needed for flagged crops (rare), so it is loaded on
/// first use and dropped again after [`Pipeline::trim`] finds it idle.
#[derive(Debug)]
struct DetectorSlot {
    paths: ModelPaths,
    model: PathBuf,
    dev: Device,
    loaded: Option<Detector>,
    last_used: Instant,
    failed: bool,
}

impl DetectorSlot {
    fn get(&mut self) -> Option<&mut Detector> {
        self.last_used = Instant::now();
        if self.loaded.is_none() && !self.failed {
            match Detector::load(&self.paths, &self.model, self.dev) {
                Ok(d) => self.loaded = Some(d),
                Err(e) => {
                    eprintln!("blockit: detector unavailable: {e}");
                    self.failed = true;
                }
            }
        }
        self.loaded.as_mut()
    }
}

/// The checker runs only on crops the cascade would act on, so like the
/// detector it is loaded on first use and freed when idle.
#[derive(Debug)]
struct CheckerSlot {
    paths: ModelPaths,
    model: PathBuf,
    dev: Device,
    loaded: Option<Classifier>,
    last_used: Instant,
    failed: bool,
}

impl CheckerSlot {
    fn get(&mut self) -> Option<&mut Classifier> {
        self.last_used = Instant::now();
        if self.loaded.is_none() && !self.failed {
            match Classifier::load_file(&self.paths, &self.model, self.dev) {
                Ok(c) => self.loaded = Some(c),
                Err(e) => {
                    eprintln!("blockit: checker unavailable: {e}");
                    self.failed = true;
                }
            }
        }
        self.loaded.as_mut()
    }
}

/// 8×8 RGB fingerprint of a crop, 4 bits per channel (exact match only).
type Key = [u8; 192];

fn fingerprint(img: &ImageView<'_>, crop: Rect, buf: &mut [f32; 192]) -> Option<Key> {
    sample(img, crop, 8, Fit::Stretch, Layout::Nhwc, buf)?;
    let mut k = [0u8; 192];
    for (o, v) in k.iter_mut().zip(buf.iter()) {
        *o = (v * 15.0 + 0.5) as u8;
    }
    Some(k)
}

/// Recently classified crops that scored clean, by content. A scrolling
/// feed moves the same thumbnails around every scan; this skips running
/// the classifier on them again. Only clean scores are kept, a hit is only
/// used while it is still below the flag threshold (else the full path
/// runs), and entries expire, so it can only save work, never hide a flag.
#[derive(Debug, Default)]
struct CleanCache {
    entries: Vec<(Key, (u32, u32), ClassScores, Instant)>,
}

const CACHE_MAX: usize = 64;
const CACHE_TTL: Duration = Duration::from_secs(30);

impl CleanCache {
    fn get(&mut self, k: &Key, size: (u32, u32), now: Instant) -> Option<ClassScores> {
        self.entries.retain(|e| now.duration_since(e.3) < CACHE_TTL);
        self.entries
            .iter()
            .find(|e| e.1 == size && e.0 == *k)
            .map(|e| e.2)
    }

    fn put(&mut self, k: Key, size: (u32, u32), s: ClassScores, now: Instant) {
        if self.entries.len() >= CACHE_MAX {
            self.entries.remove(0);
        }
        self.entries.push((k, size, s, now));
    }
}

/// Crops left over from the last scan, with a copy of its frame.
#[derive(Debug)]
struct Pending {
    data: Vec<u8>,
    width: u32,
    height: u32,
    stride: u32,
    format: PixelFormat,
    crops: Vec<Rect>,
}

/// Classifier + optional detector + tiling.
#[derive(Debug)]
pub struct Pipeline {
    pending: Option<Pending>,
    /// S16e: crop → source of the last plan (now + later crops).
    sources: Vec<(Rect, Rect)>,
    cache: CleanCache,
    pub classifier: Classifier,
    detector: Option<DetectorSlot>,
    checker: Option<CheckerSlot>,
    pub plan: PlanConfig,
    pub blocks: BlockConfig,
    /// Eval: run the detector on everything above [`RECORD_FLOOR`].
    pub record: bool,
}

impl Pipeline {
    /// `with_detector`: use the confirm stage if its model is installed.
    /// `eager`: load it now (eval/bench) instead of on first use.
    pub fn load(
        paths: &ModelPaths,
        dev: Device,
        with_detector: bool,
        eager: bool,
    ) -> ModelResult<Self> {
        let classifier = Classifier::load(paths, dev)?;
        let mut detector = match (&paths.detector, with_detector) {
            (Some(p), true) => Some(DetectorSlot {
                paths: paths.clone(),
                model: p.clone(),
                dev,
                loaded: None,
                last_used: Instant::now(),
                failed: false,
            }),
            _ => None,
        };
        if eager && let Some(d) = detector.as_mut() {
            d.loaded = Some(Detector::load(paths, &d.model, dev)?);
        }
        let mut checker = paths.checker.as_ref().map(|p| CheckerSlot {
            paths: paths.clone(),
            model: p.clone(),
            dev,
            loaded: None,
            last_used: Instant::now(),
            failed: false,
        });
        if eager && let Some(c) = checker.as_mut() {
            c.loaded = Some(Classifier::load_file(paths, &c.model, dev)?);
        }
        Ok(Self {
            pending: None,
            sources: Vec::new(),
            cache: CleanCache::default(),
            classifier,
            detector,
            checker,
            plan: PlanConfig::default(),
            blocks: BlockConfig::default(),
            record: false,
        })
    }

    /// Whether a confirm stage is installed.
    pub fn has_detector(&self) -> bool {
        self.detector.as_ref().is_some_and(|d| !d.failed)
    }

    /// Detector currently in memory (and on which device).
    pub fn detector_loaded(&self) -> Option<&Detector> {
        self.detector.as_ref().and_then(|d| d.loaded.as_ref())
    }

    /// Checker currently in memory.
    pub fn checker_loaded(&self) -> Option<&Classifier> {
        self.checker.as_ref().and_then(|c| c.loaded.as_ref())
    }

    /// Free the detector and checker if unused for `idle`. True if either
    /// was freed.
    pub fn trim(&mut self, idle: Duration) -> bool {
        let mut freed = false;
        if let Some(d) = self.detector.as_mut()
            && d.loaded.is_some()
            && d.last_used.elapsed() >= idle
        {
            d.loaded = None;
            freed = true;
        }
        if let Some(c) = self.checker.as_mut()
            && c.loaded.is_some()
            && c.last_used.elapsed() >= idle
        {
            c.loaded = None;
            freed = true;
        }
        freed
    }

    /// Image-like boxes inside the big `regions` (or the whole frame on a
    /// full scan), biggest first.
    pub fn blocks_in(&self, img: &ImageView<'_>, regions: &[Rect]) -> Vec<Rect> {
        let whole = [Rect {
            x: 0,
            y: 0,
            w: img.width,
            h: img.height,
        }];
        let areas = if regions.is_empty() {
            &whole[..]
        } else {
            regions
        };
        let m = self.plan.split_min_side;
        let mut v: Vec<Rect> = areas
            .iter()
            .filter(|r| r.w >= m && r.h >= m)
            .flat_map(|r| find_blocks(img, *r, &self.blocks))
            .collect();
        v.sort_by_key(|r| std::cmp::Reverse(r.area()));
        v
    }

    /// Scan one frame. `regions` = changed image regions in frame px,
    /// biggest first (from the change gate).
    pub fn scan(
        &mut self,
        img: &ImageView<'_>,
        regions: &[Rect],
        t: &Thresholds,
    ) -> ModelResult<ScanResult> {
        let blocks = self.blocks_in(img, regions);
        let mut p = plan_all(img.width, img.height, regions, &blocks, &self.plan);
        self.sources = std::mem::take(&mut p.sources);
        // A new frame replaces whatever was left of the last one.
        self.pending = if p.later.is_empty() {
            None
        } else {
            let mut data = self.pending.take().map(|p| p.data).unwrap_or_default();
            data.clear();
            data.extend_from_slice(&img.data[..(img.stride * img.height) as usize]);
            Some(Pending {
                data,
                width: img.width,
                height: img.height,
                stride: img.stride,
                format: img.format,
                crops: p.later,
            })
        };
        self.run_crops(img, &p.now, t)
    }

    /// Crops a scan left for later (feeds with more thumbnails than one
    /// scan's cap).
    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Forget leftover crops (the screen changed, or a verdict did).
    pub fn clear_pending(&mut self) {
        self.pending = None;
    }

    /// Classify the next batch of leftover crops on the frame they came
    /// from. `None` if nothing is pending.
    pub fn scan_pending(&mut self, t: &Thresholds) -> ModelResult<Option<ScanResult>> {
        let Some(mut p) = self.pending.take() else {
            return Ok(None);
        };
        let n = self.plan.max_crops.min(p.crops.len());
        let batch: Vec<Rect> = p.crops.drain(..n).collect();
        let img = ImageView {
            width: p.width,
            height: p.height,
            stride: p.stride,
            format: p.format,
            data: &p.data,
        };
        let r = self.run_crops(&img, &batch, t);
        if !p.crops.is_empty() {
            self.pending = Some(p);
        }
        r.map(Some)
    }

    fn run_crops(
        &mut self,
        img: &ImageView<'_>,
        crops: &[Rect],
        t: &Thresholds,
    ) -> ModelResult<ScanResult> {
        let mut r = ScanResult::default();
        let mut fp = [0f32; 192];
        let now = Instant::now();
        for &crop in crops {
            // Record mode (eval) always runs the model: it stores raw scores.
            let key = if self.record {
                None
            } else {
                fingerprint(img, crop, &mut fp)
            };
            let size = (crop.w, crop.h);
            if let Some(k) = &key
                && let Some(scores) = self.cache.get(k, size, now)
                && t.score(&scores) < t.flag
            {
                r.cached += 1;
                r.crops.push(CropResult {
                    crop,
                    scores,
                    det: None,
                    boxes: Vec::new(),
                    source: source_in(&self.sources, crop),
                    check: None,
                    verdict: judge(&scores, None, t),
                });
                continue;
            }
            let t0 = Instant::now();
            let Some(scores) = self.classifier.classify(img, crop)? else {
                continue;
            };
            r.classify_time += t0.elapsed();
            if let Some(k) = key
                && t.score(&scores) < t.flag
            {
                self.cache.put(k, size, scores, now);
            }
            let want = if self.record {
                scores.explicit() + 0.5 * scores.sexy >= RECORD_FLOOR
            } else {
                t.needs_detector(&scores)
            };
            let (mut det, mut boxes) = (None, Vec::new());
            if want && let Some(d) = self.detector.as_mut().and_then(DetectorSlot::get) {
                let t1 = Instant::now();
                let found = d.detect(img, crop)?;
                r.detect_time += t1.elapsed();
                r.detector_runs += 1;
                let dets: Vec<Detection> = found.iter().map(|(d, _)| *d).collect();
                det = Some(explicit_by_tier(&dets));
                boxes = found
                    .iter()
                    .filter(|(d, _)| explicit_tier(d.class).is_some_and(|k| k <= t.tier))
                    .map(|(_, b)| *b)
                    .collect();
            }
            let mut verdict = judge(&scores, det.map(|d| d[t.tier]), t);
            // Checker: only where the cascade would act (record mode: on
            // everything the detector saw, so eval can replay any threshold).
            let want_check = if self.record {
                want
            } else {
                verdict != CropVerdict::Clean
            };
            let mut check = None;
            if want_check && let Some(c) = self.checker.as_mut().and_then(CheckerSlot::get) {
                let t2 = Instant::now();
                if let Some(cs) = c.classify(img, crop)? {
                    check = Some(cs.explicit());
                }
                r.check_time += t2.elapsed();
                r.checker_runs += 1;
            }
            verdict = apply_check(verdict, det.map(|d| d[t.tier]), check, t);
            r.crops.push(CropResult {
                crop,
                scores,
                det,
                boxes,
                source: source_in(&self.sources, crop),
                check,
                verdict,
            });
        }
        Ok(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_cache_matches_exactly_and_expires() {
        let mut c = CleanCache::default();
        let now = Instant::now();
        let s = ClassScores::from_probs(&[0.0, 0.0, 0.95, 0.02, 0.03]);
        let k = [3u8; 192];
        c.put(k, (100, 100), s, now);
        assert_eq!(c.get(&k, (100, 100), now), Some(s));
        // Same picture at another size, or one nibble off: a miss.
        assert_eq!(c.get(&k, (100, 90), now), None);
        let mut k2 = k;
        k2[7] = 4;
        assert_eq!(c.get(&k2, (100, 100), now), None);
        assert_eq!(c.get(&k, (100, 100), now + CACHE_TTL), None);
        for i in 0..CACHE_MAX + 5 {
            c.put([i as u8; 192], (1, 1), s, now);
        }
        assert_eq!(c.entries.len(), CACHE_MAX);
    }

    #[test]
    fn fingerprint_sees_colour() {
        let (w, h) = (64u32, 64u32);
        let grey = vec![128u8; (w * h * 4) as usize];
        let mut skin = grey.clone();
        for p in skin.as_chunks_mut::<4>().0 {
            *p = [120, 150, 210, 255]; // BGRA: skin-ish, same luma ballpark
        }
        fn v(d: &[u8], w: u32, h: u32) -> ImageView<'_> {
            ImageView {
                width: w,
                height: h,
                stride: w * 4,
                format: PixelFormat::Bgra8,
                data: d,
            }
        }
        let r = Rect { x: 0, y: 0, w, h };
        let mut buf = [0f32; 192];
        let a = fingerprint(&v(&grey, w, h), r, &mut buf).unwrap();
        let b = fingerprint(&v(&skin, w, h), r, &mut buf).unwrap();
        assert_ne!(a, b);
    }
}
