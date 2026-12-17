//! On-device OCR with Apple Vision (`VNRecognizeTextRequest`), stage E on
//! macOS. Text never leaves the process; the bench prints counts and timings
//! only. Word boxes (S16b word blur) come from `boundingBoxForRange:` on
//! each whitespace-separated word ([`crate::words::utf16_words`]).

use super::usage::Usage;
use crate::words::utf16_words;
use blockit_capture::mac::{SckCapture, SckOptions};
use blockit_capture::quartz::{self, RectF};
use blockit_capture::{GateConfig, Scanner};
use blockit_core::config::Strictness;
use blockit_core::platform::{
    ImageView, Ocr, OcrLine, OcrWord, PixelFormat, PlatformError, PlatformResult, Rect,
};
use blockit_detect::text::{TermList, TextVerdict};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2::{AllocAnyThread, msg_send};
use objc2_core_foundation::{CFDictionary, CFRetained, CFString, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGBitmapInfo, CGColorSpace, CGContext, CGImage};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
    kCVPixelBufferIOSurfacePropertiesKey, kCVPixelFormatType_32BGRA,
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSRange, NSString};
use objc2_vision::{
    VNImageOption, VNImageRequestHandler, VNRecognizeTextRequest, VNRecognizedText,
    VNRectangleObservation, VNRequest, VNRequestTextRecognitionLevel,
};
use std::ffi::c_void;
use std::time::{Duration, Instant};

/// BGRA in memory = 32-bit little-endian xRGB (alpha ignored).
const BGRX: CGBitmapInfo = CGBitmapInfo(2 << 12 | 6);

// Not in the objc2-core-graphics bindings (it takes a raw buffer).
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: *const CGColorSpace,
        bitmap_info: u32,
    ) -> *mut CGContext;
}

/// Copy an image (any [`PixelFormat`]) into an IOSurface-backed BGRA
/// `CVPixelBuffer`, reusing `slot` while the size is the same.
fn fill_pixel_buffer(
    img: &ImageView<'_>,
    slot: &mut Option<(u32, u32, CFRetained<CVPixelBuffer>)>,
) -> PlatformResult<CFRetained<CVPixelBuffer>> {
    let (w, h) = (img.width, img.height);
    if w == 0 || h == 0 {
        return Err(PlatformError::Other("empty image".into()));
    }
    if !matches!(slot, Some((sw, sh, _)) if *sw == w && *sh == h) {
        *slot = None;
        // {kCVPixelBufferIOSurfacePropertiesKey: {}}: let Vision use our
        // memory on the GPU/ANE instead of copying it into a new surface.
        let empty: Retained<NSDictionary> = NSDictionary::new();
        // SAFETY: CFString key, toll-free bridged to NSString.
        let key: &NSString =
            unsafe { &*((kCVPixelBufferIOSurfacePropertiesKey as *const CFString).cast()) };
        let attrs: Retained<NSDictionary<NSString, AnyObject>> =
            NSDictionary::from_slices(&[key], &[&*empty as &AnyObject]);
        let mut out: *mut CVPixelBuffer = std::ptr::null_mut();
        // SAFETY: valid size/format; attrs is a CFDictionary (bridged);
        // `out` receives a +1 buffer on success.
        let rc = unsafe {
            CVPixelBufferCreate(
                None,
                w as usize,
                h as usize,
                kCVPixelFormatType_32BGRA,
                Some(
                    &*((&*attrs as *const NSDictionary<NSString, AnyObject>)
                        .cast::<CFDictionary>()),
                ),
                std::ptr::NonNull::from(&mut out),
            )
        };
        let pb = std::ptr::NonNull::new(out)
            .filter(|_| rc == 0)
            .ok_or_else(|| PlatformError::Other(format!("CVPixelBufferCreate {rc}")))?;
        // SAFETY: +1 from a Create function.
        *slot = Some((w, h, unsafe { CFRetained::from_raw(pb) }));
    }
    let pb = slot.as_ref().map(|s| s.2.clone()).expect("set above");
    // SAFETY: locked while we write; base/bpr describe h rows of bpr bytes.
    unsafe {
        if CVPixelBufferLockBaseAddress(&pb, CVPixelBufferLockFlags(0)) != 0 {
            return Err(PlatformError::Other("lock pixel buffer".into()));
        }
        let base = CVPixelBufferGetBaseAddress(&pb).cast::<u8>();
        let bpr = CVPixelBufferGetBytesPerRow(&pb);
        let dst = std::slice::from_raw_parts_mut(base, bpr * h as usize);
        let res = copy_bgra(img, dst, bpr);
        CVPixelBufferUnlockBaseAddress(&pb, CVPixelBufferLockFlags(0));
        res?;
    }
    Ok(pb)
}

