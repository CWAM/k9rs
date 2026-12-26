//! Ephemeral debug containers (`kubectl debug`, k9s asks #636 / #2097).
//!
//! An ephemeral container is added to a running pod through the
//! `pods/ephemeralcontainers` subresource; it cannot be removed again. The
//! [`DebugProfile`]s set the same `securityContext` as `kubectl debug
//! --profile` does for ephemeral containers.

use std::str::FromStr;
use std::time::Duration;

use k8s_openapi::api::core::v1::Pod;
use kube::Client;
use kube::api::{Api, Patch, PatchParams};
use serde_json::{Value, json};

use super::{OpError, rand_suffix};

/// The image a debug container runs when none is configured.
pub const DEFAULT_IMAGE: &str = "busybox:1.37";

/// `kubectl debug` security profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DebugProfile {
    /// Adds `SYS_PTRACE`.
    #[default]
    General,
    /// No extra privileges.
    Baseline,
    /// Meets the Pod Security `restricted` level.
    Restricted,
    /// Adds `NET_ADMIN` and `NET_RAW`.
    Netadmin,
    /// Privileged.
    Sysadmin,
}

impl DebugProfile {
    /// Every profile, in menu order.
    pub const ALL: [Self; 5] = [
        Self::General,
        Self::Baseline,
        Self::Restricted,
        Self::Netadmin,
        Self::Sysadmin,
    ];

    /// The name `kubectl` uses.
    pub fn name(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Baseline => "baseline",
            Self::Restricted => "restricted",
            Self::Netadmin => "netadmin",
            Self::Sysadmin => "sysadmin",
        }
    }

    /// The container's `securityContext`; `None` leaves it unset.
    pub fn security_context(self) -> Option<Value> {
        match self {
            Self::General => Some(json!({"capabilities": {"add": ["SYS_PTRACE"]}})),
            Self::Baseline => None,
            Self::Restricted => Some(json!({
                "allowPrivilegeEscalation": false,
                "capabilities": {"drop": ["ALL"]},
                "runAsNonRoot": true,
                "seccompProfile": {"type": "RuntimeDefault"},
            })),
            Self::Netadmin => Some(json!({"capabilities": {"add": ["NET_ADMIN", "NET_RAW"]}})),
            Self::Sysadmin => Some(json!({"privileged": true})),
        }
    }
}

impl FromStr for DebugProfile {
    type Err = OpError;

    fn from_str(s: &str) -> Result<Self, OpError> {
        Self::ALL
            .into_iter()
            .find(|p| p.name() == s)
            .ok_or_else(|| OpError::Invalid(format!("unknown debug profile {s:?}")))
    }
}

/// What to add to the pod.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugSpec {
    /// Container image.
    pub image: String,
    /// Container whose process namespace is shared (`targetContainerName`).
    pub target: Option<String>,
    /// Security profile.
    pub profile: DebugProfile,
}

/// The ephemeral container object for `spec`, named `name`. It has a TTY and
/// stdin, so the image's shell waits for someone to attach.
pub fn ephemeral_container(name: &str, spec: &DebugSpec) -> Value {
    let mut c = json!({
        "name": name,
        "image": spec.image,
        "stdin": true,
        "tty": true,
        "terminationMessagePolicy": "File",
    });
    if let Some(t) = &spec.target {
        c["targetContainerName"] = json!(t);
    }
    if let Some(sc) = spec.profile.security_context() {
        c["securityContext"] = sc;
    }
    c
}

/// Add a debug container to `ns/pod` and return its generated name.
pub async fn add_debug_container(
    client: &Client,
    ns: &str,
    pod: &str,
    spec: &DebugSpec,
) -> Result<String, OpError> {
    if spec.image.trim().is_empty() {
        return Err(OpError::Invalid("an image is required".into()));
    }
    let name = format!("debugger-{}", rand_suffix(5));
    let patch = json!({"spec": {"ephemeralContainers": [ephemeral_container(&name, spec)]}});
    let api: Api<Pod> = Api::namespaced(client.clone(), ns);
    api.patch_subresource(
        "ephemeralcontainers",
        pod,
        &PatchParams::default(),
        &Patch::Strategic(patch),
    )
    .await
    .map_err(|e| OpError::from_kube(e, &format!("pods {ns}/{pod} ephemeralcontainers")))?;
    Ok(name)
}

/// Waiting reasons that will not go away by waiting.
const FATAL: [&str; 4] = [
    "InvalidImageName",
    "CreateContainerConfigError",
    "CreateContainerError",
    "RunContainerError",
];

