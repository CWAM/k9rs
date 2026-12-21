//! Mutations via the `helm` binary.
//!
//! Native rollback/uninstall would mean re-implementing Helm's apply, hooks and
//! wait logic, so this is a documented exception to ADR-0004: when `helm` is on
//! `PATH` the binary builds an argv with [`helm_cli_argv`] and runs it (with
//! confirmation). When it is absent the actions should be hidden/disabled.

use std::path::Path;

/// A mutating Helm action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelmAction {
    /// `helm rollback <release> <rev>`.
    Rollback {
        /// Target revision.
        rev: u32,
    },
    /// `helm uninstall <release>`.
    Uninstall,
}

/// Build the argv (including the leading `helm`) for `action`, pinned to the
/// namespace, context and kubeconfig k9rs is currently using.
pub fn helm_cli_argv(
    action: &HelmAction,
    release: &str,
    ns: &str,
    kube_context: Option<&str>,
    kubeconfig: Option<&Path>,
) -> Vec<String> {
    let mut v = vec!["helm".to_owned()];
    match action {
        HelmAction::Rollback { rev } => {
            v.extend(["rollback".into(), release.into(), rev.to_string()]);
        }
        HelmAction::Uninstall => v.extend(["uninstall".into(), release.into()]),
    }
    v.extend(["--namespace".into(), ns.into()]);
    if let Some(c) = kube_context {
        v.extend(["--kube-context".into(), c.into()]);
    }
    if let Some(k) = kubeconfig {
        v.extend(["--kubeconfig".into(), k.to_string_lossy().into_owned()]);
    }
    v
}

/// `true` when an executable named `helm` is on `PATH`.
pub fn helm_available() -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|d| {
        let exe = d.join(if cfg!(windows) { "helm.exe" } else { "helm" });
        exe.is_file()
    })
}
