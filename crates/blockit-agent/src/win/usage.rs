//! Own CPU and memory use, for the budgets (< 1% CPU, < 60 MB RAM).

use blockit_core::config::Weekday;
use std::time::Instant;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

#[derive(Debug, Clone, Copy)]
pub struct Sample {
    /// Share of the whole machine (all logical cores), like Task Manager.
    pub cpu_percent: f64,
    pub rss_mb: f64,
    /// Private (committed, not shared) memory.
    pub private_mb: f64,
}

#[derive(Debug)]
pub struct Usage {
    at: Instant,
    cpu_100ns: u64,
    cores: f64,
}

fn ft(f: FILETIME) -> u64 {
    (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64
}

fn cpu_time() -> u64 {
    let (mut c, mut e, mut k, mut u) = Default::default();
    // SAFETY: out-pointers to locals; pseudo handle needs no close.
    unsafe {
        let _ = GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
    }
    ft(k) + ft(u)
}

impl Default for Usage {
    fn default() -> Self {
        Self::new()
    }
}

impl Usage {
    pub fn new() -> Self {
        Self {
            at: Instant::now(),
            cpu_100ns: cpu_time(),
            cores: std::thread::available_parallelism().map_or(1, |n| n.get()) as f64,
        }
    }

    /// CPU since the previous sample, as % of the whole machine, + current RSS.
    pub fn sample(&mut self) -> Sample {
        let now = Instant::now();
        let cpu = cpu_time();
        let wall = now.duration_since(self.at).as_secs_f64();
        let used = (cpu - self.cpu_100ns) as f64 / 1e7;
        self.at = now;
        self.cpu_100ns = cpu;
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        // SAFETY: out-pointer with its size (the EX struct extends the base).
        let _ = unsafe {
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                (&mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
                pmc.cb,
            )
        };
        Sample {
            cpu_percent: if wall > 0.0 {
                used / wall / self.cores * 100.0
            } else {
                0.0
            },
            rss_mb: pmc.WorkingSetSize as f64 / (1024.0 * 1024.0),
            private_mb: pmc.PrivateUsage as f64 / (1024.0 * 1024.0),
        }
    }
}

/// S17c: today's local date as a day number (as the service counts it).
pub fn local_day() -> i32 {
    // SAFETY: no arguments.
    let t = unsafe { GetLocalTime() };
    blockit_core::stats::days_from_civil(t.wYear as i32, t.wMonth as u32, t.wDay as u32)
}

/// Local weekday + minute of day.
pub fn local_clock() -> (Weekday, u16) {
    // SAFETY: no arguments.
    let t = unsafe { GetLocalTime() };
    let day = match t.wDayOfWeek {
        0 => Weekday::Sun,
        1 => Weekday::Mon,
        2 => Weekday::Tue,
        3 => Weekday::Wed,
        4 => Weekday::Thu,
        5 => Weekday::Fri,
        _ => Weekday::Sat,
    };
    (day, t.wHour * 60 + t.wMinute)
}