/// Rows of `img` → BGRA rows of `bpr` bytes in `dst`.
fn copy_bgra(img: &ImageView<'_>, dst: &mut [u8], bpr: usize) -> PlatformResult<()> {
    let (w, stride) = (img.width as usize, img.stride as usize);
    let short = || PlatformError::Other("short image".into());
    for (y, out) in dst
        .chunks_exact_mut(bpr)
        .enumerate()
        .take(img.height as usize)
    {
        let row = img.data.get(y * stride..).ok_or_else(short)?;
        let out = &mut out[..w * 4];
        match img.format {
            PixelFormat::Bgra8 => out.copy_from_slice(row.get(..w * 4).ok_or_else(short)?),
            PixelFormat::Rgb8 => {
                let px = row.get(..w * 3).ok_or_else(short)?.as_chunks::<3>().0;
                for (o, p) in out.as_chunks_mut::<4>().0.iter_mut().zip(px) {
                    *o = [p[2], p[1], p[0], 255];
                }
            }
            PixelFormat::Gray8 => {
                let px = row.get(..w).ok_or_else(short)?;
                for (o, &g) in out.as_chunks_mut::<4>().0.iter_mut().zip(px) {
                    *o = [g, g, g, 255];
                }
            }
        }
    }
    Ok(())
}

fn err(e: &NSError) -> PlatformError {
    PlatformError::Other(format!("{} {}", e.domain(), e.code()))
}

/// Draw a CGImage (any format) into a tight BGRA buffer, scaled by `scale`.
fn from_cgimage(img: &CGImage, scale: f64) -> Option<(Vec<u8>, u32, u32)> {
    let w = ((CGImage::width(Some(img)) as f64 * scale).round() as usize).max(1);
    let h = ((CGImage::height(Some(img)) as f64 * scale).round() as usize).max(1);
    let mut data = vec![0u8; w * h * 4];
    let space = CGColorSpace::new_device_rgb()?;
    // SAFETY: `data` outlives the context, which we release before returning.
    let ctx = unsafe {
        CGBitmapContextCreate(
            data.as_mut_ptr().cast(),
            w,
            h,
            8,
            w * 4,
            CFRetained::as_ptr(&space).as_ptr(),
            BGRX.0,
        )
    };
    if ctx.is_null() {
        return None;
    }
    // SAFETY: a +1 context from a Create function.
    let ctx = unsafe { CFRetained::from_raw(std::ptr::NonNull::new(ctx)?) };
    let rect = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w as f64, h as f64));
    CGContext::draw_image(Some(&ctx), rect, Some(img));
    drop(ctx);
    Some((data, w as u32, h as u32))
}

/// Apple Vision text recognition.
#[derive(Debug)]
pub struct VisionOcr {
    request: Retained<VNRecognizeTextRequest>,
    pub fast: bool,
    /// Reused input buffer (see [`fill_pixel_buffer`]).
    pixels: Option<(u32, u32, CFRetained<CVPixelBuffer>)>,
}

impl VisionOcr {
    /// `fast`: Vision's fast recogniser, what the agent uses. Measured on the
    /// macOS CI runner (1280x720 page): fast ~32 ms, 52 MB RSS; accurate
    /// ~650 ms, 188 MB RSS, over the 60 MB budget. Accurate is for checks.
    pub fn new(fast: bool) -> PlatformResult<Self> {
        // SAFETY: plain init and setters.
        let request = unsafe {
            let r = VNRecognizeTextRequest::init(VNRecognizeTextRequest::alloc());
            r.setRecognitionLevel(if fast {
                VNRequestTextRecognitionLevel::Fast
            } else {
                VNRequestTextRecognitionLevel::Accurate
            });
            // Exact spelling matters for the term list; no autocorrect.
            r.setUsesLanguageCorrection(false);
            r
        };
        Ok(Self {
            request,
            fast,
            pixels: None,
        })
    }

