//! File copy between a pod and this machine: the `t` dialog (k9s "Transfer")
//! and `:cp` (k9s ask #658), over `k9rs_kube::ops::copy`. Esc cancels.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use k9rs_core::Gvr;
use k9rs_kube::AccessCache;
use k9rs_kube::ops::copy::{PodTarget, download, upload};
use k9rs_plugin::split_words;
use k9rs_tui::{DialogValue, FieldKind, FieldSpec, InputDialog, PickerDialog};
use kube::Client;
use serde_json::Value;

use crate::actions::Io;
use crate::logs::DEFAULT_CONTAINER;
use crate::pf::bytes;
use crate::shell::container_names;

const USAGE: &str =
    "usage: :cp [ns/]pod[:container]:/path <local>  or  :cp <local> [ns/]pod[:container]:/path";
const DOWNLOAD: &str = "download";
const UPLOAD: &str = "upload";

/// The cluster a copy runs against.
pub struct CopyEnv {
    /// API client.
    pub client: Client,
    /// RBAC cache.
    pub access: Arc<AccessCache>,
    /// `--readonly`.
    pub read_only: bool,
    /// Namespace for pods named without one.
    pub namespace: String,
}

/// A `[ns/]pod[:container]:/path` argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteSpec {
    /// Namespace, if given.
    pub ns: Option<String>,
    /// Pod name.
    pub pod: String,
    /// Container, if given.
    pub container: Option<String>,
    /// Absolute path in the container.
    pub path: String,
}

/// `None` if `arg` is a local path.
pub fn parse_remote(arg: &str) -> Option<RemoteSpec> {
    if arg.starts_with(['/', '.', '~']) {
        return None;
    }
    let at = arg.find(":/")?;
    let (head, path) = (&arg[..at], &arg[at + 1..]);
    let (ns, head) = match head.split_once('/') {
        Some((ns, rest)) => (Some(ns.to_owned()), rest),
        None => (None, head),
    };
    let (pod, container) = match head.split_once(':') {
        Some((p, c)) => (p, Some(c.to_owned())),
        None => (head, None),
    };
    (!pod.is_empty()).then(|| RemoteSpec {
        ns,
        pod: pod.to_owned(),
        container: container.filter(|c| !c.is_empty()),
        path: path.to_owned(),
    })
}

/// One copy to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transfer {
    /// From the container to this machine (else the other way).
    pub down: bool,
    /// The container side.
    pub remote: RemoteSpec,
    /// The local path as typed.
    pub local: String,
}

/// Parse the arguments of `:cp`.
pub fn parse_args(args: &str) -> Result<Transfer, String> {
    let words = split_words(args).ok_or(USAGE)?;
    let [from, to] = words.as_slice() else {
        return Err(USAGE.to_owned());
    };
    match (parse_remote(from), parse_remote(to)) {
        (Some(remote), None) => Ok(Transfer {
            down: true,
            remote,
            local: to.clone(),
        }),
        (None, Some(remote)) => Ok(Transfer {
            down: false,
            remote,
            local: from.clone(),
        }),
        _ => Err(USAGE.to_owned()),
    }
}

pub(crate) fn expand_home(path: &str) -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match (path.strip_prefix('~'), home) {
        (Some(""), Some(h)) => h,
        (Some(rest), Some(h)) if rest.starts_with('/') => {
            // Keeps a trailing `/`, which means "into this directory".
            PathBuf::from(format!("{}{rest}", h.display()))
        }
        _ => PathBuf::from(path),
    }
}

async fn get_pod(env: &CopyEnv, ns: &str, pod: &str) -> Result<Value, String> {
    let api: kube::Api<k8s_openapi::api::core::v1::Pod> =
        kube::Api::namespaced(env.client.clone(), ns);
    api.get(pod)
        .await
        .map(|p| serde_json::to_value(p).unwrap_or_default())
        .map_err(|e| format!("{ns}/{pod}: {e}"))
}

fn default_container(pod: &Value, names: &[String]) -> Option<String> {
    pod.pointer("/metadata/annotations")
        .and_then(|a| a.get(DEFAULT_CONTAINER))
        .and_then(Value::as_str)
        .filter(|d| names.iter().any(|n| n == d))
        .map(str::to_owned)
}

