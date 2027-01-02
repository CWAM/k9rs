//! Helpers shared by the end-to-end tests in `tests/`.
//!
//! The tests only run when `cargo xtask e2e` (or `cargo xtask bench`) points them at a
//! throwaway cluster through [`E2E_ENV`] / [`BENCH_ENV`]. When the variable is unset every
//! test prints a note and returns, so `cargo test --workspace` stays offline and green.

pub mod compare;
#[cfg(unix)]
pub mod pty;
#[cfg(unix)]
pub mod scale;

use std::path::PathBuf;
use std::time::Duration;

use k9rs_core::{ConnState, WatchEvent};
use k9rs_kube::SharedSubscription;
use kube::Client;
use kube::config::{AuthInfo, Config, KubeConfigOptions, Kubeconfig};
use serde_json::Value;

/// Kubeconfig of the e2e cluster (set by `cargo xtask e2e`).
pub const E2E_ENV: &str = "K9RS_E2E_KUBECONFIG";
/// Kubeconfig of the KWOK benchmark cluster (set by `cargo xtask bench`).
pub const BENCH_ENV: &str = "K9RS_BENCH_KUBECONFIG";
/// Namespace holding the fixtures from `tests/e2e/fixtures`.
pub const NS: &str = "k9rs-e2e";
/// Generous default for anything that waits on a real cluster.
pub const TIMEOUT: Duration = Duration::from_mins(1);

/// Path from the environment variable `var`, if set and non-empty.
pub fn kubeconfig_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Kube client for the e2e cluster, or `None` (after printing a skip note) when
/// [`E2E_ENV`] is unset.
///
/// # Panics
/// Panics with a descriptive message when the variable is set but the kubeconfig is unusable.
pub async fn e2e_client() -> Option<Client> {
    client_for_env(E2E_ENV).await
}

/// Like [`e2e_client`] for an arbitrary variable name.
///
/// # Panics
/// Panics when the variable is set but the kubeconfig cannot be loaded.
pub async fn client_for_env(var: &str) -> Option<Client> {
    let Some(path) = kubeconfig_path(var) else {
        eprintln!("SKIP: {var} is not set (run `cargo xtask e2e` / `cargo xtask bench`)");
        return None;
    };
    Some(
        client_from_file(&path, None)
            .await
            .unwrap_or_else(|e| panic!("{var}={}: {e}", path.display())),
    )
}

/// Build a client from a kubeconfig file. With `token`, the server and CA come from the file
/// but authentication is replaced by that bearer token (used for RBAC tests).
pub async fn client_from_file(
    path: &std::path::Path,
    token: Option<&str>,
) -> Result<Client, String> {
    let kc = Kubeconfig::read_from(path).map_err(|e| format!("cannot read kubeconfig: {e}"))?;
    let mut config = Config::from_custom_kubeconfig(kc, &KubeConfigOptions::default())
        .await
        .map_err(|e| format!("invalid kubeconfig: {e}"))?;
    if let Some(token) = token {
        config.auth_info =
            serde_json::from_value::<AuthInfo>(serde_json::json!({ "token": token }))
                .map_err(|e| format!("cannot build token auth: {e}"))?;
    }
    Client::try_from(config).map_err(|e| format!("cannot build client: {e}"))
}

/// `metadata.name` of a raw object.
pub fn name_of(obj: &Value) -> Option<&str> {
    obj.pointer("/metadata/name").and_then(Value::as_str)
}

/// Result of waiting for an initial list.
#[derive(Debug, Default)]
pub struct Snapshot {
    /// Objects delivered between `Init` and `InitDone`.
    pub objects: Vec<Value>,
    /// Whether a `Reconnecting` status was seen before the list completed.
    pub saw_reconnecting: bool,
}

impl Snapshot {
    /// Sorted object names.
    pub fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .objects
            .iter()
            .filter_map(|o| name_of(o).map(str::to_owned))
            .collect();
        v.sort();
        v
    }
}

/// Drain `sub` until the first `InitDone`.
///
/// # Errors
/// A descriptive message on timeout, closed stream or `Failed`/`Forbidden` status. The message includes the
/// events seen so far to ease debugging.
pub async fn initial_snapshot(
    sub: &mut SharedSubscription,
    timeout: Duration,
) -> Result<Snapshot, String> {
    let mut snap = Snapshot::default();
    let mut seen = Vec::new();
    let fut = async {
        loop {
            match sub.recv().await {
                Some(WatchEvent::InitApply(o)) => snap.objects.push(o),
                Some(WatchEvent::InitDone) => return Ok(()),
                Some(WatchEvent::Init) => snap.objects.clear(),
                Some(WatchEvent::Status(ConnState::Failed(m))) => {
                    return Err(format!("failed: {m}"));
                }
                Some(WatchEvent::Status(ConnState::Forbidden(m))) => {
                    return Err(format!("forbidden: {m}"));
                }
                Some(WatchEvent::Status(s)) => {
                    if matches!(s, ConnState::Reconnecting { .. }) {
                        snap.saw_reconnecting = true;
                    }
                    seen.push(format!("{s:?}"));
                }
                Some(other) => seen.push(format!("{other:?}")),
                None => return Err("subscription closed".into()),
            }
        }
    };
    match tokio::time::timeout(timeout, fut).await {
        Ok(Ok(())) => Ok(snap),
        Ok(Err(e)) => Err(format!("{e}; other events: {seen:?}")),
        Err(_) => Err(format!(
            "no InitDone within {timeout:?}; {} objects so far; other events: {seen:?}",
            snap.objects.len()
        )),
    }
}

