//! DXGI Desktop Duplication backend.
//!
//! Per monitor: one `IDXGIOutputDuplication` on a D3D11 device of the GPU
//! that drives it. A new frame is only processed when the desktop image
//! actually changed (`LastPresentTime != 0`, so mouse-only moves are free) and
//! has dirty or move rects. Then, all on the GPU, the desktop texture is copied
//! into a mipmapped texture, `GenerateMips` box-filters it down, and only the
//! chosen mip level (default: the first ≤ 1024 px wide, e.g. 960×540 for
//! 1080p) is copied to a staging texture and read back. The cursor is not in
//! the image (duplication keeps it separate), and our own overlay windows are
//! `WDA_EXCLUDEFROMCAPTURE`, so we never classify the block card.
//!
//! The process must be per-monitor DPI aware (the agent is) so output
//! coordinates are physical pixels, matching window bounds.
//!
//! Not handled yet: rotated outputs (the image is unrotated but bounds are
//! rotated; S7), HDR beyond what `DuplicateOutput1`'s BGRA conversion gives.

use crate::gate::Mapping;
use blockit_core::platform::{
    Frame, ImageView, MonitorId, MonitorInfo, PixelFormat, PlatformError, PlatformResult, Rect,
    ScreenCapture,
};
use std::time::Duration;
use windows::Win32::Foundation::{E_ACCESSDENIED, HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS,
    D3D11_CREATE_DEVICE_SINGLETHREADED, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_RESOURCE_MISC_GENERATE_MIPS, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11ShaderResourceView, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
    DXGI_ERROR_MORE_DATA, DXGI_ERROR_NOT_CURRENTLY_AVAILABLE, DXGI_ERROR_NOT_FOUND,
    DXGI_ERROR_SESSION_DISCONNECTED, DXGI_ERROR_UNSUPPORTED, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_MOVE_RECT, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput,
    IDXGIOutput1, IDXGIOutput5, IDXGIOutputDuplication, IDXGIResource,
};
use windows::core::Interface;

#[derive(Debug, Clone, Copy)]
pub struct DxgiOptions {
    /// Downscale (by powers of two) until the image is at most this wide.
    pub max_width: u32,
}

impl Default for DxgiOptions {
    fn default() -> Self {
        Self { max_width: 1024 }
    }
}

/// A full-resolution BGRA crop read back by [`DxgiCapture::read_full`].
#[derive(Debug, Default)]
pub struct FullCrop {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Screen rect actually read (clamped to the monitor).
    pub screen: Rect,
}

fn map_err(e: windows::core::Error) -> PlatformError {
    let c = e.code();
    if [
        DXGI_ERROR_ACCESS_LOST,
        DXGI_ERROR_SESSION_DISCONNECTED,
        DXGI_ERROR_DEVICE_REMOVED,
        DXGI_ERROR_DEVICE_RESET,
        DXGI_ERROR_NOT_CURRENTLY_AVAILABLE,
    ]
    .contains(&c)
    {
        PlatformError::Lost(e.to_string())
    } else if c == E_ACCESSDENIED {
        // Secure desktop (UAC, lock screen) or no access to this session.
        PlatformError::AccessDenied(e.to_string())
    } else if c == DXGI_ERROR_UNSUPPORTED {
        PlatformError::Unsupported(e.to_string())
    } else {
        PlatformError::Other(e.to_string())
    }
}

/// GPU-side downscaler for one desktop size.
#[derive(Debug)]
struct Scaler {
    src_w: u32,
    src_h: u32,
    level: u32,
    w: u32,
    h: u32,
    /// `None` when no downscale is needed (level 0).
    mip: Option<(ID3D11Texture2D, ID3D11ShaderResourceView)>,
    staging: ID3D11Texture2D,
}

impl Scaler {
    fn new(device: &ID3D11Device, src_w: u32, src_h: u32, max_width: u32) -> PlatformResult<Self> {
        let mut level = 0;
        while (src_w >> level) > max_width.max(1) && (src_w >> (level + 1)) > 0 && level < 8 {
            level += 1;
        }
        let (w, h) = ((src_w >> level).max(1), (src_h >> level).max(1));
        let base = D3D11_TEXTURE2D_DESC {
            Width: src_w,
            Height: src_h,
            MipLevels: level + 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32,
        };
        // SAFETY: valid descriptors, out-pointers to locals.
        unsafe {
            let mip = if level > 0 {
                let mut tex = None;
                device
                    .CreateTexture2D(&base, None, Some(&mut tex))
                    .map_err(map_err)?;
                let tex = tex.ok_or_else(|| PlatformError::Other("no mip texture".into()))?;
                let mut srv = None;
                device
                    .CreateShaderResourceView(&tex, None, Some(&mut srv))
                    .map_err(map_err)?;
                let srv = srv.ok_or_else(|| PlatformError::Other("no SRV".into()))?;
                Some((tex, srv))
            } else {
                None
            };
            let sd = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                ..base
            };
            let mut staging = None;
            device
                .CreateTexture2D(&sd, None, Some(&mut staging))
                .map_err(map_err)?;
            Ok(Self {
                src_w,
                src_h,
                level,
                w,
                h,
                mip,
                staging: staging.ok_or_else(|| PlatformError::Other("no staging".into()))?,
            })
        }
    }
}

