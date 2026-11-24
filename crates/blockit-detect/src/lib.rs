//! Detection: text scorer, blocklists, ONNX model wrappers and the decision
//! engine. Pure and OS-independent so it can be unit-tested and evaluated by
//! `tools/eval`.
//!
//! - [`normalize`]: canonical tokens with evasion tricks undone.
//! - [`text`]: weighted term scorer (`lists/terms.txt`) with per-strictness thresholds.
//! - [`domain`]: address-bar URL parsing + adult-domain blocklist (`lists/domains.txt`).
//! - [`context`]: stages A–C (process, title, URL, UIA text) → [`context::Hit`].
//! - [`hysteresis`]: N positives to block, M clean reads (+ hold time) to clear.
//! - [`image`]: pixel classifier + detector cascade (ONNX Runtime), tiling, voting.

pub mod context;
pub mod domain;
pub mod hysteresis;
pub mod image;
pub mod normalize;
pub mod text;

pub use blockit_core::config::Strictness;
pub use context::{ContextChecker, Hit, Policy};
