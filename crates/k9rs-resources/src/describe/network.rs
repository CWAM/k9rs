//! Services and ingresses.

use serde_json::Value;

use super::Cx;
use super::generic::{annotations, head, labels, name};
use super::writer::*;
use crate::funcs::util::map_to_str;

/// `ip:port` of every ready endpoint serving the port called `port_name`, in
/// the slices of `service` (of any, without one); `<unknown>` when the slices
/// could not be read.
fn endpoints(cx: &Cx<'_>, service: Option<&str>, port_name: &str) -> String {
    let Some(slices) = &cx.related.endpoint_slices else {
        return "<unknown>".to_owned();
    };
    let mut out = Vec::new();
    let of_service = |s: &&Value| {
        service.is_none_or(|name| {
            s.pointer("/metadata/labels/kubernetes.io~1service-name")
                .and_then(Value::as_str)
                == Some(name)
        })
    };
    for slice in slices.iter().filter(of_service) {
        let ports = arr_at(slice, "/ports")
            .iter()
            .filter(|p| field_str(p, "name") == port_name);
        for port in ports {
            let number = i64_at(port, "/port");
            for e in arr_at(slice, "/endpoints") {
                let ready = e.pointer("/conditions/ready").and_then(Value::as_bool);
                if ready == Some(false) {
                    continue;
                }
                out.extend(
                    arr_at(e, "/addresses")
                        .iter()
                        .map(|a| format!("{}:{number}", scalar(a))),
                );
            }
        }
    }
    if out.is_empty() {
        NONE.to_owned()
    } else {
        out.join(",")
    }
}

fn ingress_addresses(obj: &Value) -> String {
    arr_at(obj, "/status/loadBalancer/ingress")
        .iter()
        .map(|i| or(i, "/ip", str_at(i, "/hostname")))
        .collect::<Vec<_>>()
        .join(",")
}

pub(super) fn service(cx: &Cx<'_>, out: &mut Out) {
    let o = cx.obj;
    head(cx, out);
    let selector = map_to_str(o.pointer("/spec/selector"));
    out.field(
        0,
        "Selector",
        if selector.is_empty() {
            NONE
        } else {
            selector.as_str()
        },
    );
    out.field(0, "Type", or(o, "/spec/type", "ClusterIP"));
    out.opt(0, "IP Family Policy", str_at(o, "/spec/ipFamilyPolicy"));
    out.opt(0, "IP Families", &joined(o, "/spec/ipFamilies", ","));
    out.field(0, "IP", or(o, "/spec/clusterIP", NONE));
    out.opt(0, "IPs", &joined(o, "/spec/clusterIPs", ","));
    out.opt(0, "External IPs", &joined(o, "/spec/externalIPs", ","));
    out.opt(0, "External Name", str_at(o, "/spec/externalName"));
    out.opt(0, "LoadBalancer Ingress", &ingress_addresses(o));
    for p in arr_at(o, "/spec/ports") {
        let port_name = field_str(p, "name");
        let shown = if port_name.is_empty() {
            "<unset>"
        } else {
            port_name
        };
        let proto = or(p, "/protocol", "TCP");
        let port = or(p, "/port", "0");
        out.field(0, "Port", format!("{shown}  {port}/{proto}"));
        out.field(
            0,
            "TargetPort",
            format!("{}/{proto}", or(p, "/targetPort", &port)),
        );
        if let Some(node_port) = at(p, "/nodePort") {
            out.field(0, "NodePort", format!("{shown}  {node_port}/{proto}"));
        }
        out.field(0, "Endpoints", endpoints(cx, None, port_name));
    }
    out.field(
        0,
        "Session Affinity",
        or(o, "/spec/sessionAffinity", "None"),
    );
    out.opt(
        0,
        "External Traffic Policy",
        str_at(o, "/spec/externalTrafficPolicy"),
    );
    out.opt(
        0,
        "Internal Traffic Policy",
        str_at(o, "/spec/internalTrafficPolicy"),
    );
}

/// `service:port` or `Kind/name` of an ingress backend.
fn backend(b: &Value) -> String {
    if let Some(s) = b.get("service") {
        let port = at(s, "/port/number").unwrap_or_else(|| str_at(s, "/port/name").to_owned());
        format!("{}:{port}", field_str(s, "name"))
    } else if let Some(r) = b.get("resource") {
        format!("{}/{}", field_str(r, "kind"), field_str(r, "name"))
    } else {
        "<default>".to_owned()
    }
}

/// [`backend`] followed, for a service, by where it leads: `web:80
/// (10.0.0.7:8080)`, as `kubectl` writes it.
fn backend_with_endpoints(cx: &Cx<'_>, b: &Value) -> String {
    let shown = backend(b);
    let (Some(to), Some(services)) = (b.get("service"), &cx.related.services) else {
        return shown;
    };
    let name = field_str(to, "name");
    let Some(service) = services
        .iter()
        .find(|s| str_at(s, "/metadata/name") == name)
    else {
        return format!("{shown} (<error: services \"{name}\" not found>)");
    };
    let wanted = |p: &&Value| match at(to, "/port/number") {
        Some(number) => at(p, "/port") == Some(number),
        None => field_str(p, "name") == str_at(to, "/port/name"),
    };
    match arr_at(service, "/spec/ports").iter().find(wanted) {
        Some(port) => format!(
            "{shown} ({})",
            endpoints(cx, Some(name), field_str(port, "name"))
        ),
        None => format!("{shown} (<error: the service has no such port>)"),
    }
}

pub(super) fn ingress(cx: &Cx<'_>, out: &mut Out) {
    let o = cx.obj;
    name(cx, out);
    labels(cx, out);
    out.field(0, "Address", ingress_addresses(o));
    out.field(0, "Ingress Class", or(o, "/spec/ingressClassName", NONE));
    out.field(
        0,
        "Default backend",
        o.pointer("/spec/defaultBackend")
            .map_or_else(|| "<default>".to_owned(), |b| backend_with_endpoints(cx, b)),
    );
    let tls = arr_at(o, "/spec/tls");
    if !tls.is_empty() {
        out.header(0, "TLS:");
        for t in tls {
            let secret = or(t, "/secretName", "SNI routes");
            out.header(
                1,
                &format!("{secret} terminates {}", joined(t, "/hosts", ",")),
            );
        }
    }
    let mut rows = Vec::new();
    for rule in arr_at(o, "/spec/rules") {
        let host = or(rule, "/host", "*");
        rows.push(vec![host, String::new(), String::new()]);
        for p in arr_at(rule, "/http/paths") {
            rows.push(vec![
                String::new(),
                str_at(p, "/path").to_owned(),
                p.get("backend")
                    .map(|b| backend_with_endpoints(cx, b))
                    .unwrap_or_default(),
            ]);
        }
    }
    out.header(0, "Rules:");
    out.table(1, &["Host", "Path", "Backends"], &rows);
    annotations(0, o.get("metadata"), out);
}
