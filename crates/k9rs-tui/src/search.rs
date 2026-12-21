//! Tiny smart-case substring search shared by the table and detail views.
//!
//! Smart case matches k9rs-filter's rule: insensitive unless the needle has an
//! upper-case letter. Case folding is ASCII-only so byte offsets stay valid.
// TODO(phase-1): take match ranges from `k9rs-filter` once it exposes them.

use std::ops::Range;

/// All non-overlapping byte ranges of `needle` in `hay`.
pub fn find_all(hay: &str, needle: &str) -> Vec<Range<usize>> {
    if needle.is_empty() {
        return Vec::new();
    }
    let insensitive = !needle.chars().any(char::is_uppercase);
    let (h, n) = if insensitive {
        (hay.to_ascii_lowercase(), needle.to_ascii_lowercase())
    } else {
        (hay.to_owned(), needle.to_owned())
    };
    h.match_indices(&n).map(|(i, m)| i..i + m.len()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smart_case() {
        assert_eq!(find_all("Nginx nginx", "nginx"), vec![0..5, 6..11]);
        assert_eq!(find_all("Nginx nginx", "Nginx"), vec![0..5]);
        assert!(find_all("abc", "").is_empty());
    }
}
