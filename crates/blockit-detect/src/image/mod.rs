//! Pixel detection (stages F + G of the cascade).
//!
//! - [`prep`]: crop + resize a thumbnail into a model tensor.
//! - [`plan`]: tiling (whole-frame squares + changed image regions).
//! - [`score`]: model outputs → [`score::CropVerdict`], thresholds per
//!   strictness, temporal [`score::Voter`].
//! - [`model`]: ONNX Runtime sessions + the per-frame [`model::Pipeline`].

pub mod blocks;
pub mod model;
pub mod plan;
pub mod prep;
pub mod score;

pub use model::{Device, ModelError, ModelPaths, Pipeline, ScanResult};
pub use score::{CropVerdict, Thresholds, Voter};
