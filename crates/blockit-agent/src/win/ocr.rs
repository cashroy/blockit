//! On-device OCR with `Windows.Media.Ocr` (stage E), from a plain unpackaged
//! exe: no package identity, no MSIX. S6 spike: `--ocr-file` and
//! `--ocr-bench` (see `main.rs`). Text never leaves the process; the bench
//! only prints counts and timings.

use super::usage::Usage;
use blockit_capture::win::{DxgiCapture, DxgiOptions};
use blockit_capture::{GateConfig, Scanner};
use blockit_core::config::Strictness;
use blockit_core::platform::{
    ImageView, Ocr, OcrLine, OcrWord, PixelFormat, PlatformError, PlatformResult, Rect,
};
use blockit_detect::text::{TermList, TextVerdict};
use std::time::{Duration, Instant};
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

fn err(e: windows::core::Error) -> PlatformError {
    PlatformError::Other(e.message().to_string())
}

/// `Windows.Media.Ocr` engine for the user's profile languages.
pub struct WinOcr {
    engine: OcrEngine,
    /// Largest width/height the engine takes (bigger images are cropped).
    pub max_dim: u32,
    /// Reused BGRA copy (tight stride).
    buf: Vec<u8>,
}

impl std::fmt::Debug for WinOcr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WinOcr")
            .field("max_dim", &self.max_dim)
            .finish()
    }
}

impl WinOcr {
    /// Needs a COM apartment on this thread (MTA is fine).
    pub fn new() -> PlatformResult<Self> {
        // SAFETY: initialise COM for this thread; S_FALSE (already) is fine.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let engine = OcrEngine::TryCreateFromUserProfileLanguages().map_err(|e| {
            PlatformError::Unsupported(format!(
                "no OCR engine (install an OCR language pack?): {}",
                e.message()
            ))
        })?;
        let max_dim = OcrEngine::MaxImageDimension().map_err(err)?;
        Ok(Self {
            engine,
            max_dim,
            buf: Vec::new(),
        })
    }

    /// Free the copy buffer between passes (the agent keeps no image data
    /// around while idle).
    pub fn release_buffers(&mut self) {
        self.buf = Vec::new();
    }

    /// BCP-47 tag of the recognizer language, e.g. `en-US`.
    pub fn language(&self) -> String {
        self.engine
            .RecognizerLanguage()
            .and_then(|l| l.LanguageTag())
            .map(|t| t.to_string())
            .unwrap_or_default()
    }

    /// OCR `r` of `img` (clamped to the image and to [`Self::max_dim`]).
    /// Line bounds come back in `img` coordinates.
    pub fn recognize_rect(&mut self, img: &ImageView<'_>, r: Rect) -> PlatformResult<Vec<OcrLine>> {
        let Some(r) = blockit_detect::image::prep::clamp(img, r) else {
            return Ok(Vec::new());
        };
        let (w, h) = (r.w.min(self.max_dim), r.h.min(self.max_dim));
        if w < 8 || h < 8 {
            return Ok(Vec::new());
        }
        self.buf.clear();
        self.buf.reserve((w * h * 4) as usize);
        for y in r.y as u32..r.y as u32 + h {
            let row = (y * img.stride) as usize;
            for x in r.x as u32..r.x as u32 + w {
                match img.format {
                    PixelFormat::Bgra8 => {
                        let i = row + x as usize * 4;
                        self.buf.extend_from_slice(&[
                            img.data[i],
                            img.data[i + 1],
                            img.data[i + 2],
                            255,
                        ]);
                    }
                    PixelFormat::Rgb8 => {
                        let i = row + x as usize * 3;
                        self.buf.extend_from_slice(&[
                            img.data[i + 2],
                            img.data[i + 1],
                            img.data[i],
                            255,
                        ]);
                    }
                    PixelFormat::Gray8 => {
                        let v = img.data[row + x as usize];
                        self.buf.extend_from_slice(&[v, v, v, 255]);
                    }
                }
            }
        }
        let dw = DataWriter::new().map_err(err)?;
        dw.WriteBytes(&self.buf).map_err(err)?;
        let ibuf = dw.DetachBuffer().map_err(err)?;
        let bmp = SoftwareBitmap::CreateCopyFromBuffer(
            &ibuf,
            BitmapPixelFormat::Bgra8,
            w as i32,
            h as i32,
        )
        .map_err(err)?;
        let result = self
            .engine
            .RecognizeAsync(&bmp)
            .map_err(err)?
            .join()
            .map_err(err)?;
        let mut out = Vec::new();
        for line in result.Lines().map_err(err)? {
            let text = line.Text().map_err(err)?.to_string();
            let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, 0f32, 0f32);
            let mut words = Vec::new();
            for word in line.Words().map_err(err)? {
                let b = word.BoundingRect().map_err(err)?;
                x0 = x0.min(b.X);
                y0 = y0.min(b.Y);
                x1 = x1.max(b.X + b.Width);
                y1 = y1.max(b.Y + b.Height);
                words.push(OcrWord {
                    text: word.Text().map_err(err)?.to_string(),
                    bounds: Rect {
                        x: r.x + b.X as i32,
                        y: r.y + b.Y as i32,
                        w: b.Width.ceil() as u32,
                        h: b.Height.ceil() as u32,
                    },
                });
            }
            let bounds = if x1 > x0 {
                Rect {
                    x: r.x + x0 as i32,
                    y: r.y + y0 as i32,
                    w: (x1 - x0) as u32,
                    h: (y1 - y0) as u32,
                }
            } else {
                r
            };
            out.push(OcrLine {
                text,
                bounds,
                words,
            });
        }
        Ok(out)
    }
}

