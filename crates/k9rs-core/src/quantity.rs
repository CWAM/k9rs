//! Kubernetes resource quantities.
//!
//! **STUB: completed in wave 2.** The signatures (`parse`, `Display`,
//! `from_milli`/`as_milli`) are the contract. Today `parse` understands plain
//! integers/decimals and the `m` suffix only; wave 2 adds binary (`Ki`, `Mi`…)
//! and decimal (`k`, `M`, `G`…) suffixes, exponents, and k9s-compatible
//! formatting helpers (`format_cpu`, `format_mem`).

use std::fmt;
use std::str::FromStr;

use crate::error::Error;

/// A quantity stored as signed milli-units (`1` = `1000`, `100m` = `100`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Quantity(i128);

impl Quantity {
    /// Build from milli-units.
    pub const fn from_milli(milli: i128) -> Self {
        Self(milli)
    }

    /// The value in milli-units.
    pub const fn as_milli(self) -> i128 {
        self.0
    }

    /// Parse a quantity string. See the module docs for current coverage.
    pub fn parse(s: &str) -> Result<Self, Error> {
        let bad = || Error::InvalidQuantity(s.to_owned());
        let s = s.trim();
        if let Some(m) = s.strip_suffix('m') {
            return m.parse::<i128>().map(Self).map_err(|_| bad());
        }
        if let Ok(i) = s.parse::<i128>() {
            return i.checked_mul(1000).map(Self).ok_or_else(bad);
        }
        let f: f64 = s.parse().map_err(|_| bad())?;
        if !f.is_finite() {
            return Err(bad());
        }
        #[allow(clippy::cast_possible_truncation)]
        Ok(Self((f * 1000.0).round() as i128))
    }
}

impl FromStr for Quantity {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self, Error> {
        Self::parse(s)
    }
}

impl fmt::Display for Quantity {
    /// Whole numbers print plain (`2`), fractions print milli (`250m`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0 % 1000 == 0 {
            write!(f, "{}", self.0 / 1000)
        } else {
            write!(f, "{}m", self.0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_parse_display() {
        assert_eq!(Quantity::parse("100m").unwrap().as_milli(), 100);
        assert_eq!(Quantity::parse("2").unwrap().as_milli(), 2000);
        assert_eq!(Quantity::parse("0.5").unwrap().as_milli(), 500);
        assert_eq!(Quantity::from_milli(250).to_string(), "250m");
        assert_eq!(Quantity::from_milli(2000).to_string(), "2");
        assert!(Quantity::parse("abc").is_err());
    }
}
