//! Detection: text scorer, blocklists, ONNX model wrappers and the decision
//! engine. Pure and OS-independent so it can be unit-tested and evaluated by
//! `tools/eval`. Filled in from S2 (text) and S5 (image models).

pub use blockit_core::config::Strictness;