impl Ocr for WinOcr {
    fn recognize(&mut self, image: ImageView<'_>) -> PlatformResult<Vec<OcrLine>> {
        let all = Rect {
            x: 0,
            y: 0,
            w: image.width,
            h: image.height,
        };
        self.recognize_rect(&image, all)
    }
}

/// `--ocr-file IMG [--scale F]`: OCR an image file (optionally resized by F
/// first, e.g. 0.5 = what the 2× DXGI mip would give) and print the text.
/// For checking quality on images you made yourself.
pub fn ocr_file(path: &str, scale: f32) {
    let img = match load_bgra(path, scale) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("blockit-agent: {path}: {e}");
            std::process::exit(2);
        }
    };
    let mut ocr = match WinOcr::new() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("blockit-agent: {e}");
            std::process::exit(1);
        }
    };
    println!(
        "engine: {} (max image side {} px)",
        ocr.language(),
        ocr.max_dim
    );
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
                        println!("  {:?} {}", l.bounds, l.text);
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
                    "  working set {:.1} MB (+{:.1} since engine), private {:.1} MB",
                    u.rss_mb,
                    u.rss_mb - before.rss_mb,
                    u.private_mb
                );
            }
            Err(e) => {
                eprintln!("blockit-agent: ocr: {e}");
                std::process::exit(1);
            }
        }
    }
}

