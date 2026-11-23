//! Detection categories and block events.
//!
//! A [`BlockEvent`] is the *only* detection record that may be synced off the
//! device. It deliberately has no field that could hold pixels or screen text.

use serde::{Deserialize, Serialize};

/// What kind of content triggered a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    /// Explicit sexual imagery or video.
    ExplicitImage,
    /// Explicit text (page text, OCR, titles).
    ExplicitText,
    /// Known adult domain / URL.
    AdultDomain,
    /// Suggestive but not explicit (only blocked at Strict).
    Suggestive,
}

/// Which stage of the detection cascade produced the signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    WindowTitle,
    Process,
    BrowserUrl,
    UiaText,
    Ocr,
    Classifier,
    Detector,
}

/// What the agent did about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Blur,
    BlockCard,
    CloseTab,
}

/// A single block, as logged and (optionally) reported to partners.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockEvent {
    /// Unix time in milliseconds.
    pub at_ms: i64,
    pub category: Category,
    pub source: Source,
    pub action: Action,
    /// Executable name, e.g. `chrome.exe`. Never a window title.
    pub app: String,
    /// Registrable domain, only when the user allows domain reporting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
}
