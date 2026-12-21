//! Kubernetes resource quantities (`resource.Quantity` semantics).
//!
//! # Representation
//!
//! A [`Quantity`] is a signed count of **nano-units** in an `i128`
//! (`1` = `1_000_000_000`, `100m` = `100_000_000`, `123456789n` = `123_456_789`).
//! Nano is the finest granularity Kubernetes preserves, so CPU values from
//! metrics-server (`123456789n`) are exact, and memory in bytes (up to `Ei`,
//! ≈ 1.15e18 × 1e9 ≈ 1.15e27) fits with plenty of headroom (`i128` ≈ 1.7e38).
//!
//! Values finer than 1n are rounded **away from zero** (as Kubernetes does).
//! Parsing and arithmetic never overflow silently: they return an error / `None`.
//!
//! # Formatting
//!
//! * [`Display`](fmt::Display) is canonical and round-trips through [`Quantity::parse`]:
//!   `2`, `250m`, `100u`, `123456789n`.
//! * k9s column rules: CPU is whole **millicores** without a suffix and memory is
//!   whole **MiB** without a suffix, `0` for zero ([`Quantity::format_cpu_k9s`],
//!   [`Quantity::format_mem_k9s`]).
//! * Friendlier helpers for new views: [`Quantity::format_cpu`] (`250m`, `1.5`)
//!   and [`Quantity::format_mem`] (`512Mi`, `1.5Gi`).

use std::fmt;
use std::str::FromStr;

use crate::error::Error;

const NANO: i128 = 1_000_000_000;
const MILLI_IN_NANO: i128 = 1_000_000;
const MICRO_IN_NANO: i128 = 1_000;
const KI: i128 = 1024;
const MI: i128 = KI * 1024;
const GI: i128 = MI * 1024;

/// A signed Kubernetes quantity stored as nano-units. See the module docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Quantity(i128);

/// Divide rounding away from zero.
fn div_away(n: i128, d: i128) -> i128 {
    let q = n / d;
    if n % d == 0 {
        q
    } else if (n < 0) == (d < 0) {
        q + 1
    } else {
        q - 1
    }
}

enum Scale {
    Pow10(i32),
    Pow2(u32),
}

fn suffix_scale(suffix: &str) -> Option<Scale> {
    use Scale::{Pow2, Pow10};
    Some(match suffix {
        "" => Pow10(0),
        "n" => Pow10(-9),
        "u" => Pow10(-6),
        "m" => Pow10(-3),
        "k" => Pow10(3),
        "M" => Pow10(6),
        "G" => Pow10(9),
        "T" => Pow10(12),
        "P" => Pow10(15),
        "E" => Pow10(18),
        "Ki" => Pow2(10),
        "Mi" => Pow2(20),
        "Gi" => Pow2(30),
        "Ti" => Pow2(40),
        "Pi" => Pow2(50),
        "Ei" => Pow2(60),
        _ => {
            let exp = suffix.strip_prefix(['e', 'E'])?;
            let digits = exp.strip_prefix(['+', '-']).unwrap_or(exp);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let e: i32 = exp.parse().ok()?;
            if e.abs() > 200 {
                return None;
            }
            Pow10(e)
        }
    })
}