#[derive(Debug)]
struct Output {
    info: MonitorInfo,
    output: IDXGIOutput,
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    dup: Option<IDXGIOutputDuplication>,
    scaler: Option<Scaler>,
    primed: bool,
    buf: Vec<u8>,
    dirty: Vec<Rect>,
    raw_dirty: Vec<RECT>,
    raw_moves: Vec<DXGI_OUTDUPL_MOVE_RECT>,
}

fn duplicate(
    output: &IDXGIOutput,
    device: &ID3D11Device,
) -> PlatformResult<IDXGIOutputDuplication> {
    // DuplicateOutput1 is the one meant for per-monitor-DPI-aware processes,
    // and converts HDR / other formats to BGRA for us.
    if let Ok(o5) = output.cast::<IDXGIOutput5>() {
        let formats: [DXGI_FORMAT; 1] = [DXGI_FORMAT_B8G8R8A8_UNORM];
        // SAFETY: valid device and format list.
        if let Ok(d) = unsafe { o5.DuplicateOutput1(device, 0, &formats) } {
            return Ok(d);
        }
    }
    let o1: IDXGIOutput1 = output.cast().map_err(map_err)?;
    // SAFETY: valid device.
    unsafe { o1.DuplicateOutput(device) }.map_err(map_err)
}

fn create_device(adapter: &IDXGIAdapter1) -> PlatformResult<(ID3D11Device, ID3D11DeviceContext)> {
    let levels: [D3D_FEATURE_LEVEL; 3] = [
        D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_10_0,
    ];
    let (mut device, mut ctx) = (None, None);
    // SAFETY: explicit adapter → driver type UNKNOWN; out-pointers to locals.
    unsafe {
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            // Only the scan thread uses the device: no locks, no driver
            // worker thread (saves a thread and ~0.5 MB).
            D3D11_CREATE_DEVICE_BGRA_SUPPORT
                | D3D11_CREATE_DEVICE_SINGLETHREADED
                | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut ctx),
        )
        .map_err(map_err)?;
    }
    match (device, ctx) {
        (Some(d), Some(c)) => Ok((d, c)),
        _ => Err(PlatformError::Other(
            "D3D11CreateDevice returned nothing".into(),
        )),
    }
}

