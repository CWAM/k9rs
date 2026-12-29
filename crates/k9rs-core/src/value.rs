//! Typed table cells with a total order for sorting.

use std::cmp::Ordering;

use jiff::{SignedDuration, Timestamp};

use crate::quantity::Quantity;
use crate::table::ColumnKind;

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
    /// CPU quantity; displays like k9s (`format_cpu_k9s`: millicores, no suffix).
    /// Sorts by value together with the other quantity variants.
    Cpu(Quantity),
    /// Memory quantity; displays like k9s (`format_mem_k9s`: MiB, no suffix).
    /// Sorts by value together with the other quantity variants.
    Memory(Quantity),
    /// No value. Sorts after everything else.
    #[default]
    Missing,
}

impl CellValue {
    fn rank(&self) -> u8 {
        match self {
            Self::Text(_) => 0,
            Self::Int(_) => 1,
            Self::Quantity(_) | Self::Cpu(_) | Self::Memory(_) => 2,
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
            (Self::Text(a), Self::Text(b)) => cmp_text(a, b),
            (Self::Int(a), Self::Int(b)) => a.cmp(b),
            (
                Self::Quantity(a) | Self::Cpu(a) | Self::Memory(a),
                Self::Quantity(b) | Self::Cpu(b) | Self::Memory(b),
            ) => a.cmp(b),
            (Self::Timestamp(a), Self::Timestamp(b)) => a.cmp(b),
            (Self::Duration(a), Self::Duration(b)) => a.cmp(b),
            (Self::Percent(a), Self::Percent(b)) => a.total_cmp(b),
            (Self::Bool(a), Self::Bool(b)) => a.cmp(b),
            _ => self.rank().cmp(&other.rank()),
        }
    }

    /// Parse raw text into the variant a column of `kind` holds. Empty text is
    /// [`CellValue::Missing`]; unparseable text falls back to [`CellValue::Text`]
    /// so no data is lost. Quantities use [`Quantity::parse`], timestamps RFC 3339,
    /// durations ISO-8601 / `1h30m` (jiff friendly format), percentages accept a
    /// trailing `%`.
    pub fn parse_typed(kind: ColumnKind, raw: &str) -> Self {
        let t = raw.trim();
        if t.is_empty() {
            return Self::Missing;
        }
        let parsed = match kind {
            ColumnKind::Text => None,
            ColumnKind::Int => t.parse().ok().map(Self::Int),
            ColumnKind::Quantity => Quantity::parse(t).ok().map(Self::Quantity),
            ColumnKind::Cpu => Quantity::parse(t).ok().map(Self::Cpu),
            ColumnKind::Memory => Quantity::parse(t).ok().map(Self::Memory),
            ColumnKind::Timestamp => t.parse().ok().map(Self::Timestamp),
            ColumnKind::Duration => t.parse().ok().map(Self::Duration),
            ColumnKind::Percent => t
                .trim_end_matches('%')
                .trim()
                .parse::<f64>()
                .ok()
                .map(Self::Percent),
            ColumnKind::Bool => match t.to_ascii_lowercase().as_str() {
                "true" => Some(Self::Bool(true)),
                "false" => Some(Self::Bool(false)),
                _ => None,
            },
        };
        parsed.unwrap_or_else(|| Self::Text(raw.to_owned()))
    }

    /// Append [`display`](Self::display) to `out`, without a temporary string.
    /// Table filters run this for every cell of every row on each keystroke.
    pub fn write_display(&self, out: &mut String, now: Timestamp) {
        use std::fmt::Write as _;
        match self {
            Self::Text(s) => out.push_str(s),
            Self::Int(i) => push_int(out, i128::from(*i)),
            Self::Cpu(q) => push_int(out, q.as_milli()),
            Self::Memory(q) => push_int(out, q.as_mem_mib()),
            Self::Timestamp(t) if t.as_second() == 0 => out.push_str(UNKNOWN),
            Self::Timestamp(t) => write_age(out, now.duration_since(*t)),
            Self::Duration(d) => write_age(out, *d),
            Self::Percent(p) => write_percent(out, *p),
            // Writing to a `String` cannot fail.
            Self::Quantity(q) => {
                let _ = write!(out, "{q}");
            }
            Self::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Self::Missing => {}
        }
    }

