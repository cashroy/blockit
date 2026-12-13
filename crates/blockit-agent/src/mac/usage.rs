//! Own CPU and memory use, for the budgets (< 1% CPU, < 60 MB RAM). Reads
//! `ps` (always on macOS) so no libc bindings are needed; only for the dev
//! benches, never in the hot path.

use std::process::Command;
use std::time::Instant;

#[derive(Debug, Clone, Copy)]
pub struct Sample {
    /// Share of the whole machine (all logical cores), like Activity Monitor
    /// divided by the core count.
    pub cpu_percent: f64,
    pub rss_mb: f64,
}

#[derive(Debug)]
pub struct Usage {
    at: Instant,
    cpu_s: f64,
    cores: f64,
}

/// `ps -o time=,rss=` for this process: (CPU seconds, RSS in KiB).
fn ps() -> (f64, f64) {
    let out = Command::new("ps")
        .args(["-o", "time=,rss=", "-p", &std::process::id().to_string()])
        .output();
    let Ok(out) = out else {
        return (0.0, 0.0);
    };
    let s = String::from_utf8_lossy(&out.stdout);
    let mut it = s.split_whitespace();
    let cpu = it.next().map_or(0.0, parse_time);
    let rss = it.next().and_then(|r| r.parse().ok()).unwrap_or(0.0);
    (cpu, rss)
}

/// `[[dd-]hh:]mm:ss[.ss]` → seconds.
pub fn parse_time(t: &str) -> f64 {
    let (days, rest) = match t.split_once('-') {
        Some((d, r)) => (d.parse::<f64>().unwrap_or(0.0), r),
        None => (0.0, t),
    };
    let secs = rest
        .split(':')
        .fold(0.0, |acc, p| acc * 60.0 + p.parse::<f64>().unwrap_or(0.0));
    days * 86_400.0 + secs
}

impl Usage {
    pub fn new() -> Self {
        Self {
            at: Instant::now(),
            cpu_s: ps().0,
            cores: std::thread::available_parallelism().map_or(1.0, |n| n.get() as f64),
        }
    }

    /// Use since the last sample (or since `new`).
    pub fn sample(&mut self) -> Sample {
        let (cpu, rss) = ps();
        let wall = self.at.elapsed().as_secs_f64().max(1e-3);
        let s = Sample {
            cpu_percent: (cpu - self.cpu_s).max(0.0) / wall / self.cores * 100.0,
            rss_mb: rss / 1024.0,
        };
        self.at = Instant::now();
        self.cpu_s = cpu;
        s
    }
}

/// Local weekday and minute of the day (schedules).
pub use blockit_core::clock::local_clock;

#[cfg(test)]
mod tests {
    use super::parse_time;

    #[test]
    fn ps_times() {
        assert_eq!(parse_time("0:01.50"), 1.5);
        assert_eq!(parse_time("2:03.00"), 123.0);
        assert_eq!(parse_time("1:00:00"), 3600.0);
        assert_eq!(parse_time("1-00:00:01"), 86_401.0);
    }
}

