//! Set image.

use k9rs_kube::ops;
use k9rs_tui::{FieldKind, FieldSpec, InputDialog};
use serde_json::Value;

use super::{Io, Target, ViewCtx};

/// `(container name, image)` of every container of a pod or workload.
pub fn containers_of(obj: &Value) -> Vec<(String, String)> {
    let spec = [
        "/spec",
        "/spec/template/spec",
        "/spec/jobTemplate/spec/template/spec",
    ]
    .iter()
    .find_map(|p| obj.pointer(&format!("{p}/containers")).map(|_| *p))
    .unwrap_or("/spec");
    let mut out = Vec::new();
    for key in ["initContainers", "containers"] {
        if let Some(cs) = obj
            .pointer(&format!("{spec}/{key}"))
            .and_then(Value::as_array)
        {
            for c in cs {
                let name = c.get("name").and_then(Value::as_str).unwrap_or_default();
                let image = c.get("image").and_then(Value::as_str).unwrap_or_default();
                out.push((name.to_owned(), image.to_owned()));
            }
        }
    }
    out
}

pub(super) async fn set_image(ctx: &ViewCtx, io: &Io, t: &Target) {
    let obj = match ctx.object(t.ns.as_deref(), &t.name).await {
        Ok(o) => o,
        Err(e) => return io.error(e),
    };
    let cs = containers_of(&obj);
    let Some((first_name, first_image)) = cs.first().cloned() else {
        return io.error("no containers found");
    };
    let _ = first_name;
    let form = InputDialog::new(
        format!("Set image of {}", t.label()),
        vec![
            FieldSpec::new(
                "container",
                "Container",
                FieldKind::Dropdown(cs.iter().map(|(n, _)| n.clone()).collect()),
            ),
            FieldSpec::new("image", "Image", FieldKind::Text)
                .default_value(first_image)
                .required(),
        ],
    )
    .with_lines(
        cs.iter()
            .map(|(n, i)| format!("{n}: {i}"))
            .collect::<Vec<_>>(),
    );
    let Some(v) = io.ask(form).await else { return };
    let (Some(c), Some(image)) = (v.field("container"), v.field("image")) else {
        return;
    };
    if !io.writable(ctx.read_only, "set image") {
        return;
    }
    let r = ops::set_image(&ctx.client, &ctx.gvr, t.ns.as_deref(), &t.name, c, image).await;
    io.report(&r);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn containers_found_in_pods_workloads_and_cronjobs() {
        let pod = serde_json::json!({"spec":{"containers":[{"name":"a","image":"x:1"}]}});
        assert_eq!(containers_of(&pod), [("a".into(), "x:1".into())]);
        let dep = serde_json::json!({"spec":{"template":{"spec":{
            "initContainers":[{"name":"i","image":"b"}],"containers":[{"name":"m","image":"c"}]}}}});
        assert_eq!(
            containers_of(&dep),
            [("i".into(), "b".into()), ("m".into(), "c".into())]
        );
        let cj = serde_json::json!({"spec":{"jobTemplate":{"spec":{"template":{"spec":{
            "containers":[{"name":"j","image":"d"}]}}}}}});
        assert_eq!(containers_of(&cj), [("j".into(), "d".into())]);
    }
}