/// Where ephemeral container `name` of `pod` stands: `Ok(true)` running,
/// `Ok(false)` still starting (with why in `waiting`).
fn state_of(pod: &Value, name: &str, waiting: &mut String) -> Result<bool, OpError> {
    let Some(state) = pod
        .pointer("/status/ephemeralContainerStatuses")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|s| s["name"] == name)
        .map(|s| &s["state"])
    else {
        return Ok(false);
    };
    if state.get("running").is_some() {
        return Ok(true);
    }
    if let Some(t) = state.get("terminated") {
        return Err(OpError::Precondition(format!(
            "debug container {name} terminated: {} (exit code {})",
            t["reason"].as_str().unwrap_or("unknown"),
            t["exitCode"].as_i64().unwrap_or_default()
        )));
    }
    if let Some(reason) = state.pointer("/waiting/reason").and_then(Value::as_str) {
        let message = state["waiting"]["message"].as_str().unwrap_or_default();
        format!("{reason} {message}").trim().clone_into(waiting);
        if FATAL.contains(&reason) {
            return Err(OpError::Precondition(format!(
                "debug container {name}: {waiting}"
            )));
        }
    }
    Ok(false)
}

/// Poll until ephemeral container `name` is running.
pub async fn wait_running(
    client: &Client,
    ns: &str,
    pod: &str,
    name: &str,
    timeout: Duration,
) -> Result<(), OpError> {
    let api: Api<Pod> = Api::namespaced(client.clone(), ns);
    let mut waiting = String::new();
    let poll = async {
        loop {
            let object = api
                .get(pod)
                .await
                .map_err(|e| OpError::from_kube(e, &format!("pods {ns}/{pod}")))?;
            let object = serde_json::to_value(object).unwrap_or_default();
            if state_of(&object, name, &mut waiting)? {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    };
    let res = tokio::time::timeout(timeout, poll).await;
    res.unwrap_or_else(|_| {
        Err(OpError::Timeout {
            what: format!("starting debug container {name} {waiting}"),
            after: timeout,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_set_kubectl_security_contexts() {
        use DebugProfile as P;
        let sc = |p: P| p.security_context().unwrap_or(Value::Null);
        assert_eq!(sc(P::General)["capabilities"]["add"], json!(["SYS_PTRACE"]));
        assert_eq!(P::Baseline.security_context(), None);
        let r = sc(P::Restricted);
        assert_eq!(r["runAsNonRoot"], true);
        assert_eq!(r["allowPrivilegeEscalation"], false);
        assert_eq!(r["capabilities"]["drop"], json!(["ALL"]));
        assert_eq!(r["seccompProfile"]["type"], "RuntimeDefault");
        assert_eq!(
            sc(P::Netadmin)["capabilities"]["add"],
            json!(["NET_ADMIN", "NET_RAW"])
        );
        assert_eq!(sc(P::Sysadmin), json!({"privileged": true}));
        for p in P::ALL {
            assert_eq!(p.name().parse::<P>().ok(), Some(p));
        }
        assert!("root".parse::<P>().is_err());

        // The ephemeral container targets the process namespace and has a TTY.
        let spec = DebugSpec {
            image: DEFAULT_IMAGE.into(),
            target: Some("app".into()),
            profile: P::Baseline,
        };
        let c = ephemeral_container("dbg", &spec);
        assert_eq!(c["targetContainerName"], "app");
        assert_eq!(
            (c["stdin"].clone(), c["tty"].clone()),
            (json!(true), json!(true))
        );
        assert!(c.get("securityContext").is_none());
    }

    #[test]
    fn container_states() {
        let pod = |state: Value| json!({"status": {"ephemeralContainerStatuses": [{"name": "d", "state": state}]}});
        let mut why = String::new();
        assert!(!state_of(&json!({}), "d", &mut why).unwrap());
        assert!(state_of(&pod(json!({"running": {}})), "d", &mut why).unwrap());
        let pulling = pod(json!({"waiting": {"reason": "ErrImagePull"}}));
        assert!(!state_of(&pulling, "d", &mut why).unwrap());
        assert_eq!(why, "ErrImagePull");
        let bad = pod(json!({"waiting": {"reason": "InvalidImageName"}}));
        assert!(state_of(&bad, "d", &mut why).is_err());
        assert!(state_of(&pod(json!({"terminated": {"exitCode": 1}})), "d", &mut why).is_err());
    }
}