fn parse_nanos(s: &str) -> Option<i128> {
    let s = s.trim();
    let (neg, rest) = match s.as_bytes().first()? {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(rest.len());
    let (num, suffix) = rest.split_at(end);
    let (int_part, frac_part) = num.split_once('.').unwrap_or((num, ""));
    if (int_part.is_empty() && frac_part.is_empty()) || frac_part.contains('.') {
        return None;
    }
    let mut mant: i128 = 0;
    for b in int_part.bytes() {
        mant = mant.checked_mul(10)?.checked_add(i128::from(b - b'0'))?;
    }
    let mut frac_digits: i32 = 0;
    for b in frac_part.bytes() {
        if mant >= 10_i128.pow(30) {
            break; // far below nano precision; ignore the rest
        }
        mant = mant * 10 + i128::from(b - b'0');
        frac_digits += 1;
    }
    let mut shift = 9 - frac_digits;
    match suffix_scale(suffix)? {
        Scale::Pow10(e) => shift += e,
        Scale::Pow2(k) => mant = mant.checked_mul(1_i128 << k)?,
    }
    let v = if mant == 0 {
        0
    } else if shift >= 0 {
        let p = 10_i128.checked_pow(u32::try_from(shift).ok()?)?;
        mant.checked_mul(p)?
    } else if shift < -38 {
        1
    } else {
        div_away(mant, 10_i128.pow(shift.unsigned_abs()))
    };
    Some(if neg { -v } else { v })
}

impl Quantity {
    /// Zero.
    pub const ZERO: Self = Self(0);

    /// Build from nano-units.
    pub const fn from_nano(nano: i128) -> Self {
        Self(nano)
    }

    /// The value in nano-units (exact).
    pub const fn as_nano(self) -> i128 {
        self.0
    }

    /// Build from milli-units (`250` = `250m`). Saturates on overflow.
    pub const fn from_milli(milli: i128) -> Self {
        Self(milli.saturating_mul(MILLI_IN_NANO))
    }

    /// The value in milli-units, rounded away from zero (like `MilliValue()`).
    pub fn as_milli(self) -> i128 {
        div_away(self.0, MILLI_IN_NANO)
    }

    /// Build from whole units (bytes, cores). Saturates on overflow.
    pub const fn from_units(units: i128) -> Self {
        Self(units.saturating_mul(NANO))
    }

    /// The value in whole units (bytes for memory), rounded away from zero
    /// (like `Value()`).
    pub fn as_bytes(self) -> i128 {
        div_away(self.0, NANO)
    }

    /// The value as `f64` whole units (cores, bytes). Lossy above 2^53 nano-units.
    #[allow(clippy::cast_precision_loss)]
    pub fn as_f64(self) -> f64 {
        self.0 as f64 / 1e9
    }

    /// `true` if exactly zero.
    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }

    /// Checked addition; `None` on overflow.
    pub fn checked_add(self, rhs: Self) -> Option<Self> {
        self.0.checked_add(rhs.0).map(Self)
    }

    /// Checked subtraction; `None` on overflow.
    pub fn checked_sub(self, rhs: Self) -> Option<Self> {
        self.0.checked_sub(rhs.0).map(Self)
    }

    /// Saturating addition.
    #[must_use]
    pub fn saturating_add(self, rhs: Self) -> Self {
        Self(self.0.saturating_add(rhs.0))
    }

    /// Saturating subtraction.
    #[must_use]
    pub fn saturating_sub(self, rhs: Self) -> Self {
        Self(self.0.saturating_sub(rhs.0))
    }

    /// `self / denom` as a fraction (`0.5` = 50 %), or `None` if `denom` is zero.
    /// Multiply by 100 for "% of request/limit".
    #[allow(clippy::cast_precision_loss)]
    pub fn ratio(self, denom: Self) -> Option<f64> {
        (denom.0 != 0).then(|| self.0 as f64 / denom.0 as f64)
    }

    /// [`ratio`](Self::ratio) × 100, i.e. the percentage of `denom`.
    pub fn percent_of(self, denom: Self) -> Option<f64> {
        self.ratio(denom).map(|r| r * 100.0)
    }

    /// Parse a quantity string: optional sign, decimal digits with optional
    /// fraction, then a decimal SI suffix (`n u m k M G T P E`), a binary suffix
    /// (`Ki Mi Gi Ti Pi Ei`) or a decimal exponent (`e3`, `E-3`).
    pub fn parse(s: &str) -> Result<Self, Error> {
        parse_nanos(s)
            .map(Self)
            .ok_or_else(|| Error::InvalidQuantity(s.to_owned()))
    }

    /// k9s CPU column: whole millicores, no suffix, `0` for zero (`toMc`).
    pub fn format_cpu_k9s(self) -> String {
        self.as_milli().to_string()
    }

    /// k9s MEM column: whole MiB (truncated), no suffix, `0` for zero (`toMi`).
    pub fn format_mem_k9s(self) -> String {
        (self.as_bytes() / MI).to_string()
    }

    /// Human CPU: `250m` below one core, otherwise cores with up to 3 decimals
    /// (`1`, `1.5`, `2.25`).
    pub fn format_cpu(self) -> String {
        let milli = self.as_milli();
        if milli == 0 {
            "0".into()
        } else if milli.abs() < 1000 {
            format!("{milli}m")
        } else {
            trim_decimal(milli, 1000, 3)
        }
    }

    /// Human memory: `B`, `Ki`, `Mi` below 1 GiB (whole numbers) and `Gi` with up
    /// to 2 decimals above (`512Mi`, `1.5Gi`).
    pub fn format_mem(self) -> String {
        let b = self.as_bytes();
        let a = b.abs();
        if b == 0 {
            "0".into()
        } else if a >= GI {
            format!("{}Gi", trim_decimal(b * 100 / GI, 100, 2))
        } else if a >= MI {
            format!("{}Mi", b / MI)
        } else if a >= KI {
            format!("{}Ki", b / KI)
        } else {
            format!("{b}B")
        }
    }
}

