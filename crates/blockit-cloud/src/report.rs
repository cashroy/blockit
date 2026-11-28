//! Rows for `device_events`: only kind, an optional short detail word,
//! category, exe name, optional domain, a count and a time. Never titles,
//! URLs, screen text or pixels (CLAUDE.md privacy rule).

use blockit_core::event::Category;
use serde::Serialize;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EventRow {
    pub device_id: Uuid,
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<Category>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    pub count: u32,
    pub occurred_at: String,
}

/// Fold blocks with the same (category, app, domain) into one row with a
/// count (the latest time wins); other rows are kept as they are.
pub fn fold_blocks(rows: Vec<EventRow>) -> Vec<EventRow> {
    let mut out: Vec<EventRow> = Vec::with_capacity(rows.len());
    for r in rows {
        if r.kind == "block"
            && let Some(prev) = out.iter_mut().find(|p| {
                p.kind == "block"
                    && p.category == r.category
                    && p.app_name == r.app_name
                    && p.domain == r.domain
            })
        {
            prev.count = prev.count.saturating_add(r.count).min(100_000);
            prev.occurred_at = r.occurred_at.clone().max(prev.occurred_at.clone());
            continue;
        }
        out.push(r);
    }
    out
}

/// Keep only an exe name (no path) of sane length.
pub fn app_name(app: &str) -> Option<String> {
    let base = app.rsplit(['\\', '/']).next().unwrap_or("").trim();
    (!base.is_empty()).then(|| base.chars().take(128).collect())
}

/// Unix ms → RFC 3339 UTC (`2026-11-28T10:20:30.123Z`).
pub fn rfc3339(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let milli = ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{milli:03}Z",
        sod / 3600,
        sod % 3600 / 60,
        sod % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_format() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(rfc3339(1_795_842_497_132), "2026-11-28T05:08:17.132Z");
        assert_eq!(rfc3339(951_782_400_000), "2000-02-29T00:00:00.000Z");
    }

    #[test]
    fn app_names_lose_paths() {
        assert_eq!(app_name(r"C:\x\chrome.exe").as_deref(), Some("chrome.exe"));
        assert_eq!(app_name(""), None);
    }

    fn row(kind: &'static str, app: &str, t: &str) -> EventRow {
        EventRow {
            device_id: Uuid::nil(),
            kind,
            detail: None,
            category: Some(Category::AdultDomain),
            app_name: Some(app.into()),
            domain: None,
            count: 1,
            occurred_at: t.into(),
        }
    }

    #[test]
    fn blocks_fold_into_counts() {
        let rows = vec![
            row("block", "a.exe", "1"),
            row("service_start", "", "2"),
            row("block", "a.exe", "3"),
            row("block", "b.exe", "4"),
        ];
        let out = fold_blocks(rows);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].count, 2);
        assert_eq!(out[0].occurred_at, "3");
    }
}
