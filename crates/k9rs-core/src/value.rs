//! Typed table cells with a total order for sorting.

use std::cmp::Ordering;

use jiff::{SignedDuration, Timestamp};

use crate::quantity::Quantity;

/// One cell of a table row. Sorting uses the typed value, never the rendered text.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum CellValue {
    /// Free text.
    Text(String),
    /// Integer (counts, restarts, ports).
    Int(i64),
    /// Resource quantity (cpu, memory).
    Quantity(Quantity),
    /// A point in time; rendered as an age relative to `now`.
    Timestamp(Timestamp),
    /// A span of time.
    Duration(SignedDuration),
    /// Percentage, 0–100 (may exceed 100).
    Percent(f64),
    /// Boolean.
    Bool(bool),
    /// No value. Sorts after everything else.
    #[default]
    Missing,
}

impl CellValue {
    fn rank(&self) -> u8 {
        match self {
            Self::Text(_) => 0,
            Self::Int(_) => 1,
            Self::Quantity(_) => 2,
            Self::Timestamp(_) => 3,
            Self::Duration(_) => 4,
            Self::Percent(_) => 5,
            Self::Bool(_) => 6,
            Self::Missing => 7,
        }
    }

    /// Total ordering for ascending sort. [`CellValue::Missing`] is last; values of
    /// different variants order by variant; text compares case-insensitively first;
    /// percentages use [`f64::total_cmp`].
    pub fn sort_cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Text(a), Self::Text(b)) => a
                .to_lowercase()
                .cmp(&b.to_lowercase())
                .then_with(|| a.cmp(b)),
            (Self::Int(a), Self::Int(b)) => a.cmp(b),
            (Self::Quantity(a), Self::Quantity(b)) => a.cmp(b),
            (Self::Timestamp(a), Self::Timestamp(b)) => a.cmp(b),
            (Self::Duration(a), Self::Duration(b)) => a.cmp(b),
            (Self::Percent(a), Self::Percent(b)) => a.total_cmp(b),
            (Self::Bool(a), Self::Bool(b)) => a.cmp(b),
            _ => self.rank().cmp(&other.rank()),
        }
    }

    /// Render for display. Timestamps become ages relative to `now`.
    pub fn display(&self, now: Timestamp) -> String {
        match self {
            Self::Text(s) => s.clone(),
            Self::Int(i) => i.to_string(),
            Self::Quantity(q) => q.to_string(),
            Self::Timestamp(t) => format_age(now.duration_since(*t)),
            Self::Duration(d) => format_age(*d),
            Self::Percent(p) => format!("{p:.0}%"),
            Self::Bool(b) => b.to_string(),
            Self::Missing => String::new(),
        }
    }
}

/// k9s/kubectl-style compact age: `45s`, `5m30s`, `3h`, `2d4h`, `12d`.
/// Negative durations clamp to `0s`.
pub fn format_age(d: SignedDuration) -> String {
    let s = d.as_secs().max(0);
    let (m, h, days) = (s / 60, s / 3600, s / 86_400);
    match s {
        0..=59 => format!("{s}s"),
        60..=599 => format!("{m}m{}s", s % 60).replace("m0s", "m"),
        600..=3599 => format!("{m}m"),
        3600..=35_999 => format!("{h}h{}m", m % 60).replace("h0m", "h"),
        36_000..=86_399 => format!("{h}h"),
        86_400..=863_999 => format!("{days}d{}h", h % 24).replace("d0h", "d"),
        _ => format!("{days}d"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(m: i128) -> CellValue {
        CellValue::Quantity(Quantity::from_milli(m))
    }

    #[test]
    fn missing_sorts_last() {
        let mut v = [
            CellValue::Missing,
            CellValue::Int(3),
            CellValue::Int(1),
            CellValue::Missing,
        ];
        v.sort_by(CellValue::sort_cmp);
        assert_eq!(
            v,
            [
                CellValue::Int(1),
                CellValue::Int(3),
                CellValue::Missing,
                CellValue::Missing
            ]
        );
    }

    #[test]
    fn typed_not_lexical() {
        assert_eq!(q(9).sort_cmp(&q(100)), Ordering::Less); // "9m" < "100m" numerically
        assert_eq!(
            CellValue::Int(10).sort_cmp(&CellValue::Int(9)),
            Ordering::Greater
        );
        assert_eq!(
            CellValue::Text("Apple".into()).sort_cmp(&CellValue::Text("banana".into())),
            Ordering::Less
        );
    }

    #[test]
    fn percent_total_order() {
        let nan = CellValue::Percent(f64::NAN);
        assert_ne!(nan.sort_cmp(&CellValue::Percent(1.0)), Ordering::Equal);
        assert_eq!(
            CellValue::Percent(1.0).sort_cmp(&CellValue::Percent(2.0)),
            Ordering::Less
        );
    }

    #[test]
    fn display_ages() {
        let now: Timestamp = "2026-01-02T00:00:00Z".parse().unwrap();
        let t = |s: &str| CellValue::Timestamp(s.parse().unwrap()).display(now);
        assert_eq!(t("2026-01-01T23:59:15Z"), "45s");
        assert_eq!(t("2026-01-01T23:54:30Z"), "5m30s");
        assert_eq!(t("2026-01-01T21:00:00Z"), "3h");
        assert_eq!(t("2025-12-31T20:00:00Z"), "1d4h");
        assert_eq!(t("2025-12-01T00:00:00Z"), "32d");
        assert_eq!(CellValue::Missing.display(now), "");
        assert_eq!(CellValue::Percent(42.4).display(now), "42%");
    }
}