    pub fn level(&self) -> &'static str {
        if self.fast { "fast" } else { "accurate" }
    }

    /// OCR just `r` (image pixels) of `img`; boxes come back in `img`'s
    /// coordinates.
    pub fn recognize_rect(&mut self, img: &ImageView<'_>, r: Rect) -> PlatformResult<Vec<OcrLine>> {
        let bounds = Rect {
            x: 0,
            y: 0,
            w: img.width,
            h: img.height,
        };
        let Some(r) = quartz::clip(r, bounds) else {
            return Ok(Vec::new());
        };
        let bpp = match img.format {
            PixelFormat::Bgra8 => 4,
            PixelFormat::Rgb8 => 3,
            PixelFormat::Gray8 => 1,
        };
        // A view into the frame (same stride): the rows go straight into
        // the pixel buffer, no intermediate crop copy.
        let start = r.y as usize * img.stride as usize + r.x as usize * bpp;
        let view = ImageView {
            width: r.w,
            height: r.h,
            stride: img.stride,
            format: img.format,
            data: img
                .data
                .get(start..)
                .ok_or_else(|| PlatformError::Other("short image".into()))?,
        };
        let mut lines = self.recognize(view)?;
        let shift = |b: &mut Rect| {
            b.x += r.x;
            b.y += r.y;
        };
        for l in &mut lines {
            shift(&mut l.bounds);
            for w in &mut l.words {
                shift(&mut w.bounds);
            }
        }
        Ok(lines)
    }

    fn collect(&self, w: u32, h: u32) -> PlatformResult<Vec<OcrLine>> {
        let Some(results) = self.request.results() else {
            return Ok(Vec::new());
        };
        let mut lines = Vec::new();
        for obs in results.iter() {
            let Some(top) = obs.topCandidates(1).firstObject() else {
                continue;
            };
            let text = top.string().to_string();
            let bb = unsafe { obs.boundingBox() };
            let bounds = quartz::vision_to_pixels(rectf(bb), w, h);
            let words = utf16_words(&text)
                .into_iter()
                .filter_map(|(word, loc, len)| {
                    let b = word_box(&top, loc, len)?;
                    Some(OcrWord {
                        text: word.to_string(),
                        bounds: quartz::vision_to_pixels(b, w, h),
                    })
                })
                .collect();
            lines.push(OcrLine {
                text,
                bounds,
                words,
            });
        }
        Ok(lines)
    }
}

fn rectf(r: CGRect) -> RectF {
    RectF {
        x: r.origin.x,
        y: r.origin.y,
        w: r.size.width,
        h: r.size.height,
    }
}

/// Vision's box for a UTF-16 range of a recognised string (normalised,
/// bottom-left origin). `boundingBoxForRange:error:` isn't in the bindings.
fn word_box(text: &VNRecognizedText, loc: usize, len: usize) -> Option<RectF> {
    let range = NSRange::new(loc, len);
    // SAFETY: documented method; returns nil + error on a bad range.
    let r: Result<Retained<VNRectangleObservation>, Retained<NSError>> =
        unsafe { msg_send![text, boundingBoxForRange: range, error: _] };
    let obs = r.ok()?;
    // SAFETY: plain getter.
    Some(rectf(unsafe { obs.boundingBox() }))
}

impl Ocr for VisionOcr {
    /// One Vision pass inside its own autorelease pool, on an
    /// IOSurface-backed pixel buffer we own and reuse. S19 real Mac: with a
    /// fresh CGImage per pass, Vision copied each image into a new shared
    /// IOSurface that stayed mapped in our process (+3.5 MB per 1280x720
    /// pass, never released: `measure.sh` RSS 88-95 MB avg and rising).
    fn recognize(&mut self, image: ImageView<'_>) -> PlatformResult<Vec<OcrLine>> {
        autoreleasepool(|_| {
            let pb = fill_pixel_buffer(&image, &mut self.pixels)?;
            let opts: Retained<NSDictionary<VNImageOption, AnyObject>> = NSDictionary::new();
            // SAFETY: valid pixel buffer and options.
            let handler = unsafe {
                VNImageRequestHandler::initWithCVPixelBuffer_options(
                    VNImageRequestHandler::alloc(),
                    &pb,
                    &opts,
                )
            };
            let req: &VNRequest = &self.request;
            handler
                .performRequests_error(&NSArray::from_slice(&[req]))
                .map_err(|e| err(&e))?;
            self.collect(image.width, image.height)
        })
    }
}

/// Decode an image file with AppKit (PNG/JPEG/HEIC/...) into tight BGRA.
fn load_bgra(path: &str, scale: f64) -> Result<(Vec<u8>, u32, u32), String> {
    use objc2_app_kit::NSImage;
    let full = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
    let p = NSString::from_str(&full.to_string_lossy());
    let img = NSImage::initWithContentsOfFile(NSImage::alloc(), &p)
        .ok_or_else(|| "not an image".to_string())?;
    // SAFETY: null rect = the image's own size; no context or hints.
    let cg = unsafe { img.CGImageForProposedRect_context_hints(std::ptr::null_mut(), None, None) }
        .ok_or_else(|| "no bitmap".to_string())?;
    from_cgimage(&cg, scale).ok_or_else(|| "decode failed".to_string())
}