    /// Render for display. Timestamps become ages relative to `now`.
    pub fn display(&self, now: Timestamp) -> String {
        match self {
            Self::Text(s) => s.clone(),
            Self::Int(i) => i.to_string(),
            Self::Quantity(q) => q.to_string(),
            Self::Cpu(q) => q.format_cpu_k9s(),
            Self::Memory(q) => q.format_mem_k9s(),
            Self::Timestamp(t) if t.as_second() == 0 => UNKNOWN.to_owned(),
            Self::Timestamp(t) => format_age(now.duration_since(*t)),
            Self::Duration(d) => format_age(*d),
            Self::Percent(p) => format!("{p:.0}%"),
            Self::Bool(b) => b.to_string(),
            Self::Missing => String::new(),
        }
    }
}

/// Case-insensitive, then exact, without allocating: an ASCII byte fold, with a
/// per-`char` Unicode lowercase fallback.
fn cmp_text(a: &str, b: &str) -> Ordering {
    let folded = if a.is_ascii() && b.is_ascii() {
        a.bytes()
            .map(|c| c.to_ascii_lowercase())
            .cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
    } else {
        a.chars()
            .flat_map(char::to_lowercase)
            .cmp(b.chars().flat_map(char::to_lowercase))
    };
    folded.then_with(|| a.cmp(b))
}

/// k9s `<unknown>` placeholder (zero/absent timestamp).
pub const UNKNOWN: &str = "<unknown>";

/// Port of apimachinery `duration.HumanDuration`, which k9s uses for AGE.
/// Translated to Rust from <https://github.com/kubernetes/apimachinery> (tag
/// v0.35.0, `pkg/util/duration/duration.go`), Copyright The Kubernetes Authors,
/// Apache-2.0; see `NOTICE` in this crate.
///
/// `45s`, `5m30s`, `19m`, `3h5m`, `30h`, `3d4h`, `20d`, `2y10d`, `9y`.
/// Durations below -1s render `<invalid>`; between -1s and 0 render `0s`.
pub fn format_age(d: SignedDuration) -> String {
    let mut out = String::new();
    write_age(&mut out, d);
    out
}

/// Append [`format_age`] of `d` to `out`.
fn write_age(out: &mut String, d: SignedDuration) {
    let secs = d.as_secs();
    if secs < -1 {
        return out.push_str("<invalid>");
    }
    if secs < 0 {
        return out.push_str("0s");
    }
    // `major` with its unit and, unless it is zero, `minor` with its own.
    let mut put = |major: i64, unit: char, minor: i64, minor_unit: char| {
        push_int(out, i128::from(major));
        out.push(unit);
        if minor != 0 {
            push_int(out, i128::from(minor));
            out.push(minor_unit);
        }
    };
    let (minutes, hours) = (secs / 60, secs / 3600);
    let days = hours / 24;
    if secs < 120 {
        put(secs, 's', 0, 's');
    } else if minutes < 10 {
        put(minutes, 'm', secs % 60, 's');
    } else if minutes < 180 {
        put(minutes, 'm', 0, 's');
    } else if hours < 8 {
        put(hours, 'h', minutes % 60, 'm');
    } else if hours < 48 {
        put(hours, 'h', 0, 'm');
    } else if hours < 24 * 8 {
        put(days, 'd', hours % 24, 'h');
    } else if hours < 24 * 365 * 2 {
        put(days, 'd', 0, 'h');
    } else if hours < 24 * 365 * 8 {
        put(days / 365, 'y', days % 365, 'd');
    } else {
        put(days / 365, 'y', 0, 'd');
    }
}

/// Append `p` as `{p:.0}%`. Formatting a float is slow, and a percentage is
/// nearly always one that an integer can print.
fn write_percent(out: &mut String, p: f64) {
    if p.is_sign_positive() && p < 1e15 {
        // `{:.0}` rounds ties to even. The cast is exact: whole and below 1e15.
        #[expect(clippy::cast_possible_truncation, reason = "below 1e15")]
        push_int(out, i128::from(p.round_ties_even() as i64));
        out.push('%');
    } else {
        use std::fmt::Write as _;
        // Writing to a `String` cannot fail.
        let _ = write!(out, "{p:.0}%");
    }
}

