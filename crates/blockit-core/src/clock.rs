//! Local time on Unix (S19, macOS): weekday + minute of the day for
//! schedules, and the local civil day for streaks. The twin of the Windows
//! `GetLocalTime` helpers in the agent and service. No extra crates.

use crate::config::Weekday;

#[repr(C)]
struct Tm {
    sec: i32,
    min: i32,
    hour: i32,
    mday: i32,
    mon: i32,
    year: i32,
    wday: i32,
    yday: i32,
    isdst: i32,
    gmtoff: std::ffi::c_long,
    zone: *const std::ffi::c_char,
}

unsafe extern "C" {
    fn time(t: *mut i64) -> i64;
    fn localtime_r(t: *const i64, out: *mut Tm) -> *mut Tm;
}

fn now() -> Option<Tm> {
    // SAFETY: plain libc call.
    at(unsafe { time(std::ptr::null_mut()) })
}

fn at(t: i64) -> Option<Tm> {
    // SAFETY: plain libc call with out-pointers to locals; `Tm` is plain
    // data (a null zone pointer is a valid zeroed value).
    unsafe {
        let mut tm: Tm = std::mem::zeroed();
        (!localtime_r(&t, &mut tm).is_null()).then_some(tm)
    }
}

/// Local "HH:MM" for a Unix time in ms (the Mac menu bar's "Paused until").
pub fn local_hhmm(unix_ms: i64) -> String {
    match at(unix_ms.div_euclid(1000)) {
        Some(tm) => format!("{:02}:{:02}", tm.hour, tm.min),
        None => "--:--".into(),
    }
}

/// Local weekday and minute of the day.
pub fn local_clock() -> (Weekday, u16) {
    let Some(tm) = now() else {
        return (Weekday::Mon, 0);
    };
    let day = match tm.wday {
        0 => Weekday::Sun,
        1 => Weekday::Mon,
        2 => Weekday::Tue,
        3 => Weekday::Wed,
        4 => Weekday::Thu,
        5 => Weekday::Fri,
        _ => Weekday::Sat,
    };
    (day, (tm.hour * 60 + tm.min).clamp(0, 1439) as u16)
}

/// Today as days since 1970-01-01 in local time ([`crate::stats`]).
pub fn local_day() -> i32 {
    match now() {
        Some(tm) => {
            crate::stats::days_from_civil(tm.year + 1900, (tm.mon + 1) as u32, tm.mday as u32)
        }
        None => 0,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn sane() {
        let (_, m) = super::local_clock();
        assert!(m < 1440);
        // After 2024-01-01 (19723) and before 2100.
        let d = super::local_day();
        assert!(d > 19_723 && d < 47_482, "{d}");
    }
}
