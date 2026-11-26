//! Eval set layout (all under `tools/eval/data/`, git-ignored):
//!
//! ```text
//! explicit/<category>/<item>   must be blocked
//! normal/<category>/<item>     must not be blocked
//! ```
//!
//! An item is an image file (`.png/.jpg/.jpeg/.webp`) = one incident, or a
//! folder of frames (sorted by name, sampled at 2 fps) = one video incident.
//! Categories are free-form (e.g. `explicit/photo`, `explicit/hentai`,
//! `normal/games`, `normal/swimwear`, `normal/medical`, `normal/screens`).

use std::path::{Path, PathBuf};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Label {
    Explicit,
    Normal,
}

#[derive(Debug, Clone)]
pub struct Item {
    pub label: Label,
    pub category: String,
    /// Relative to the data dir (for the local report only).
    pub name: String,
    /// One path = image; several = video frames in order.
    pub frames: Vec<PathBuf>,
}

impl Item {
    pub fn is_video(&self) -> bool {
        self.frames.len() > 1
    }
}

pub fn is_image(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        matches!(
            e.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "webp"
        )
    })
}

fn sorted(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    v.sort();
    v
}

/// Image files directly in `dir`, sorted.
pub fn load_dir(dir: &Path) -> Vec<PathBuf> {
    sorted(dir).into_iter().filter(|p| is_image(p)).collect()
}

/// Every item under `root`, explicit first.
pub fn load(root: &Path) -> Vec<Item> {
    let mut items = Vec::new();
    for (label, sub) in [(Label::Explicit, "explicit"), (Label::Normal, "normal")] {
        for cat in sorted(&root.join(sub)).into_iter().filter(|p| p.is_dir()) {
            let category = cat
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            for p in sorted(&cat) {
                let name = p
                    .strip_prefix(root)
                    .unwrap_or(&p)
                    .to_string_lossy()
                    .replace('\\', "/");
                let frames = if p.is_dir() {
                    sorted(&p).into_iter().filter(|f| is_image(f)).collect()
                } else if is_image(&p) {
                    vec![p.clone()]
                } else {
                    continue;
                };
                if !frames.is_empty() {
                    items.push(Item {
                        label,
                        category: category.clone(),
                        name,
                        frames,
                    });
                }
            }
        }
    }
    items
}