fn load_bgra(path: &str, scale: f32) -> Result<(Vec<u8>, u32, u32), String> {
    // Decode with WinRT's BitmapDecoder (PNG/JPEG/BMP), no extra crates.
    use windows::Graphics::Imaging::BitmapDecoder;
    use windows::Storage::{FileAccessMode, StorageFile};
    let full = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
    let p = full
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_string();
    let file = StorageFile::GetFileFromPathAsync(&p.into())
        .and_then(|a| a.join())
        .map_err(|e| e.message().to_string())?;
    let stream = file
        .OpenAsync(FileAccessMode::Read)
        .and_then(|a| a.join())
        .map_err(|e| e.message().to_string())?;
    let dec = BitmapDecoder::CreateAsync(&stream)
        .and_then(|a| a.join())
        .map_err(|e| e.message().to_string())?;
    let bmp = dec
        .GetSoftwareBitmapAsync()
        .and_then(|a| a.join())
        .map_err(|e| e.message().to_string())?;
    let bmp = SoftwareBitmap::ConvertWithAlpha(
        &bmp,
        BitmapPixelFormat::Bgra8,
        windows::Graphics::Imaging::BitmapAlphaMode::Ignore,
    )
    .map_err(|e| e.message().to_string())?;
    let (w, h) = (
        bmp.PixelWidth().map_err(|e| e.message().to_string())? as u32,
        bmp.PixelHeight().map_err(|e| e.message().to_string())? as u32,
    );
    let ibuf = windows::Storage::Streams::Buffer::Create(w * h * 4)
        .map_err(|e| e.message().to_string())?;
    bmp.CopyToBuffer(&ibuf)
        .map_err(|e| e.message().to_string())?;
    let reader = windows::Storage::Streams::DataReader::FromBuffer(&ibuf)
        .map_err(|e| e.message().to_string())?;
    let mut data = vec![0u8; (w * h * 4) as usize];
    reader
        .ReadBytes(&mut data)
        .map_err(|e| e.message().to_string())?;
    if (scale - 1.0).abs() < 1e-3 {
        return Ok((data, w, h));
    }
    // Box/nearest resize (enough to mimic the mip readback).
    let (nw, nh) = (
        ((w as f32 * scale) as u32).max(1),
        ((h as f32 * scale) as u32).max(1),
    );
    let mut out = vec![0u8; (nw * nh * 4) as usize];
    for y in 0..nh {
        for x in 0..nw {
            let (x0, x1) = (x * w / nw, ((x + 1) * w / nw).max(x * w / nw + 1));
            let (y0, y1) = (y * h / nh, ((y + 1) * h / nh).max(y * h / nh + 1));
            let mut acc = [0u32; 4];
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let i = ((sy * w + sx) * 4) as usize;
                    for c in 0..4 {
                        acc[c] += data[i + c] as u32;
                    }
                }
            }
            let n = (x1 - x0) * (y1 - y0);
            let o = ((y * nw + x) * 4) as usize;
            for c in 0..4 {
                out[o + c] = (acc[c] / n) as u8;
            }
        }
    }
    Ok((out, nw, nh))
}

/// `--ocr-bench [SECS] [--max-width PX]`: capture + change gate as the scan
/// thread does, OCR every changed region (biggest first, at most 4 per
/// frame, at most 1 OCR pass per second), score the text with the built-in
/// term list. Prints counts, timings, CPU and RAM only: never the text.
pub fn bench(secs: u64, max_width: u32) {
    let mut usage = Usage::new();
    let mut ocr = match WinOcr::new() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("blockit-agent: OCR unavailable: {e}");
            std::process::exit(1);
        }
    };
    println!(
        "engine: {} (max image side {} px)",
        ocr.language(),
        ocr.max_dim
    );
    let after_engine = usage.sample();
    println!(
        "after engine load: working set {:.1} MB, private {:.1} MB",
        after_engine.rss_mb, after_engine.private_mb
    );
    let mut s = match DxgiCapture::new(DxgiOptions { max_width })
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
    let (mut passes, mut regions, mut lines, mut chars, mut flagged) =
        (0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut total, mut max) = (Duration::ZERO, Duration::ZERO);
    let mut px_total = 0u64;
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
                        px_total += r.area();
                        lines += ls.len() as u64;
                        for l in &ls {
                            chars += l.text.chars().count() as u64;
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
        "{passes} OCR passes, {regions} regions ({:.0} kpx avg), {lines} lines, {chars} chars, {flagged} passes flagged at Standard, {errors} errors",
        px_total as f64 / regions.max(1) as f64 / 1000.0
    );
    println!(
        "OCR per region: avg {:.1} ms, max {:.1} ms",
        total.as_secs_f64() * 1000.0 / regions.max(1) as f64,
        max.as_secs_f64() * 1000.0
    );
    println!(
        "cpu {:.2}% of all cores; working set {:.1} MB, private {:.1} MB",
        u.cpu_percent, u.rss_mb, u.private_mb
    );
}
