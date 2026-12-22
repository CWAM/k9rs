//! `shift-d` on a pod or container: add an ephemeral debug container and attach
//! to it (`kubectl debug`; k9s asks #636 / #2097).

use std::path::Path;
use std::time::Duration;

use k9rs_core::Gvr;
use k9rs_kube::ops::debug::{
    DEFAULT_IMAGE, DebugProfile, DebugSpec, add_debug_container, wait_running,
};
use k9rs_tui::{DialogValue, FieldKind, FieldSpec, InputDialog};
use serde_json::Value;

use crate::actions::{Io, Runtime, ViewCtx};
use crate::logs::DEFAULT_CONTAINER;
use crate::shell;

const NO_TARGET: &str = "(none)";
const START_TIMEOUT: Duration = Duration::from_secs(90);

/// `k9rs.debug.image` of `<config_dir>/config.yaml`, else [`DEFAULT_IMAGE`].
// TODO(phase-3): read this through `k9rs-config` once `K9rsSection` has a
// `debug` section (until then the loader warns about an unknown field).
pub fn configured_image(config_dir: Option<&Path>) -> String {
    config_dir
        .and_then(|d| std::fs::read_to_string(d.join("config.yaml")).ok())
        .and_then(|t| serde_saphyr::from_str::<Value>(&t).ok())
        .and_then(|v| {
            v.pointer("/k9rs/debug/image")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| DEFAULT_IMAGE.to_owned())
}

/// The target offered first: the selected container, the pod's default one,
/// else its first.
fn default_target(pod: &Value, names: &[String], selected: Option<&str>) -> String {
    let annotated = pod
        .pointer("/metadata/annotations")
        .and_then(|a| a.get(DEFAULT_CONTAINER))
        .and_then(Value::as_str);
    [selected, annotated]
        .into_iter()
        .flatten()
        .find(|c| names.iter().any(|n| n == c))
        .map(str::to_owned)
        .or_else(|| names.first().cloned())
        .unwrap_or_else(|| NO_TARGET.to_owned())
}

/// The names of the regular containers (a debug container can target these).
fn targets(pod: &Value) -> Vec<String> {
    pod.pointer("/spec/containers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| c.get("name").and_then(Value::as_str))
        .map(str::to_owned)
        .collect()
}

async fn may(ctx: &ViewCtx, io: &Io, verb: &str, subresource: &str, ns: &str) -> bool {
    let gvr = Gvr::pods().with_resource(subresource);
    let ok = ctx.access.can_i(verb, &gvr, Some(ns)).await;
    if !ok {
        io.error(format!(
            "not allowed: you cannot {verb} {subresource} in namespace {ns}"
        ));
    }
    ok
}

/// The whole flow for `ns/pod`; `selected` is the row of a container list.
pub async fn open(
    ctx: &ViewCtx,
    rt: &Runtime,
    io: &Io,
    ns: &str,
    pod: &str,
    selected: Option<&str>,
) {
    if ctx.read_only {
        return io.error("read-only mode: debug is disabled");
    }
    let label = format!("{ns}/{pod}");
    let api: kube::Api<k8s_openapi::api::core::v1::Pod> =
        kube::Api::namespaced(ctx.client.clone(), ns);
    let object = match api.get(pod).await {
        Ok(p) => serde_json::to_value(p).unwrap_or_default(),
        Err(e) => return io.error(format!("{label}: {e}")),
    };
    if object.pointer("/status/phase").and_then(Value::as_str) != Some("Running") {
        return io.error(format!("{label} is not running"));
    }
    // Both checked up front: an ephemeral container cannot be removed again.
    if !may(ctx, io, "patch", "pods/ephemeralcontainers", ns).await
        || !may(ctx, io, "create", "pods/attach", ns).await
    {
        return;
    }
    let names = targets(&object);
    let target = default_target(&object, &names, selected);
    let mut choices = names;
    choices.push(NO_TARGET.to_owned());
    let profiles = DebugProfile::ALL.map(|p| p.name().to_owned()).to_vec();
    let form = InputDialog::new(
        format!("Debug {label}"),
        vec![
            FieldSpec::new("image", "Image", FieldKind::Text)
                .default_value(configured_image(ctx.exec.config_dir.as_deref()))
                .required(),
            FieldSpec::new("target", "Target container", FieldKind::Dropdown(choices))
                .default_value(target),
            FieldSpec::new("profile", "Profile", FieldKind::Dropdown(profiles))
                .default_value(DebugProfile::default().name()),
        ],
    )
    .with_lines(vec![
        "Adds an ephemeral container; it stays until the pod is deleted.".into(),
    ]);
    let Some(answer @ DialogValue::Fields(_)) = io.ask(form).await else {
        return;
    };
    let spec = DebugSpec {
        image: answer.field("image").unwrap_or_default().trim().to_owned(),
        target: answer
            .field("target")
            .filter(|t| *t != NO_TARGET)
            .map(str::to_owned),
        profile: answer
            .field("profile")
            .and_then(|p| p.parse().ok())
            .unwrap_or_default(),
    };
    // Esc stops waiting and does not attach.
    io.hold_keys();
    let name = match add_debug_container(&ctx.client, ns, pod, &spec).await {
        Ok(n) => n,
        Err(e) => return io.error(e.to_string()),
    };
    let wait = wait_running(&ctx.client, ns, pod, &name, START_TIMEOUT);
    tokio::pin!(wait);
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    let started = tokio::time::Instant::now();
    loop {
        tokio::select! {
            res = &mut wait => match res {
                Ok(()) => break,
                Err(e) => return io.error(e.to_string()),
            },
            _ = tick.tick() => {
                if io.stale() {
                    return io.status(format!("not attaching; {name} stays in {label}"));
                }
                let secs = started.elapsed().as_secs();
                io.status(format!("starting debug container {name}… {secs}s"));
            }
        }
    }
    shell::attach_container(ctx, rt, io, ns, pod, name.clone()).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn image_comes_from_the_config_file() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(configured_image(Some(dir.path())), DEFAULT_IMAGE);
        std::fs::write(
            dir.path().join("config.yaml"),
            "k9rs:\n  debug:\n    image: alpine:3\n",
        )
        .unwrap();
        assert_eq!(configured_image(Some(dir.path())), "alpine:3");
    }

    #[test]
    fn target_defaults_to_the_selection_then_the_annotation() {
        let pod = json!({
            "metadata": {"annotations": {DEFAULT_CONTAINER: "b"}},
            "spec": {"containers": [{"name": "a"}, {"name": "b"}]},
        });
        let names = targets(&pod);
        assert_eq!(default_target(&pod, &names, Some("a")), "a");
        assert_eq!(default_target(&pod, &names, None), "b");
        assert_eq!(default_target(&json!({}), &names, Some("gone")), "a");
    }
}
