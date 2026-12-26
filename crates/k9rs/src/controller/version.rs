//! The supported Kubernetes versions (ADR-0010) and the warning outside them.

use k9rs_core::Action;

use super::AppController;

/// The oldest and newest supported minor versions of Kubernetes 1. Move them
/// with `k8s-openapi`; README and ADR-0010 name the same range.
const SUPPORTED: (u32, u32) = (32, 37);

/// The warning for a server at `major.minor`, if it is outside [`SUPPORTED`].
/// Versions that cannot be read are not warned about.
fn warning(major: &str, minor: &str) -> Option<String> {
    let digits = |s: &str| {
        // Providers report minors such as `29+`.
        s.trim_end_matches(|c: char| !c.is_ascii_digit())
            .parse::<u32>()
            .ok()
    };
    let (major, minor) = (digits(major)?, digits(minor)?);
    let (oldest, newest) = SUPPORTED;
    let age = match (major, minor) {
        (1, m) if m < oldest => "older",
        (1, m) if m <= newest => return None,
        _ => "newer",
    };
    Some(format!(
        "cluster {major}.{minor} is {age} than the supported range 1.{oldest}-1.{newest}"
    ))
}

impl AppController {
    /// Say once, after connecting, that the server is outside the range.
    pub(super) fn warn_unsupported_version(&self) {
        let text = self
            .live
            .as_ref()
            .and_then(|l| l.session.server_version())
            .and_then(|v| warning(&v.major, &v.minor));
        if let Some(text) = text {
            self.act(Action::Status(text));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_versions_outside_the_range_warn() {
        for minor in ["32", "35+", "37", "x"] {
            assert_eq!(warning("1", minor), None, "{minor}");
        }
        let old = warning("1", "29+").unwrap_or_default();
        assert!(old.contains("1.29 is older"), "{old}");
        let new = warning("1", "38").unwrap_or_default();
        assert!(new.contains("1.38 is newer"), "{new}");
    }
}
