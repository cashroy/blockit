//! Screen capture backends behind [`blockit_core::platform::ScreenCapture`]
//! and the change gate.
//!
//! - [`win::DxgiCapture`]: DXGI Desktop Duplication, one duplication per
//!   monitor, dirty + move rects, downscaled on the GPU (mipmaps) so only a
//!   small thumbnail is read back to the CPU.
//! - [`gate::ChangeGate`]: pure, OS-independent; turns a frame into changed
//!   regions and says whether the pixel classifier needs to run.
//! - [`Scanner`]: polls every monitor and runs each frame through its gate.
//!
//! - [`mac::SckCapture`] (macOS 14+): ScreenCaptureKit, one stream per
//!   display, scaled to the thumbnail size on the GPU.
//! - [`quartz`]: pure macOS coordinate helpers (tested on every platform).

pub mod gate;
#[cfg(target_os = "macos")]
pub mod mac;
pub mod quartz;
#[cfg(windows)]
pub mod win;

pub use blockit_core::platform::{Frame, ScreenCapture};
pub use gate::{ChangeGate, GateConfig, GateOutcome, Region};

use blockit_core::platform::{MonitorId, MonitorInfo, PlatformResult};
use std::time::Duration;

/// What one [`Scanner::poll`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PollStats {
    /// Monitors that delivered a new frame.
    pub frames: u32,
    /// Frames with any changed region.
    pub changed: u32,
    /// Frames with an image-shaped region (pixel classifier should run).
    pub pixel_passes: u32,
}

/// Polls all monitors and gates their frames. One gate per monitor.
#[derive(Debug)]
pub struct Scanner<C> {
    cap: C,
    monitors: Vec<MonitorInfo>,
    gates: Vec<ChangeGate>,
}

impl<C: ScreenCapture> Scanner<C> {
    pub fn new(cap: C, cfg: GateConfig) -> PlatformResult<Self> {
        let monitors = cap.monitors()?;
        let gates = monitors.iter().map(|_| ChangeGate::new(cfg)).collect();
        Ok(Self {
            cap,
            monitors,
            gates,
        })
    }

    pub fn monitors(&self) -> &[MonitorInfo] {
        &self.monitors
    }

    pub fn capture(&mut self) -> &mut C {
        &mut self.cap
    }

    /// Forget previous frames: the next poll scans every monitor fully
    /// (e.g. after a verdict change or a long pause).
    pub fn reset(&mut self, monitor: Option<MonitorId>) {
        for (m, g) in self.monitors.iter().zip(&mut self.gates) {
            if monitor.is_none_or(|id| id == m.id) {
                g.reset();
            }
        }
    }

    /// Ask each monitor once for a new frame (waiting up to `timeout` each;
    /// pass zero to just poll). `on_frame` sees every frame that changed.
    pub fn poll(
        &mut self,
        timeout: Duration,
        mut on_frame: impl FnMut(&Frame<'_>, &GateOutcome),
    ) -> PlatformResult<PollStats> {
        let mut stats = PollStats::default();
        for (m, gate) in self.monitors.iter().zip(&mut self.gates) {
            let Some(frame) = self.cap.next_frame(m.id, timeout)? else {
                continue;
            };
            stats.frames += 1;
            let out = gate.check(&frame);
            if out.is_changed() {
                stats.changed += 1;
                if out.pass_pixels() {
                    stats.pixel_passes += 1;
                }
                on_frame(&frame, &out);
            }
        }
        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blockit_core::platform::{ImageView, PixelFormat, Rect};

    /// Two 64×32 gray monitors side by side; frames scripted per call.
    struct Fake {
        frames: Vec<Option<(u8, Rect)>>,
        buf: Vec<u8>,
        dirty: Vec<Rect>,
    }

    impl ScreenCapture for Fake {
        fn monitors(&self) -> PlatformResult<Vec<MonitorInfo>> {
            Ok((0..2)
                .map(|i| MonitorInfo {
                    id: MonitorId(i),
                    bounds: Rect {
                        x: i as i32 * 64,
                        y: 0,
                        w: 64,
                        h: 32,
                    },
                    primary: i == 0,
                })
                .collect())
        }

        fn next_frame(
            &mut self,
            monitor: MonitorId,
            _timeout: Duration,
        ) -> PlatformResult<Option<Frame<'_>>> {
            let Some((v, dirty)) = self.frames.remove(0) else {
                return Ok(None);
            };
            self.buf.fill(v);
            self.dirty = vec![dirty];
            Ok(Some(Frame {
                monitor,
                bounds: Rect {
                    x: monitor.0 as i32 * 64,
                    y: 0,
                    w: 64,
                    h: 32,
                },
                image: ImageView {
                    width: 64,
                    height: 32,
                    stride: 64,
                    format: PixelFormat::Gray8,
                    data: &self.buf,
                },
                scale: 1.0,
                dirty: &self.dirty,
            }))
        }
    }

    #[test]
    fn scanner_gates_each_monitor_separately() {
        let all = |x| Rect {
            x,
            y: 0,
            w: 64,
            h: 32,
        };
        let fake = Fake {
            frames: vec![
                Some((10, all(0))),
                Some((10, all(64))),
                // Poll 2: monitor 0 unchanged, monitor 1 changes fully.
                Some((10, all(0))),
                Some((200, all(64))),
                // Poll 3: nothing new.
                None,
                None,
            ],
            buf: vec![0; 64 * 32],
            dirty: Vec::new(),
        };
        let cfg = GateConfig {
            cell: 8,
            ..Default::default()
        };
        let mut s = Scanner::new(fake, cfg).unwrap();
        let mut seen = Vec::new();
        let p1 = s.poll(Duration::ZERO, |f, _| seen.push(f.monitor)).unwrap();
        assert_eq!((p1.frames, p1.changed, p1.pixel_passes), (2, 2, 2));
        let p2 = s.poll(Duration::ZERO, |f, _| seen.push(f.monitor)).unwrap();
        assert_eq!((p2.frames, p2.changed), (2, 1));
        let p3 = s.poll(Duration::ZERO, |_, _| {}).unwrap();
        assert_eq!(p3, PollStats::default());
        assert_eq!(seen, [MonitorId(0), MonitorId(1), MonitorId(1)]);
    }
}