/// Append `n` in decimal, without the formatting machinery of `write!`.
fn push_int(out: &mut String, n: i128) {
    let Ok(mut rest) = u64::try_from(n.unsigned_abs()) else {
        use std::fmt::Write as _;
        // Writing to a `String` cannot fail.
        let _ = write!(out, "{n}");
        return;
    };
    if n < 0 {
        out.push('-');
    }
    let mut digits = [0_u8; 20];
    let mut at = digits.len();
    loop {
        at -= 1;
        // A remainder of ten always fits.
        digits[at] = b'0' + u8::try_from(rest % 10).unwrap_or(0);
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    out.extend(digits[at..].iter().map(|&d| char::from(d)));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(m: i128) -> CellValue {
        CellValue::Quantity(Quantity::from_milli(m))
    }

    #[test]
    fn typed_not_lexical_and_text_folds_case() {
        assert_eq!(q(9).sort_cmp(&q(100)), Ordering::Less); // "9m" < "100m" numerically
        assert_eq!(
            CellValue::Int(10).sort_cmp(&CellValue::Int(9)),
            Ordering::Greater
        );
        // Text folds case first, then compares exactly.
        let t = |a: &str, b: &str| CellValue::Text(a.into()).sort_cmp(&CellValue::Text(b.into()));
        assert_eq!(t("Apple", "banana"), Ordering::Less);
        assert_eq!(t("abc", "ABD"), Ordering::Less);
        assert_eq!(t("Abc", "abc"), Ordering::Less);
        assert_eq!(t("ÄB", "äa"), Ordering::Greater);
        assert_eq!(t("é", "É"), Ordering::Greater);
    }

    /// Filters match `write_display`; the screen shows `display`.
    #[test]
    fn write_display_appends_what_display_returns() {
        let now: Timestamp = "2026-01-01T00:00:00Z".parse().expect("time");
        let ago = |s: i64| CellValue::Timestamp(now - SignedDuration::from_secs(s));
        let ages = [
            -5, -1, 0, 59, 120, 150, 599, 600, 10_800, 29_000, 180_000, 700_000,
        ];
        let older = [3_000_000, 90_000_000, 300_000_000, i64::from(i32::MAX)];
        let mut cells: Vec<CellValue> = ages.iter().chain(&older).map(|&s| ago(s)).collect();
        for n in [0, 7, -7, 1234, i64::MAX, i64::MIN] {
            cells.push(CellValue::Int(n));
            cells.push(CellValue::Duration(SignedDuration::from_secs(n / 1000)));
        }
        for m in [0, 12, -12, 1500, 64 << 30, i128::from(i64::MAX) * 10] {
            let q = Quantity::from_milli(m);
            cells.extend([
                CellValue::Cpu(q),
                CellValue::Memory(q),
                CellValue::Quantity(q),
            ]);
        }
        cells.extend([
            CellValue::Timestamp(Timestamp::UNIX_EPOCH),
            CellValue::Percent(12.5),
            CellValue::Percent(13.5),
            CellValue::Percent(0.4),
            CellValue::Percent(-0.0),
            CellValue::Percent(-3.5),
            CellValue::Percent(2e15),
            CellValue::Percent(f64::INFINITY),
            CellValue::Percent(f64::NAN),
            CellValue::Bool(true),
            CellValue::Text("é x".into()),
            CellValue::Missing,
        ]);
        for cell in cells {
            let mut out = "x ".to_owned();
            cell.write_display(&mut out, now);
            assert_eq!(out, format!("x {}", cell.display(now)), "{cell:?}");
        }
    }

    #[test]
    fn human_duration_matches_apimachinery() {
        let f = |s: i64| format_age(SignedDuration::from_secs(s));
        assert_eq!(f(-5), "<invalid>");
        assert_eq!(f(0), "0s");
        assert_eq!(f(119), "119s");
        assert_eq!(f(120), "2m");
        assert_eq!(f(150), "2m30s");
        assert_eq!(f(599), "9m59s");
        assert_eq!(f(600), "10m");
        assert_eq!(f(179 * 60), "179m");
        assert_eq!(f(3 * 3600), "3h");
        assert_eq!(f(3 * 3600 + 5 * 60), "3h5m");
        assert_eq!(f(8 * 3600), "8h");
        assert_eq!(f(47 * 3600), "47h");
        assert_eq!(f(48 * 3600), "2d");
        assert_eq!(f(51 * 3600), "2d3h");
        assert_eq!(f(8 * 86_400), "8d");
        assert_eq!(f(729 * 86_400), "729d");
        assert_eq!(f(730 * 86_400), "2y");
        assert_eq!(f(740 * 86_400), "2y10d");
        assert_eq!(f(8 * 365 * 86_400), "8y");

        // The same ages as cells, and the cells that are not ages.
        let now: Timestamp = "2026-01-02T00:00:00Z".parse().unwrap();
        let cell = |t: Timestamp| CellValue::Timestamp(t).display(now);
        assert_eq!(cell("2026-01-01T23:54:30Z".parse().unwrap()), "5m30s");
        assert_eq!(cell(Timestamp::UNIX_EPOCH), "<unknown>");
        assert_eq!(CellValue::Missing.display(now), "");
        assert_eq!(CellValue::Percent(42.4).display(now), "42%");
    }

    #[test]
    fn parse_typed_cases() {
        use ColumnKind as K;
        assert_eq!(CellValue::parse_typed(K::Int, " 42 "), CellValue::Int(42));
        assert_eq!(
            CellValue::parse_typed(K::Int, "x"),
            CellValue::Text("x".into())
        );
        assert_eq!(CellValue::parse_typed(K::Text, ""), CellValue::Missing);
        assert_eq!(
            CellValue::parse_typed(K::Percent, "12.5%"),
            CellValue::Percent(12.5)
        );
        assert_eq!(
            CellValue::parse_typed(K::Bool, "True"),
            CellValue::Bool(true)
        );
        assert_eq!(
            CellValue::parse_typed(K::Quantity, "1Gi"),
            CellValue::Quantity(Quantity::parse("1Gi").unwrap())
        );
        assert!(matches!(
            CellValue::parse_typed(K::Timestamp, "2026-01-01T00:00:00Z"),
            CellValue::Timestamp(_)
        ));
        assert_eq!(
            CellValue::parse_typed(K::Duration, "1h30m"),
            CellValue::Duration(SignedDuration::from_secs(5400))
        );
        // CPU and memory display like k9s and sort among all quantity variants.
        let now: Timestamp = "2026-01-02T00:00:00Z".parse().unwrap();
        let cpu = CellValue::parse_typed(K::Cpu, "250m");
        assert_eq!(cpu, CellValue::Cpu(Quantity::from_milli(250)));
        assert_eq!(cpu.display(now), "250");
        assert_eq!(
            CellValue::parse_typed(K::Memory, "128Mi").display(now),
            "128"
        );
        assert_eq!(cpu.sort_cmp(&q(100)), Ordering::Greater);
    }

    fn arb() -> impl proptest::strategy::Strategy<Value = CellValue> {
        use proptest::prelude::*;
        prop_oneof![
            "[a-cA-C]{0,3}".prop_map(CellValue::Text),
            any::<i8>().prop_map(|i| CellValue::Int(i.into())),
            any::<i8>().prop_map(|i| q(i.into())),
            any::<i8>().prop_map(|i| CellValue::Cpu(Quantity::from_milli(i.into()))),
            any::<i8>().prop_map(|i| CellValue::Memory(Quantity::from_milli(i.into()))),
            any::<i8>()
                .prop_map(|i| CellValue::Timestamp(Timestamp::from_second(i.into()).unwrap())),
            any::<i8>().prop_map(|i| CellValue::Duration(SignedDuration::from_secs(i.into()))),
            prop_oneof![Just(f64::NAN), Just(-0.0), Just(0.0), -3.0..3.0f64]
                .prop_map(CellValue::Percent),
            any::<bool>().prop_map(CellValue::Bool),
            Just(CellValue::Missing),
        ]
    }

    proptest::proptest! {
        #[test]
        fn sort_cmp_is_total_order(a in arb(), b in arb(), c in arb()) {
            use Ordering::{Equal, Less};
            proptest::prop_assert_eq!(a.sort_cmp(&b), b.sort_cmp(&a).reverse());
            proptest::prop_assert_eq!(a.sort_cmp(&a), Equal);
            if a.sort_cmp(&b) != Ordering::Greater && b.sort_cmp(&c) != Ordering::Greater {
                proptest::prop_assert_ne!(a.sort_cmp(&c), Ordering::Greater);
            }
            if matches!(a, CellValue::Missing) {
                proptest::prop_assert_ne!(a.sort_cmp(&b), Less);
            }
        }
    }
}
