//! ONNX Runtime sessions for the classifier and detector, and the per-frame
//! [`Pipeline`] (tiling → classifier → detector on flagged crops).
//!
//! ONNX Runtime is loaded at run time from our own `onnxruntime.dll` (the
//! DirectML build), never the old copy Windows keeps in System32. The
//! runtime, `DirectML.dll` and the models live in one folder ([`ModelPaths`]).

use super::plan::{PlanConfig, plan};
use super::prep::{Fit, Layout, Placement, sample};
use super::score::{
    ClassScores, CropVerdict, DETECTOR_LABELS, Detection, Thresholds, explicit_by_tier,
    explicit_tier, judge, parse_yolo,
};
use blockit_core::platform::{ImageView, Rect};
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
#[cfg(windows)]
pub const RUNTIME_FILE: &str = "onnxruntime.dll";
#[cfg(not(windows))]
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
                return Ok(Self {
                    runtime,
                    directml: some(d.join("DirectML.dll")),
                    classifier,
                    detector: if int8 && det_q.is_file() {
                        Some(det_q)
                    } else {
                        some(d.join(DETECTOR_FILE))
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
                .with_execution_providers([ep::CPU::default().with_arena_allocator(false).build()])?;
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
        let (session, on_gpu) = session(paths, &paths.classifier, dev, &[])?;
        Ok(Self {
            session,
            buf: vec![0.0; (3 * CLASSIFIER_SIZE * CLASSIFIER_SIZE) as usize],
            on_gpu,
        })
    }

    pub fn classify(&mut self, img: &ImageView<'_>, crop: Rect) -> ModelResult<Option<ClassScores>> {
        let s = CLASSIFIER_SIZE;
        if sample(img, crop, s, Fit::Stretch, Layout::Nhwc, &mut self.buf).is_none() {
            return Ok(None);
        }
        let input = TensorRef::from_array_view(([1usize, s as usize, s as usize, 3], &self.buf[..]))?;
        let out = self.session.run(ort::inputs![input])?;
        let (_, probs) = out[0].try_extract_tensor::<f32>()?;
        if probs.len() < 5 {
            return Err(ModelError::Output(format!("classifier gave {} values", probs.len())));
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
        let (session, on_gpu) =
            session(paths, model, dev, &[("batch", 1), ("height", s), ("width", s)])?;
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
        let Some(place): Option<Placement> =
            sample(img, crop, DETECTOR_SIZE, Fit::Letterbox, Layout::Nchw, &mut self.buf)
        else {
            return Ok(Vec::new());
        };
        let input = TensorRef::from_array_view(([1usize, 3, s, s], &self.buf[..]))?;
        let out = self.session.run(ort::inputs![input])?;
        let (_, raw) = out[0].try_extract_tensor::<f32>()?;
        Ok(parse_yolo(raw, DETECTOR_LABELS.len(), DETECTOR_MIN_SCORE, 0.45)
            .into_iter()
            .map(|d| (d, place.to_source(d.bbox)))
            .collect())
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
    pub verdict: CropVerdict,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScanResult {
    pub crops: Vec<CropResult>,
    pub classify_time: Duration,
    pub detect_time: Duration,
    pub detector_runs: u32,
}

impl ScanResult {
    pub fn verdict(&self) -> CropVerdict {
        self.crops.iter().map(|c| c.verdict).max().unwrap_or_default()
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

/// Classifier + optional detector + tiling.
#[derive(Debug)]
pub struct Pipeline {
    pub classifier: Classifier,
    detector: Option<DetectorSlot>,
    pub plan: PlanConfig,
    /// Eval: run the detector on everything above [`RECORD_FLOOR`].
    pub record: bool,
}

impl Pipeline {
    /// `with_detector`: use the confirm stage if its model is installed.
    /// `eager`: load it now (eval/bench) instead of on first use.
    pub fn load(paths: &ModelPaths, dev: Device, with_detector: bool, eager: bool) -> ModelResult<Self> {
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
        Ok(Self {
            classifier,
            detector,
            plan: PlanConfig::default(),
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

    /// Free the detector if unused for `idle`. True if it was freed.
    pub fn trim(&mut self, idle: Duration) -> bool {
        if let Some(d) = self.detector.as_mut()
            && d.loaded.is_some()
            && d.last_used.elapsed() >= idle
        {
            d.loaded = None;
            return true;
        }
        false
    }

    /// Scan one frame. `regions` = changed image regions in frame px,
    /// biggest first (from the change gate).
    pub fn scan(
        &mut self,
        img: &ImageView<'_>,
        regions: &[Rect],
        t: &Thresholds,
    ) -> ModelResult<ScanResult> {
        let mut r = ScanResult::default();
        for crop in plan(img.width, img.height, regions, &self.plan) {
            let t0 = Instant::now();
            let Some(scores) = self.classifier.classify(img, crop)? else {
                continue;
            };
            r.classify_time += t0.elapsed();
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
            let verdict = judge(&scores, det.map(|d| d[t.tier]), t);
            r.crops.push(CropResult {
                crop,
                scores,
                det,
                boxes,
                verdict,
            });
        }
        Ok(r)
    }
}
