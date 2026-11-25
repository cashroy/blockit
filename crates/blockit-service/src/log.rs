//! Service log: `service.log` in the data dir (rotated at 512 KB), and
//! stderr in `--console` mode. Never holds titles, URLs or screen text.

use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

const MAX_BYTES: u64 = 512 * 1024;

struct Sink {
    path: Option<PathBuf>,
    console: bool,
}

static SINK: Mutex<Sink> = Mutex::new(Sink {
    path: None,
    console: true,
});

pub fn init(path: Option<PathBuf>, console: bool) {
    if let Ok(mut s) = SINK.lock() {
        s.path = path;
        s.console = console;
    }
}

pub fn write(msg: &str) {
    let line = format!("[{}] {msg}\n", crate::state::unix_ms());
    let Ok(s) = SINK.lock() else {
        return;
    };
    if s.console {
        eprint!("{line}");
    }
    if let Some(p) = &s.path {
        if std::fs::metadata(p).is_ok_and(|m| m.len() >= MAX_BYTES) {
            let _ = std::fs::rename(p, p.with_extension("1.log"));
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
        {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

/// `slog!("fmt", args)` → service log.
#[macro_export]
macro_rules! slog {
    ($($t:tt)*) => { $crate::log::write(&format!($($t)*)) };
}