impl Output {
    /// Copy the acquired desktop texture down to `buf`. `Ok(false)` = nothing
    /// visible changed.
    fn process(
        &mut self,
        info: &DXGI_OUTDUPL_FRAME_INFO,
        res: Option<IDXGIResource>,
        max_width: u32,
    ) -> PlatformResult<bool> {
        if info.LastPresentTime == 0 {
            return Ok(false); // only the pointer moved
        }
        self.read_rects(info)?;
        if self.primed && self.dirty.is_empty() {
            return Ok(false);
        }
        let res = res.ok_or_else(|| PlatformError::Other("no desktop resource".into()))?;
        let tex: ID3D11Texture2D = res.cast().map_err(map_err)?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: out-pointer to a local.
        unsafe { tex.GetDesc(&mut desc) };
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(PlatformError::Unsupported(format!(
                "desktop format {:?}",
                desc.Format
            )));
        }
        if self
            .scaler
            .as_ref()
            .is_none_or(|s| s.src_w != desc.Width || s.src_h != desc.Height)
        {
            self.scaler = Some(Scaler::new(
                &self.device,
                desc.Width,
                desc.Height,
                max_width,
            )?);
            self.primed = false;
        }
        let Some(s) = &self.scaler else {
            return Ok(false);
        };
        // SAFETY: textures belong to this device; same format; subresource
        // indices are in range (mip level `s.level` exists, staging has 1).
        unsafe {
            match &s.mip {
                Some((mip, srv)) => {
                    self.ctx
                        .CopySubresourceRegion(mip, 0, 0, 0, 0, &tex, 0, None);
                    self.ctx.GenerateMips(srv);
                    self.ctx
                        .CopySubresourceRegion(&s.staging, 0, 0, 0, 0, mip, s.level, None);
                }
                None => self.ctx.CopyResource(&s.staging, &tex),
            }
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx
                .Map(&s.staging, 0, D3D11_MAP_READ, 0, Some(&mut m))
                .map_err(map_err)?;
            let row = (s.w * 4) as usize;
            self.buf.resize(row * s.h as usize, 0);
            let src = m.pData as *const u8;
            for y in 0..s.h as usize {
                std::ptr::copy_nonoverlapping(
                    src.add(y * m.RowPitch as usize),
                    self.buf.as_mut_ptr().add(y * row),
                    row,
                );
            }
            self.ctx.Unmap(&s.staging, 0);
        }
        if !self.primed {
            // First frame (or new size): the gate must look at everything.
            self.dirty.clear();
            self.dirty.push(self.info.bounds);
            self.primed = true;
        }
        Ok(true)
    }

    /// Dirty + move-destination rects of the acquired frame, in screen coords.
    fn read_rects(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO) -> PlatformResult<()> {
        self.dirty.clear();
        if info.TotalMetadataBufferSize == 0 {
            return Ok(());
        }
        let Some(dup) = &self.dup else {
            return Ok(());
        };
        let b = self.info.bounds;
        let to_screen = |r: &RECT| Rect {
            x: b.x + r.left,
            y: b.y + r.top,
            w: (r.right - r.left).max(0) as u32,
            h: (r.bottom - r.top).max(0) as u32,
        };
        // SAFETY: buffers sized in bytes as passed; grown on MORE_DATA.
        unsafe {
            loop {
                let cap = (self.raw_moves.capacity() * size_of::<DXGI_OUTDUPL_MOVE_RECT>()) as u32;
                let mut need = 0u32;
                match dup.GetFrameMoveRects(cap, self.raw_moves.as_mut_ptr(), &mut need) {
                    Ok(()) => {
                        self.raw_moves
                            .set_len(need as usize / size_of::<DXGI_OUTDUPL_MOVE_RECT>());
                        break;
                    }
                    Err(e) if e.code() == DXGI_ERROR_MORE_DATA => {
                        self.raw_moves.clear();
                        self.raw_moves
                            .reserve(need as usize / size_of::<DXGI_OUTDUPL_MOVE_RECT>() + 1);
                    }
                    Err(e) => return Err(map_err(e)),
                }
            }
            loop {
                let cap = (self.raw_dirty.capacity() * size_of::<RECT>()) as u32;
                let mut need = 0u32;
                match dup.GetFrameDirtyRects(cap, self.raw_dirty.as_mut_ptr(), &mut need) {
                    Ok(()) => {
                        self.raw_dirty.set_len(need as usize / size_of::<RECT>());
                        break;
                    }
                    Err(e) if e.code() == DXGI_ERROR_MORE_DATA => {
                        self.raw_dirty.clear();
                        self.raw_dirty
                            .reserve(need as usize / size_of::<RECT>() + 1);
                    }
                    Err(e) => return Err(map_err(e)),
                }
            }
        }
        self.dirty.extend(
            self.raw_moves
                .iter()
                .map(|m| to_screen(&m.DestinationRect))
                .chain(self.raw_dirty.iter().map(to_screen))
                .filter(|r| r.w > 0 && r.h > 0),
        );
        Ok(())
    }
}

/// DXGI Desktop Duplication over every monitor attached to the desktop.
///
/// On [`PlatformError::Lost`] (mode change, desktop switch, GPU reset) the
/// broken duplication is dropped and recreated on the next call; if that
/// keeps failing, recreate the whole `DxgiCapture` (monitors may have
/// changed).
#[derive(Debug)]
pub struct DxgiCapture {
    outputs: Vec<Output>,
    opts: DxgiOptions,
}