/// The form behind `t`; `selected` is the row of a container list.
pub async fn dialog(env: &CopyEnv, io: &Io, ns: &str, pod: &str, selected: Option<&str>) {
    let object = match get_pod(env, ns, pod).await {
        Ok(o) => o,
        Err(e) => return io.error(e),
    };
    let names = container_names(&object);
    let Some(first) = selected
        .map(str::to_owned)
        .or_else(|| default_container(&object, &names))
        .or_else(|| names.first().cloned())
    else {
        return io.error(format!("{ns}/{pod} has no containers"));
    };
    let directions = vec![DOWNLOAD.to_owned(), UPLOAD.to_owned()];
    let form = InputDialog::new(
        format!("Copy files: {ns}/{pod}"),
        vec![
            FieldSpec::new("direction", "Direction", FieldKind::Dropdown(directions))
                .default_value(DOWNLOAD),
            FieldSpec::new("container", "Container", FieldKind::Dropdown(names))
                .default_value(first),
            FieldSpec::new("remote", "Remote path", FieldKind::Text).required(),
            FieldSpec::new("local", "Local path", FieldKind::Text)
                .default_value(".")
                .required(),
        ],
    );
    let Some(v @ DialogValue::Fields(_)) = io.ask(form).await else {
        return;
    };
    let field = |n: &str| v.field(n).unwrap_or_default().to_owned();
    let transfer = Transfer {
        down: field("direction") == DOWNLOAD,
        remote: RemoteSpec {
            ns: Some(ns.to_owned()),
            pod: pod.to_owned(),
            container: Some(field("container")),
            path: field("remote"),
        },
        local: field("local"),
    };
    run(env, io, transfer).await;
}

/// Check, pick a container if needed, and copy with progress in the flash line.
pub async fn run(env: &CopyEnv, io: &Io, t: Transfer) {
    if env.read_only {
        return io.error("read-only mode: copying files is disabled");
    }
    let ns = t.remote.ns.clone().unwrap_or_else(|| env.namespace.clone());
    let pod = t.remote.pod.clone();
    let exec = Gvr::pods().with_resource("pods/exec");
    if !env.access.can_i("create", &exec, Some(&ns)).await {
        return io.error(format!(
            "not allowed: you cannot create pods/exec in namespace {ns}"
        ));
    }
    let container = if let Some(c) = t.remote.container.clone() {
        c
    } else {
        let object = match get_pod(env, &ns, &pod).await {
            Ok(o) => o,
            Err(e) => return io.error(e),
        };
        let mut names = container_names(&object);
        if let Some(d) = default_container(&object, &names) {
            d
        } else if names.len() < 2 {
            match names.pop() {
                Some(c) => c,
                None => return io.error(format!("{ns}/{pod} has no containers")),
            }
        } else {
            let picker = PickerDialog::new(format!("copy {ns}/{pod}"), names.clone());
            match io.ask(picker).await {
                Some(DialogValue::Picked(i)) if i < names.len() => names.swap_remove(i),
                _ => return,
            }
        }
    };
    let target = PodTarget { ns, pod, container };
    let local = expand_home(&t.local);
    let remote = format!(
        "{}/{}:{}:{}",
        target.ns, target.pod, target.container, t.remote.path
    );
    let what = if t.down {
        format!("{remote} → {}", local.display())
    } else {
        format!("{} → {remote}", local.display())
    };
    // Keys are held so that Esc means "cancel the copy".
    io.hold_keys();
    let done = Arc::new(AtomicU64::new(0));
    let copy = async {
        if t.down {
            download(&env.client, &target, &t.remote.path, &local, done.clone()).await
        } else {
            upload(&env.client, &target, &local, &t.remote.path, done.clone()).await
        }
    };
    tokio::pin!(copy);
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    loop {
        tokio::select! {
            res = &mut copy => {
                return match res {
                    Ok(s) => {
                        let skipped = match s.skipped.len() {
                            0 => String::new(),
                            n => format!("; skipped {n} link(s) or special file(s)"),
                        };
                        let links = match s.links {
                            0 => String::new(),
                            n => format!(" and {n} link(s)"),
                        };
                        io.status(format!(
                            "copied {} file(s){links}, {}: {what}{skipped}",
                            s.files,
                            bytes(s.bytes)
                        ));
                    }
                    Err(e) => io.error(format!("copy failed: {e}")),
                };
            }
            _ = tick.tick() => {
                if io.stale() {
                    return io.status(format!("copy cancelled: {what}"));
                }
                io.status(format!(
                    "copying {what}: {} (Esc cancels)",
                    bytes(done.load(Ordering::Relaxed))
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cp_arguments() {
        let t = parse_args("web:app:/var/log/x.log ./x.log").unwrap();
        assert!(t.down);
        assert_eq!(t.remote.pod, "web");
        assert_eq!(t.remote.container.as_deref(), Some("app"));
        assert_eq!(t.remote.path, "/var/log/x.log");
        assert_eq!(t.local, "./x.log");
        let t = parse_args("'/tmp/a b' prod/web:/tmp/").unwrap();
        assert!(!t.down);
        assert_eq!(t.remote.ns.as_deref(), Some("prod"));
        assert_eq!(t.remote.container, None);
        assert_eq!(t.local, "/tmp/a b");
        for bad in ["", "a b", "web:/a api:/b", "web:/a", "web:/a b c"] {
            assert!(parse_args(bad).is_err(), "{bad}");
        }
    }
}
