//! Screen capture backends behind [`blockit_core::platform::ScreenCapture`]
//! and the change gate. Windows DXGI Desktop Duplication arrives in S4; a
//! ScreenCaptureKit backend is planned for macOS (S18).

pub use blockit_core::platform::{Frame, ScreenCapture};