impl DxgiCapture {
    pub fn new(opts: DxgiOptions) -> PlatformResult<Self> {
        // SAFETY: plain factory creation.
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.map_err(map_err)?;
        let mut outputs = Vec::new();
        for ai in 0.. {
            // SAFETY: enumeration until NOT_FOUND.
            let adapter = match unsafe { factory.EnumAdapters1(ai) } {
                Ok(a) => a,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(map_err(e)),
            };
            let mut dev: Option<(ID3D11Device, ID3D11DeviceContext)> = None;
            for oi in 0.. {
                // SAFETY: enumeration until NOT_FOUND.
                let output = match unsafe { adapter.EnumOutputs(oi) } {
                    Ok(o) => o,
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(e) => return Err(map_err(e)),
                };
                // SAFETY: plain getter.
                let desc = unsafe { output.GetDesc() }.map_err(map_err)?;
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                if dev.is_none() {
                    dev = Some(create_device(&adapter)?);
                }
                let Some((device, ctx)) = dev.clone() else {
                    continue;
                };
                let r = desc.DesktopCoordinates;
                let bounds = Rect {
                    x: r.left,
                    y: r.top,
                    w: (r.right - r.left).max(0) as u32,
                    h: (r.bottom - r.top).max(0) as u32,
                };
                let dup = duplicate(&output, &device)?;
                outputs.push(Output {
                    info: MonitorInfo {
                        id: MonitorId(desc.Monitor.0 as usize as u64),
                        bounds,
                        primary: bounds.x == 0 && bounds.y == 0,
                    },
                    output,
                    device,
                    ctx,
                    dup: Some(dup),
                    scaler: None,
                    primed: false,
                    buf: Vec::new(),
                    dirty: Vec::new(),
                    raw_dirty: Vec::with_capacity(32),
                    raw_moves: Vec::with_capacity(8),
                });
            }
        }
        if outputs.is_empty() {
            return Err(PlatformError::Unsupported("no desktop outputs".into()));
        }
        Ok(Self { outputs, opts })
    }

    /// Drop every monitor's duplication but keep the devices and textures
    /// (Game mode: duplication can stop a fullscreen game from using
    /// independent flip; making a new device per check costs ~30 MB of
    /// transient RAM). The next [`ScreenCapture::next_frame`] of a monitor
    /// duplicates it again.
    pub fn release(&mut self) {
        for o in &mut self.outputs {
            o.dup = None;
            o.primed = false;
        }
    }

    /// The monitor containing a screen point.
    pub fn monitor_at(&self, x: i32, y: i32) -> Option<MonitorId> {
        self.outputs
            .iter()
            .find(|o| {
                let b = o.info.bounds;
                x >= b.x && x < b.x + b.w as i32 && y >= b.y && y < b.y + b.h as i32
            })
            .map(|o| o.info.id)
    }

    /// Screen ↔ thumbnail mapping of the last frame from `monitor`.
    pub fn mapping(&self, monitor: MonitorId) -> Option<Mapping> {
        let o = self.outputs.iter().find(|o| o.info.id == monitor)?;
        let s = o.scaler.as_ref()?;
        Some(Mapping {
            origin_x: o.info.bounds.x,
            origin_y: o.info.bounds.y,
            scale: s.w as f32 / s.src_w as f32,
        })
    }

    /// S16d dev mode: the last thumbnail `monitor` delivered (BGRA, the
    /// same pixels the scan saw) and its mapping. `None` until it has a
    /// frame. A copy, made only when the user clicks "This is wrong".
    pub fn last_thumb(&self, monitor: MonitorId) -> Option<(u32, u32, Vec<u8>, Mapping)> {
        let o = self.outputs.iter().find(|o| o.info.id == monitor)?;
        let s = o.scaler.as_ref()?;
        if !o.primed || o.buf.len() != (s.w * s.h * 4) as usize {
            return None;
        }
        Some((s.w, s.h, o.buf.clone(), self.mapping(monitor)?))
    }

    /// Monitors with their screen bounds.
    pub fn monitor_bounds(&self) -> Vec<(MonitorId, Rect)> {
        self.outputs.iter().map(|o| (o.info.id, o.info.bounds)).collect()
    }