/// Render `scaled / div` with at most `places` decimals, trimming zeros.
fn trim_decimal(scaled: i128, div: i128, places: usize) -> String {
    let sign = if scaled < 0 { "-" } else { "" };
    let a = scaled.abs();
    let (i, f) = (a / div, a % div);
    if f == 0 {
        return format!("{sign}{i}");
    }
    let frac = format!("{f:0places$}");
    format!("{sign}{i}.{}", frac.trim_end_matches('0'))
}

impl FromStr for Quantity {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self, Error> {
        Self::parse(s)
    }
}

impl fmt::Display for Quantity {
    /// Canonical, round-trippable: whole units plain (`2`), else the coarsest of
    /// `m`/`u`/`n` that is exact (`250m`, `100u`, `123456789n`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let n = self.0;
        if n % NANO == 0 {
            write!(f, "{}", n / NANO)
        } else if n % MILLI_IN_NANO == 0 {
            write!(f, "{}m", n / MILLI_IN_NANO)
        } else if n % MICRO_IN_NANO == 0 {
            write!(f, "{}u", n / MICRO_IN_NANO)
        } else {
            write!(f, "{n}n")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn nano(s: &str) -> i128 {
        Quantity::parse(s).unwrap().as_nano()
    }

    #[test]
    fn basic_parse_display() {
        assert_eq!(Quantity::parse("100m").unwrap().as_milli(), 100);
        assert_eq!(Quantity::parse("2").unwrap().as_milli(), 2000);
        assert_eq!(Quantity::parse("0.5").unwrap().as_milli(), 500);
        assert_eq!(Quantity::from_milli(250).to_string(), "250m");
        assert_eq!(Quantity::from_milli(2000).to_string(), "2");
        assert!(Quantity::parse("abc").is_err());
    }

    #[test]
    fn parse_table() {
        let cases: &[(&str, i128)] = &[
            ("0", 0),
            ("1", 1_000_000_000),
            ("123456789n", 123_456_789),
            ("5u", 5_000),
            ("250m", 250_000_000),
            ("1k", 1_000_000_000_000),
            ("2M", 2_000_000_000_000_000),
            ("1G", 1_000_000_000_000_000_000),
            ("1T", 1_000_000_000_000_000_000_000),
            ("1P", 10_i128.pow(24)),
            ("1E", 10_i128.pow(27)),
            ("1Ki", 1024 * NANO),
            ("128974848", 128_974_848 * NANO),
            ("129e6", 129_000_000 * NANO),
            ("129M", 129_000_000 * NANO),
            ("123Mi", 123 * 1024 * 1024 * NANO),
            ("1.5Gi", 1_610_612_736 * NANO),
            ("1Ei", (1_i128 << 60) * NANO),
            ("1e3", 1000 * NANO),
            ("1E3", 1000 * NANO),
            ("1E-3", 1_000_000),
            ("1.5e3", 1500 * NANO),
            ("-1", -NANO),
            ("+2", 2 * NANO),
            ("-250m", -250_000_000),
            (".5", 500_000_000),
            ("5.", 5 * NANO),
            ("0.0000000001", 1), // rounds away from zero
            ("-0.0000000001", -1),
            (" 3 ", 3 * NANO),
            ("3900m", 3_900_000_000),
        ];
        for (s, want) in cases {
            assert_eq!(nano(s), *want, "{s}");
        }
    }

    #[test]
    fn parse_rejects() {
        for s in [
            "",
            " ",
            "-",
            ".",
            "m",
            "1x",
            "1Mii",
            "1e",
            "1e+",
            "1.2.3",
            "1 m",
            "--1",
            "1ei",
            "1e999",
            "99999999999999999999999999999999999999999",
        ] {
            assert!(Quantity::parse(s).is_err(), "{s:?} should fail");
        }
    }

    #[test]
    fn metrics_server_examples() {
        // kubectl top / metrics.k8s.io
        let cpu = Quantity::parse("123456789n").unwrap();
        assert_eq!(cpu.as_milli(), 124);
        assert_eq!(cpu.format_cpu_k9s(), "124");
        assert_eq!(cpu.format_cpu(), "124m");
        assert_eq!(cpu.to_string(), "123456789n");
        let mem = Quantity::parse("2012316Ki").unwrap();
        assert_eq!(mem.as_bytes(), 2_060_611_584);
        assert_eq!(mem.format_mem_k9s(), "1965");
        assert_eq!(mem.format_mem(), "1.91Gi");
        assert_eq!(
            Quantity::parse("16318356Ki").unwrap().format_mem(),
            "15.56Gi"
        );
    }

    #[test]
    fn formatting() {
        let q = |s| Quantity::parse(s).unwrap();
        assert_eq!(q("0").format_cpu_k9s(), "0");
        assert_eq!(q("0").format_mem_k9s(), "0");
        assert_eq!(q("0").format_cpu(), "0");
        assert_eq!(q("0").format_mem(), "0");
        assert_eq!(q("2").format_cpu_k9s(), "2000");
        assert_eq!(q("250m").format_cpu(), "250m");
        assert_eq!(q("1500m").format_cpu(), "1.5");
        assert_eq!(q("2").format_cpu(), "2");
        assert_eq!(q("2250m").format_cpu(), "2.25");
        assert_eq!(q("1Mi").format_mem_k9s(), "1");
        assert_eq!(q("1500Ki").format_mem_k9s(), "1");
        assert_eq!(q("512Mi").format_mem(), "512Mi");
        assert_eq!(q("1Gi").format_mem(), "1Gi");
        assert_eq!(q("1.5Gi").format_mem(), "1.5Gi");
        assert_eq!(q("2048Mi").format_mem(), "2Gi");
        assert_eq!(q("100Ki").format_mem(), "100Ki");
        assert_eq!(q("100").format_mem(), "100B");
        assert_eq!(q("-1Gi").format_mem(), "-1Gi");
    }

    #[test]
    fn arithmetic_and_ratio() {
        let a = Quantity::from_milli(250);
        let b = Quantity::from_milli(1000);
        assert_eq!(a.checked_add(b), Some(Quantity::from_milli(1250)));
        assert_eq!(a.checked_sub(b), Some(Quantity::from_milli(-750)));
        assert_eq!(a.ratio(b), Some(0.25));
        assert_eq!(a.percent_of(b), Some(25.0));
        assert_eq!(a.ratio(Quantity::ZERO), None);
        let max = Quantity::from_nano(i128::MAX);
        assert_eq!(max.checked_add(Quantity::from_nano(1)), None);
        assert_eq!(max.saturating_add(Quantity::from_nano(1)), max);
        assert!((Quantity::from_units(3).as_f64() - 3.0).abs() < 1e-12);
        assert!(Quantity::from_milli(1) < Quantity::from_milli(2));
    }

    proptest! {
        #[test]
        fn display_roundtrips(n in -10_i128.pow(30)..10_i128.pow(30)) {
            let q = Quantity::from_nano(n);
            prop_assert_eq!(Quantity::parse(&q.to_string()).unwrap(), q);
        }

        #[test]
        fn order_matches_nanos(a in any::<i64>(), b in any::<i64>()) {
            let (qa, qb) = (Quantity::from_nano(a.into()), Quantity::from_nano(b.into()));
            prop_assert_eq!(qa.cmp(&qb), a.cmp(&b));
        }

        #[test]
        fn binary_suffix_exact(n in 0_u64..1_000_000, k in 0_usize..6) {
            let (suf, sh) = [("Ki", 10), ("Mi", 20), ("Gi", 30), ("Ti", 40), ("Pi", 50), ("Ei", 60)][k];
            let q = Quantity::parse(&format!("{n}{suf}")).unwrap();
            prop_assert_eq!(q.as_bytes(), i128::from(n) << sh);
        }

        #[test]
        fn add_sub_inverse(a in any::<i64>(), b in any::<i64>()) {
            let (qa, qb) = (Quantity::from_nano(a.into()), Quantity::from_nano(b.into()));
            prop_assert_eq!(qa.checked_add(qb).unwrap().checked_sub(qb), Some(qa));
        }

        #[test]
        fn parse_never_panics(s in "\\PC{0,24}") {
            let _ = Quantity::parse(&s);
        }
    }
}
