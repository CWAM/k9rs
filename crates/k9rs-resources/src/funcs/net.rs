//! Networking kinds: services, ingresses, endpoints, endpoint slices, network policies.

use k9rs_core::CellValue;
use serde_json::Value;

use super::util::{NONE, arr_at, field_str, i64_at, selector_str, str_at, text};
use super::{CellFn, Ctx};

fn strings(v: &[Value], key: &str) -> Vec<String> {
    v.iter()
        .filter_map(|e| e.get(key))
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn svc_cluster_ip(c: &Ctx<'_>) -> CellValue {
    let ip = str_at(c.obj, "/spec/clusterIP");
    text(if ip == "None" { "" } else { ip })
}

fn lb_ingress(obj: &Value) -> Vec<String> {
    arr_at(obj, "/status/loadBalancer/ingress")
        .iter()
        .filter_map(|i| {
            let ip = field_str(i, "ip");
            let h = field_str(i, "hostname");
            [ip, h]
                .into_iter()
                .find(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .collect()
}

fn svc_external_ip(c: &Ctx<'_>) -> CellValue {
    let ty = str_at(c.obj, "/spec/type");
    let ext: Vec<String> = arr_at(c.obj, "/spec/externalIPs")
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let mut ips = match ty {
        "LoadBalancer" => {
            let mut v = lb_ingress(c.obj);
            v.extend(ext);
            v
        }
        "ExternalName" => vec![str_at(c.obj, "/spec/externalName").to_owned()],
        _ => ext,
    };
    if ips.is_empty() {
        return text(if ty == "LoadBalancer" {
            "<pending>"
        } else {
            ""
        });
    }
    ips.sort();
    text(ips.join(","))
}

fn svc_ports(c: &Ctx<'_>) -> CellValue {
    let ports: Vec<String> = arr_at(c.obj, "/spec/ports")
        .iter()
        .map(|p| {
            let mut s = String::new();
            let name = field_str(p, "name");
            if !name.is_empty() {
                s.push_str(name);
                s.push(':');
            }
            s.push_str(&format!(
                "{}►{}",
                i64_at(p, "/port"),
                i64_at(p, "/nodePort")
            ));
            let proto = field_str(p, "protocol");
            if !proto.is_empty() && proto != "TCP" {
                s.push('╱');
                s.push_str(proto);
            }
            s
        })
        .collect();
    text(ports.join(" "))
}

fn ingress_class(c: &Ctx<'_>) -> CellValue {
    let s = str_at(c.obj, "/spec/ingressClassName");
    let s = if s.is_empty() {
        str_at(c.obj, "/metadata/annotations/kubernetes.io~1ingress.class")
    } else {
        s
    };
    text(if s.is_empty() { NONE } else { s })
}

fn ingress_hosts(c: &Ctx<'_>) -> CellValue {
    let hosts: Vec<String> = strings(arr_at(c.obj, "/spec/rules"), "host");
    text(if hosts.is_empty() {
        "*".to_owned()
    } else {
        hosts.join(",")
    })
}

fn ingress_address(c: &Ctx<'_>) -> CellValue {
    text(lb_ingress(c.obj).join(","))
}

fn ingress_ports(c: &Ctx<'_>) -> CellValue {
    text(if arr_at(c.obj, "/spec/tls").is_empty() {
        "80"
    } else {
        "80, 443"
    })
}

fn ep_endpoints(c: &Ctx<'_>) -> CellValue {
    const MAX_PORTS: usize = 3;
    let mut out = Vec::new();
    for subset in arr_at(c.obj, "/subsets") {
        let ports: Vec<String> = arr_at(subset, "/ports")
            .iter()
            .map(|p| i64_at(p, "/port").to_string())
            .collect();
        let mut addrs = Vec::new();
        for a in arr_at(subset, "/addresses") {
            let ip = field_str(a, "ip");
            if ip.is_empty() {
                continue;
            }
            addrs.push(if ports.is_empty() {
                ip.to_owned()
            } else if ports.len() > MAX_PORTS {
                format!("{ip}:{}...", ports[..MAX_PORTS].join(","))
            } else {
                format!("{ip}:{}", ports.join(","))
            });
        }
        out.push(addrs.join(","));
    }
    let s = out.join(",");
    text(if s.is_empty() { NONE.to_owned() } else { s })
}

fn eps_ports(c: &Ctx<'_>) -> CellValue {
    let p: Vec<String> = arr_at(c.obj, "/ports")
        .iter()
        .filter_map(|p| p.get("port").and_then(Value::as_i64))
        .map(|n| n.to_string())
        .collect();
    text(if arr_at(c.obj, "/ports").is_empty() {
        "<unset>".to_owned()
    } else {
        p.join(",")
    })
}

fn eps_endpoints(c: &Ctx<'_>) -> CellValue {
    let eps = arr_at(c.obj, "/endpoints");
    if eps.is_empty() {
        return text("<unset>");
    }
    let addrs: Vec<&str> = eps
        .iter()
        .flat_map(|e| arr_at(e, "/addresses").iter().filter_map(Value::as_str))
        .collect();
    text(addrs.join(","))
}

fn np_pod_selector(c: &Ctx<'_>) -> CellValue {
    c.obj
        .pointer("/spec/podSelector")
        .map_or(CellValue::Missing, |s| text(selector_str(s)))
}

#[derive(Clone, Copy)]
enum Part {
    Ports,
    Selector,
    Block,
}

fn np_rules(obj: &Value, rules_key: &str, peers_key: &str, part: Part) -> String {
    let mut out: Vec<String> = Vec::new();
    for rule in arr_at(obj, &format!("/spec/{rules_key}")) {
        match part {
            Part::Ports => {
                let ps: Vec<String> = arr_at(rule, "/ports")
                    .iter()
                    .map(|p| {
                        let proto = field_str(p, "protocol");
                        let port = match p.get("port") {
                            Some(Value::Number(n)) => n.to_string(),
                            Some(Value::String(s)) => s.clone(),
                            _ => String::new(),
                        };
                        format!("{}:{port}", if proto.is_empty() { "TCP" } else { proto })
                    })
                    .collect();
                if !ps.is_empty() {
                    out.push(ps.join(","));
                }
            }
            Part::Selector => {
                for peer in arr_at(rule, &format!("/{peers_key}")) {
                    for k in ["podSelector", "namespaceSelector"] {
                        if let Some(s) = peer.get(k) {
                            let s = selector_str(s);
                            if !s.is_empty() {
                                out.push(s);
                            }
                        }
                    }
                }
            }
            Part::Block => {
                for peer in arr_at(rule, &format!("/{peers_key}")) {
                    let cidr = str_at(peer, "/ipBlock/cidr");
                    if !cidr.is_empty() {
                        out.push(cidr.to_owned());
                    }
                }
            }
        }
    }
    out.join(",")
}

macro_rules! np_fn {
    ($name:ident, $rules:expr, $peers:expr, $part:expr) => {
        fn $name(c: &Ctx<'_>) -> CellValue {
            text(np_rules(c.obj, $rules, $peers, $part))
        }
    };
}
np_fn!(np_ingress_selector, "ingress", "from", Part::Selector);
np_fn!(np_ingress_ports, "ingress", "from", Part::Ports);
np_fn!(np_ingress_block, "ingress", "from", Part::Block);
np_fn!(np_egress_selector, "egress", "to", Part::Selector);
np_fn!(np_egress_ports, "egress", "to", Part::Ports);
np_fn!(np_egress_block, "egress", "to", Part::Block);

pub(super) const CELL_FNS: &[(&str, CellFn)] = &[
    ("svc_cluster_ip", svc_cluster_ip),
    ("svc_external_ip", svc_external_ip),
    ("svc_ports", svc_ports),
    ("ingress_class", ingress_class),
    ("ingress_hosts", ingress_hosts),
    ("ingress_address", ingress_address),
    ("ingress_ports", ingress_ports),
    ("ep_endpoints", ep_endpoints),
    ("eps_ports", eps_ports),
    ("eps_endpoints", eps_endpoints),
    ("np_pod_selector", np_pod_selector),
    ("np_ingress_selector", np_ingress_selector),
    ("np_ingress_ports", np_ingress_ports),
    ("np_ingress_block", np_ingress_block),
    ("np_egress_selector", np_egress_selector),
    ("np_egress_ports", np_egress_ports),
    ("np_egress_block", np_egress_block),
];