/// `--ocr-file IMG [--scale F] [--accurate]`: OCR an image file (resized by F
/// first) and print the text and word count. For checking quality on images
/// you made yourself.
pub fn ocr_file(path: &str, scale: f32, fast: bool) {
    let img = match load_bgra(path, scale as f64) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("blockit-agent: {path}: {e}");
            std::process::exit(2);
        }
    };
    let mut ocr = match VisionOcr::new(fast) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("blockit-agent: {e}");
            std::process::exit(1);
        }
    };
    println!("engine: Vision ({})", ocr.level());
    let mut usage = Usage::new();
    let before = usage.sample();
    let view = ImageView {
        width: img.1,
        height: img.2,
        stride: img.1 * 4,
        format: PixelFormat::Bgra8,
        data: &img.0,
    };
    for i in 0..3 {
        let t0 = Instant::now();
        match ocr.recognize(view) {
            Ok(lines) => {
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                if i == 0 {
                    for l in &lines {
                        println!("  {:?} {} ({} words)", l.bounds, l.text, l.words.len());
                    }
                }
                println!(
                    "run {i}: {} lines in {ms:.1} ms ({}x{})",
                    lines.len(),
                    img.1,
                    img.2
                );
                let u = usage.sample();
                println!(
                    "  rss {:.1} MB (+{:.1} since start)",
                    u.rss_mb,
                    u.rss_mb - before.rss_mb
                );
            }
            Err(e) => {
                eprintln!("blockit-agent: ocr: {e}");
                std::process::exit(1);
            }
        }
    }
}

/// `--ocr-bench [SECS] [--max-width PX] [--accurate]`: capture + change gate as
/// the scan thread does, OCR every changed region (biggest first, at most 4
/// per frame, at most 1 OCR pass per second), score the text with the
/// built-in term list. Prints counts, timings, CPU and RAM only: never the
/// text.
pub fn bench(secs: u64, max_width: u32, fast: bool) {
    let mut ocr = match VisionOcr::new(fast) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("blockit-agent: OCR unavailable: {e}");
            std::process::exit(1);
        }
    };
    println!("engine: Vision ({})", ocr.level());
    let mut s = match SckCapture::new(SckOptions {
        max_width,
        ..Default::default()
    })
    .and_then(|c| Scanner::new(c, GateConfig::default()))
    {
        Ok(s) => s,
        Err(e) => {
            eprintln!("blockit-agent: capture unavailable: {e}");
            std::process::exit(1);
        }
    };
    let terms = TermList::builtin();
    let end = Instant::now() + Duration::from_secs(secs);
    let mut last_ocr = Instant::now() - Duration::from_secs(10);
    let (mut passes, mut regions, mut lines, mut words, mut flagged) =
        (0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut total, mut max) = (Duration::ZERO, Duration::ZERO);
    let mut errors = 0u32;
    let mut whole = Usage::new();
    while Instant::now() < end {
        let t_poll = Instant::now();
        let due = last_ocr.elapsed() >= Duration::from_secs(1);
        let r = s.poll(Duration::ZERO, |f, out| {
            if !due || !out.is_changed() {
                return;
            }
            last_ocr = Instant::now();
            passes += 1;
            let mut rs: Vec<Rect> = out.regions.iter().map(|r| r.thumb).collect();
            rs.sort_by_key(|r| std::cmp::Reverse(r.area()));
            let mut text = String::new();
            for r in rs.iter().take(4) {
                let t0 = Instant::now();
                match ocr.recognize_rect(&f.image, *r) {
                    Ok(ls) => {
                        let dt = t0.elapsed();
                        total += dt;
                        max = max.max(dt);
                        regions += 1;
                        lines += ls.len() as u64;
                        for l in &ls {
                            words += l.words.len() as u64;
                            text.push_str(&l.text);
                            text.push('\n');
                        }
                    }
                    Err(_) => errors += 1,
                }
            }
            if terms.score(&text).verdict(Strictness::Standard) != TextVerdict::Clean {
                flagged += 1;
            }
        });
        if let Err(e) = r {
            errors += 1;
            eprintln!("capture: {e}");
            std::thread::sleep(Duration::from_secs(1));
        }
        let spent = t_poll.elapsed();
        if spent < Duration::from_millis(250) {
            std::thread::sleep(Duration::from_millis(250) - spent);
        }
    }
    let u = whole.sample();
    println!(
        "{passes} OCR passes, {regions} regions, {lines} lines, {words} words, {flagged} passes flagged at Standard, {errors} errors"
    );
    println!(
        "OCR per region: avg {:.1} ms, max {:.1} ms",
        total.as_secs_f64() * 1000.0 / regions.max(1) as f64,
        max.as_secs_f64() * 1000.0
    );
    println!(
        "cpu {:.2}% of all cores; rss {:.1} MB",
        u.cpu_percent, u.rss_mb
    );
}
