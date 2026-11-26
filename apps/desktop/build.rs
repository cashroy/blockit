//! Copies the house style (`design/theme.css`, plus `design/fonts/` when the
//! fonts are there) into `ui/` so the app embeds it, then runs Tauri's
//! build step. The copies are git-ignored: `design/` stays the one source.

use std::path::Path;

fn copy_if_changed(from: &Path, to: &Path) {
    let new = std::fs::read(from).unwrap_or_else(|e| panic!("{}: {e}", from.display()));
    if std::fs::read(to).ok().as_deref() != Some(new.as_slice()) {
        std::fs::write(to, new).unwrap_or_else(|e| panic!("{}: {e}", to.display()));
    }
}

fn main() {
    let design = Path::new("../../design");
    let ui = Path::new("ui");
    println!("cargo:rerun-if-changed=../../design");
    copy_if_changed(&design.join("theme.css"), &ui.join("theme.css"));
    let fonts = design.join("fonts");
    if let Ok(entries) = std::fs::read_dir(&fonts) {
        let out = ui.join("fonts");
        let _ = std::fs::create_dir_all(&out);
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "ttf" || x == "woff2") {
                copy_if_changed(&p, &out.join(e.file_name()));
            }
        }
    }
    tauri_build::build();
}
