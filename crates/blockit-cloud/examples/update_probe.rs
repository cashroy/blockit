//! S21 dev tool: run the update check as if this were version `<current>`,
//! and optionally download + verify the installer into `<dir>`.
//!
//!   cargo run -p blockit-cloud --example update_probe -- 0.1.8 [dir]

#[cfg(windows)]
fn main() {
    use blockit_cloud::update::{Platform, check, download};
    use blockit_cloud::winhttp::WinHttp;
    let mut args = std::env::args().skip(1);
    let current = args.next().unwrap_or_else(|| blockit_core::VERSION.into());
    let http = WinHttp::with_timeout(8_000).expect("winhttp");
    let before = mem();
    let t = std::time::Instant::now();
    let Some(rel) = check(&http, &current, Platform::Windows).expect("check") else {
        println!("no newer release than {current} ({:?})", t.elapsed());
        println!(
            "working set MB: before {:.1}, peak {:.1}, after {:.1}",
            before.0,
            mem().1,
            mem().0
        );
        return;
    };
    println!(
        "newer: {} page {} installer {:?} ({:?})",
        rel.version,
        rel.page,
        rel.installer.as_ref().map(|a| (&a.name, a.size)),
        t.elapsed()
    );
    if let Some(dir) = args.next() {
        let t = std::time::Instant::now();
        let r = download(&rel, std::path::Path::new(&dir), &|_, _| {});
        println!("download: {r:?} ({:?})", t.elapsed());
    }
}

#[cfg(not(windows))]
fn main() {}

/// (working set, peak working set) in MB, to measure the check's cost.
#[cfg(windows)]
fn mem() -> (f64, f64) {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS::default();
    // SAFETY: our own process, a correctly sized struct.
    unsafe {
        let _ = GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut c,
            size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        );
    }
    let mb = |b: usize| b as f64 / 1_048_576.0;
    (mb(c.WorkingSetSize), mb(c.PeakWorkingSetSize))
}