    /// Read `screen` (clamped to its monitor, capped at `max_w`×`max_h`) at
    /// full resolution from the last frame the monitor delivered. Only
    /// that rectangle crosses to the CPU (a small staging texture made for
    /// this call and dropped after), never the whole desktop. For OCR,
    /// which needs full-res pixels (text under ~20 px is lost in the mip).
    pub fn read_full(
        &mut self,
        screen: Rect,
        max_w: u32,
        max_h: u32,
        out: &mut FullCrop,
    ) -> PlatformResult<bool> {
        let (cx, cy) = (
            screen.x + screen.w as i32 / 2,
            screen.y + screen.h as i32 / 2,
        );
        let Some(o) = self.outputs.iter().find(|o| {
            let b = o.info.bounds;
            cx >= b.x && cx < b.x + b.w as i32 && cy >= b.y && cy < b.y + b.h as i32
        }) else {
            return Ok(false);
        };
        let Some(s) = &o.scaler else {
            return Ok(false);
        };
        if !o.primed {
            return Ok(false);
        }
        let b = o.info.bounds;
        // Desktop-texture coordinates.
        let x0 = (screen.x - b.x).clamp(0, s.src_w as i32) as u32;
        let y0 = (screen.y - b.y).clamp(0, s.src_h as i32) as u32;
        let x1 =
            ((screen.x + screen.w as i32 - b.x).clamp(0, s.src_w as i32) as u32).min(x0 + max_w);
        let y1 =
            ((screen.y + screen.h as i32 - b.y).clamp(0, s.src_h as i32) as u32).min(y0 + max_h);
        if x1 <= x0 + 8 || y1 <= y0 + 8 {
            return Ok(false);
        }
        let (w, h) = (x1 - x0, y1 - y0);
        out.width = w;
        out.height = h;
        out.screen = Rect {
            x: b.x + x0 as i32,
            y: b.y + y0 as i32,
            w,
            h,
        };
        out.data.clear();
        out.data.resize((w * h * 4) as usize, 0);
        let row = (w * 4) as usize;
        let Some((mip, _)) = &s.mip else {
            // No downscale: the readback buffer is already full-res.
            for y in 0..h as usize {
                let src = ((y0 as usize + y) * s.w as usize + x0 as usize) * 4;
                out.data[y * row..(y + 1) * row].copy_from_slice(&o.buf[src..src + row]);
            }
            return Ok(true);
        };
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        // SAFETY: valid descriptor; the box is inside mip level 0 of a
        // texture on the same device; mapped rows are read within RowPitch.
        unsafe {
            let mut staging = None;
            o.device
                .CreateTexture2D(&desc, None, Some(&mut staging))
                .map_err(map_err)?;
            let staging = staging.ok_or_else(|| PlatformError::Other("no staging".into()))?;
            let bx = D3D11_BOX {
                left: x0,
                top: y0,
                front: 0,
                right: x1,
                bottom: y1,
                back: 1,
            };
            o.ctx
                .CopySubresourceRegion(&staging, 0, 0, 0, 0, mip, 0, Some(&bx));
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            o.ctx
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut m))
                .map_err(map_err)?;
            let src = m.pData as *const u8;
            for y in 0..h as usize {
                std::ptr::copy_nonoverlapping(
                    src.add(y * m.RowPitch as usize),
                    out.data.as_mut_ptr().add(y * row),
                    row,
                );
            }
            o.ctx.Unmap(&staging, 0);
        }
        Ok(true)
    }
}

impl ScreenCapture for DxgiCapture {
    fn monitors(&self) -> PlatformResult<Vec<MonitorInfo>> {
        Ok(self.outputs.iter().map(|o| o.info.clone()).collect())
    }

    fn next_frame(
        &mut self,
        monitor: MonitorId,
        timeout: Duration,
    ) -> PlatformResult<Option<Frame<'_>>> {
        let max_width = self.opts.max_width;
        let out = self
            .outputs
            .iter_mut()
            .find(|o| o.info.id == monitor)
            .ok_or_else(|| PlatformError::Other("unknown monitor".into()))?;
        if out.dup.is_none() {
            out.dup = Some(duplicate(&out.output, &out.device)?);
            out.primed = false;
        }
        let Some(dup) = out.dup.clone() else {
            return Ok(None);
        };
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res: Option<IDXGIResource> = None;
        let ms = timeout.as_millis().min(u32::MAX as u128) as u32;
        // SAFETY: out-pointers to locals; every successful acquire is
        // released below before returning.
        match unsafe { dup.AcquireNextFrame(ms, &mut info, &mut res) } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
            Err(e) => {
                let err = map_err(e);
                if matches!(err, PlatformError::Lost(_)) {
                    out.dup = None;
                }
                return Err(err);
            }
        }
        let r = out.process(&info, res, max_width);
        // SAFETY: matches the successful AcquireNextFrame above.
        let released = unsafe { dup.ReleaseFrame() };
        if let Err(e) = released.map_err(map_err) {
            if matches!(e, PlatformError::Lost(_)) {
                out.dup = None;
            }
            return Err(e);
        }
        if !r? {
            return Ok(None);
        }
        let Some(s) = &out.scaler else {
            return Ok(None);
        };
        Ok(Some(Frame {
            monitor,
            bounds: out.info.bounds,
            image: ImageView {
                width: s.w,
                height: s.h,
                stride: s.w * 4,
                format: PixelFormat::Bgra8,
                data: &out.buf,
            },
            scale: s.w as f32 / s.src_w as f32,
            dirty: &out.dirty,
        }))
    }
}