/// Wait for the first event satisfying `pred`.
///
/// # Errors
/// A message naming `what` on timeout or when the stream closes.
pub async fn next_matching(
    sub: &mut SharedSubscription,
    timeout: Duration,
    what: &str,
    mut pred: impl FnMut(&WatchEvent) -> bool,
) -> Result<WatchEvent, String> {
    let fut = async {
        while let Some(ev) = sub.recv().await {
            if pred(&ev) {
                return Ok(ev);
            }
        }
        Err(format!("subscription closed while waiting for {what}"))
    };
    tokio::time::timeout(timeout, fut)
        .await
        .unwrap_or_else(|_| Err(format!("timed out after {timeout:?} waiting for {what}")))
}

/// Resident set size of this process in KiB: `/proc/self/status` on Linux, `ps` elsewhere.
pub fn rss_kib() -> Option<u64> {
    rss_kib_of(std::process::id())
}

/// Resident set size of process `pid` in KiB: `VmRSS` of `/proc/<pid>/status` on
/// Linux, `ps -o rss=` elsewhere (macOS counts shared pages differently).
pub fn rss_kib_of(pid: u32) -> Option<u64> {
    if let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) {
        return parse_vm_rss(&status);
    }
    ps_field(pid, "rss=")?.parse().ok()
}

/// CPU time (user + system) process `pid` has used so far, in seconds:
/// `/proc/<pid>/stat` on Linux (at the usual 100 ticks a second), `ps -o time=`
/// elsewhere (to 10 ms).
pub fn cpu_secs_of(pid: u32) -> Option<f64> {
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        #[expect(
            clippy::cast_precision_loss,
            reason = "ticks of one process fit an f64 exactly"
        )]
        return compare::parse_proc_stat_ticks(&stat).map(|t| t as f64 / 100.0);
    }
    compare::parse_ps_time(&ps_field(pid, "time=")?)
}

/// One `ps -o <field> -p <pid>` value, trimmed.
fn ps_field(pid: u32, field: &str) -> Option<String> {
    let out = std::process::Command::new("ps")
        .args(["-o", field, "-p", &pid.to_string()])
        .output()
        .ok()?;
    let v = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !v.is_empty()).then_some(v)
}

/// SHA-256 of the file at `path`, in lower-case hex.
pub fn sha256_file(path: &std::path::Path) -> std::io::Result<String> {
    use sha2::Digest as _;
    use std::fmt::Write as _;
    let mut hasher = sha2::Sha256::new();
    let mut file = std::fs::File::open(path)?;
    std::io::copy(&mut file, &mut hasher)?;
    Ok(hasher
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        }))
}

/// Extract `VmRSS` (KiB) from the text of `/proc/<pid>/status`.
pub fn parse_vm_rss(status: &str) -> Option<u64> {
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|n| n.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_vm_rss() {
        let s = "Name:\tx\nVmPeak:\t 1 kB\nVmRSS:\t  12345 kB\nThreads:\t1\n";
        assert_eq!(parse_vm_rss(s), Some(12345));
        assert_eq!(parse_vm_rss("nothing"), None);
    }

    #[test]
    fn names_are_sorted() {
        let snap = Snapshot {
            objects: vec![
                json!({"metadata": {"name": "b"}}),
                json!({"metadata": {"name": "a"}}),
                json!({"kind": "nameless"}),
            ],
            saw_reconnecting: false,
        };
        assert_eq!(snap.names(), ["a", "b"]);
    }

    #[test]
    fn samples_this_process() {
        assert!(rss_kib().is_some_and(|k| k > 0));
        assert!(cpu_secs_of(std::process::id()).is_some_and(|s| s >= 0.0));
    }

    #[test]
    fn hashes_files() {
        let f = std::env::temp_dir().join(format!("k9rs-e2e-sha-{}", std::process::id()));
        std::fs::write(&f, b"abc").expect("write");
        let hash = sha256_file(&f);
        let _ = std::fs::remove_file(&f);
        assert_eq!(
            hash.expect("hash"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn empty_env_var_is_unset() {
        assert!(kubeconfig_path("K9RS_DEFINITELY_NOT_SET_XYZ").is_none());
    }
}
