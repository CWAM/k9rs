//! Port-forwards in the app: the `shift-f` dialog, the session's
//! `PortForwardManager`, the `:pf` view, the `●` markers and saved forwards.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use k9rs_config::state::{SavedForwardConfig, StateFile};
use k9rs_core::{
    Action, CellValue, ColumnKind, ColumnSpec, Delta, Gvr, Health, Key, ObjectKey, Row,
};
use k9rs_kube::{
    ForwardEvent, ForwardId, ForwardInfo, ForwardState, ForwardTarget, PortForwardManager,
    PortForwardSpec, SavedForward,
};
use k9rs_tui::{ConfirmDialog, FieldKind, FieldSpec, InputDialog, Selection};
use kube::api::{Api, DynamicObject};
use kube::discovery::ApiResource;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::actions::{Io, ViewCtx, single_key};
use crate::shell::allowed;

/// Objects with an active forward: `(resource, namespace, name)`.
pub type Marks = HashSet<(String, String, String)>;

/// Text of a marked cell in the `PF` column.
pub const MARK: &str = "●";

// ----------------------------------------------------------------- forwards

#[derive(Debug, Clone)]
struct Meta {
    container: String,
    started: jiff::Timestamp,
}

/// Where this context's forwards are remembered: `state.yaml`.
#[derive(Debug, Clone)]
pub struct Saved {
    path: PathBuf,
    key: String,
}

fn to_config(f: SavedForward) -> SavedForwardConfig {
    SavedForwardConfig {
        kind: f.kind,
        gvr: f.gvr,
        namespace: f.namespace,
        name: f.name,
        container_port: f.container_port,
        local_address: f.local_address,
        local_port: f.local_port,
        extra: BTreeMap::new(),
    }
}

fn from_config(f: &SavedForwardConfig) -> SavedForward {
    SavedForward {
        kind: f.kind.clone(),
        gvr: f.gvr.clone(),
        namespace: f.namespace.clone(),
        name: f.name.clone(),
        container_port: f.container_port,
        local_address: match f.local_address.as_str() {
            "" => "localhost".to_owned(),
            a => a.to_owned(),
        },
        local_port: f.local_port,
    }
}

impl Saved {
    /// The forwards of context `key` (`cluster/context`) in the state file at
    /// `path`.
    pub fn new(path: PathBuf, key: String) -> Self {
        Self { path, key }
    }

    /// What is remembered.
    pub fn load(&self) -> Vec<SavedForward> {
        match StateFile::load(&self.path) {
            Ok(mut st) => st
                .contexts
                .remove(&self.key)
                .map(|c| c.port_forwards.iter().map(from_config).collect())
                .unwrap_or_default(),
            Err(e) => {
                tracing::warn!("cannot read saved port-forwards: {}", e.summary());
                Vec::new()
            }
        }
    }

    fn update(&self, change: impl FnOnce(&mut Vec<SavedForwardConfig>)) {
        let saved = StateFile::update(&self.path, |st| {
            change(
                &mut st
                    .contexts
                    .entry(self.key.clone())
                    .or_default()
                    .port_forwards,
            );
        });
        if let Err(e) = saved {
            tracing::warn!(error = %e, "cannot save port-forwards");
        }
    }

    fn remember(&self, f: SavedForward) {
        self.update(|list| {
            list.retain(|o| from_config(o) != f);
            list.push(to_config(f));
        });
    }

    fn forget(&self, f: &SavedForward) {
        self.update(|list| list.retain(|o| from_config(o) != *f));
    }
}

/// The forwards of one cluster session (cheap to clone).
#[derive(Clone)]
pub struct Forwards {
    manager: PortForwardManager,
    meta: Arc<Mutex<HashMap<ForwardId, Meta>>>,
    saved: Option<Saved>,
}

impl Forwards {
    fn note(&self, id: ForwardId, container: String) {
        self.meta
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                id,
                Meta {
                    container,
                    started: jiff::Timestamp::now(),
                },
            );
    }

    /// Start a forward and remember it.
    ///
    /// # Errors
    /// The target cannot be resolved or the local port cannot be bound.
    pub async fn start(
        &self,
        spec: PortForwardSpec,
        container: String,
    ) -> Result<ForwardInfo, String> {
        let id = self.manager.start(spec).await.map_err(|e| e.to_string())?;
        self.note(id, container);
        let info = self
            .manager
            .get(id)
            .ok_or_else(|| "the forward was stopped".to_owned())?;
        if let Some(s) = &self.saved {
            s.remember(SavedForward::from_info(&info));
        }
        Ok(info)
    }

    /// Stop a forward and forget it.
    pub fn stop(&self, id: ForwardId) -> bool {
        if let (Some(s), Some(info)) = (&self.saved, self.manager.get(id)) {
            s.forget(&SavedForward::from_info(&info));
        }
        self.manager.stop(id)
    }

    /// Start the remembered forwards, returning `(started, failures)`.
    pub async fn restore(&self) -> (usize, Vec<String>) {
        let Some(saved) = &self.saved else {
            return (0, Vec::new());
        };
        let (mut ok, mut failed) = (0, Vec::new());
        for (s, res) in self.manager.restore(&saved.load()).await {
            match res {
                Ok(id) => {
                    self.note(id, String::new());
                    ok += 1;
                }
                Err(e) => failed.push(format!("{}/{}: {e}", s.namespace, s.name)),
            }
        }
        (ok, failed)
    }

    /// Snapshots of the forwards.
    pub fn list(&self) -> Vec<ForwardInfo> {
        self.manager.list()
    }

    fn rows(&self, view: &Gvr) -> Vec<Row> {
        let meta = self.meta.lock().unwrap_or_else(PoisonError::into_inner);
        self.list()
            .iter()
            .map(|i| {
                let m = meta.get(&i.id);
                row(
                    view,
                    i,
                    m.map_or("", |m| &m.container),
                    m.map(|m| m.started),
                )
            })
            .collect()
    }

    fn marks(&self) -> Marks {
        let mut out = Marks::new();
        for i in self.list() {
            if matches!(i.state, ForwardState::Failed(_)) {
                continue;
            }
            let (resource, ns, name) = match &i.spec.target {
                ForwardTarget::Pod { ns, name } => ("pods", ns, name),
                ForwardTarget::Service { ns, name } => ("services", ns, name),
                ForwardTarget::Workload { gvr, ns, name } => (gvr.resource.as_str(), ns, name),
            };
            out.insert((resource.to_owned(), ns.clone(), name.clone()));
            if let Some(pod) = &i.pod {
                out.insert(("pods".to_owned(), ns.clone(), pod.clone()));
            }
        }
        out
    }
}

/// Owns the forwards of a session: dropping it stops them all.
pub struct PfSession {
    forwards: Forwards,
    marks: watch::Sender<Arc<Marks>>,
    watcher: JoinHandle<()>,
}

impl PfSession {
    /// Forwards over `client`. Changes are published to `marks`; lost forwards
    /// are flashed on `actions`.
    pub fn new(
        client: kube::Client,
        saved: Option<Saved>,
        marks: watch::Sender<Arc<Marks>>,
        actions: UnboundedSender<Action>,
    ) -> Self {
        let forwards = Forwards {
            manager: PortForwardManager::new(client),
            meta: Arc::default(),
            saved,
        };
        let mut events = forwards.manager.subscribe();
        let (f, m) = (forwards.clone(), marks.clone());
        let watcher = tokio::spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                match events.recv().await {
                    Ok(ForwardEvent::StateChanged(id, ForwardState::Failed(why))) => {
                        let _ = actions.send(Action::Error(format!("{id} failed: {why}")));
                    }
                    Ok(ForwardEvent::ConnectionError(id, why)) => {
                        let _ = actions.send(Action::Error(format!("{id}: {why}")));
                    }
                    Ok(_) | Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => break,
                }
                publish(&m, f.marks());
            }
        });
        Self {
            forwards,
            marks,
            watcher,
        }
    }

    /// A handle for flows and views.
    pub fn forwards(&self) -> Forwards {
        self.forwards.clone()
    }
}

fn publish(tx: &watch::Sender<Arc<Marks>>, marks: Marks) {
    tx.send_if_modified(|old| {
        let changed = **old != marks;
        if changed {
            *old = Arc::new(marks);
        }
        changed
    });
}

impl Drop for PfSession {
    fn drop(&mut self) {
        self.watcher.abort();
        self.forwards.manager.stop_all();
        publish(&self.marks, Marks::new());
    }
}

// ------------------------------------------------------------------- marker

/// Do the rows of `gvr` show a port-forward marker?
pub fn has_column(gvr: &Gvr) -> bool {
    gvr.is_core() && matches!(gvr.resource.as_str(), "pods" | "services")
}

/// The `PF` column of a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PfColumn {
    at: usize,
    /// The descriptor has no `PF` column of its own: cells are inserted.
    added: bool,
}

impl PfColumn {
    /// Find the `PF` column in `cols`, or add one after `NAME` (services).
    pub fn find_or_add(cols: &mut Vec<ColumnSpec>) -> Self {
        if let Some(at) = cols.iter().position(|c| c.name == "PF") {
            return Self { at, added: false };
        }
        let at = cols
            .iter()
            .position(|c| c.name == "NAME")
            .map_or(cols.len(), |i| i + 1);
        cols.insert(at, ColumnSpec::text("PF"));
        Self { at, added: true }
    }

    /// Set the marker of `row`, a `resource` object.
    pub fn fill(self, row: &mut Row, resource: &str, marks: &Marks) {
        let key = (
            resource.to_owned(),
            row.key.namespace.clone().unwrap_or_default(),
            row.key.name.clone(),
        );
        let marked = marks.contains(&key);
        let cell = CellValue::Text(if marked { MARK } else { "" }.into());
        if self.added {
            row.cells.insert(self.at.min(row.cells.len()), cell);
        } else if marked && let Some(c) = row.cells.get_mut(self.at) {
            *c = cell;
        }
    }
}

// --------------------------------------------------------------------- view

/// Columns of the `:pf` view.
pub fn columns() -> Vec<ColumnSpec> {
    let col = |name: &str, kind| ColumnSpec {
        kind,
        ..ColumnSpec::text(name)
    };
    vec![
        col("NAMESPACE", ColumnKind::Text),
        col("NAME", ColumnKind::Text),
        col("CONTAINER", ColumnKind::Text),
        col("PORTS", ColumnKind::Text),
        col("STATE", ColumnKind::Text),
        col("CONNS", ColumnKind::Int),
        col("IN", ColumnKind::Text),
        col("OUT", ColumnKind::Text),
        col("AGE", ColumnKind::Timestamp),
    ]
}

/// `1536` → `1.5Ki`.
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["", "Ki", "Mi", "Gi", "Ti"];
    let mut unit = 0;
    let mut scaled = n;
    let mut rest = 0;
    while scaled >= 1024 && unit + 1 < UNITS.len() {
        rest = scaled % 1024;
        scaled /= 1024;
        unit += 1;
    }
    if unit == 0 {
        format!("{n}")
    } else {
        format!("{scaled}.{}{}", rest * 10 / 1024, UNITS[unit])
    }
}

fn row(view: &Gvr, i: &ForwardInfo, container: &str, started: Option<jiff::Timestamp>) -> Row {
    let (kind, ns, name) = match &i.spec.target {
        ForwardTarget::Pod { ns, name } => ("pod", ns, name),
        ForwardTarget::Service { ns, name } => ("svc", ns, name),
        ForwardTarget::Workload { gvr, ns, name } => (gvr.resource.trim_end_matches('s'), ns, name),
    };
    let local = match i.spec.local_address.as_str() {
        "localhost" => i.local_port().to_string(),
        a => format!("{a}:{}", i.local_port()),
    };
    let (state, health) = match &i.state {
        ForwardState::Active => ("Active".to_owned(), Health::Ok),
        ForwardState::Reconnecting => ("Reconnecting".to_owned(), Health::Warn),
        ForwardState::Failed(why) => (format!("Failed: {why}"), Health::Error),
    };
    let text = |s: &str| CellValue::Text(s.to_owned());
    Row {
        key: ObjectKey::new(view.clone(), Some(ns.clone()), i.id.to_string()),
        cells: vec![
            text(ns),
            text(&format!("{kind}/{name}")),
            text(container),
            text(&format!("{local}:{}", i.spec.container_port)),
            text(&state),
            CellValue::Int(i.connections.try_into().unwrap_or(i64::MAX)),
            text(&bytes(i.bytes_in)),
            text(&bytes(i.bytes_out)),
            started.map_or(CellValue::Missing, CellValue::Timestamp),
        ],
        health,
        labels: BTreeMap::new(),
    }
}

/// Keep the `:pf` table `view` up to date until aborted.
pub async fn run_view(view: Gvr, forwards: Forwards, tx: UnboundedSender<Action>) {
    let mut events = forwards.manager.subscribe();
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    let mut shown: Option<Vec<Row>> = None;
    let _ = tx.send(Action::SetColumns(view.clone(), columns()));
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = events.recv() => {}
        }
        let rows = forwards.rows(&view);
        if shown.as_ref() != Some(&rows) {
            let _ = tx.send(Action::TableDelta(view.clone(), Delta::Reset(rows.clone())));
            shown = Some(rows);
        }
    }
}

fn forward_id(name: &str) -> Option<ForwardId> {
    name.strip_prefix("pf-")?.parse().ok().map(ForwardId)
}

/// A key pressed in the `:pf` view: `ctrl-d` stops the selected forwards.
pub async fn view_key(forwards: Forwards, io: &Io, key: Key, sel: &Selection) {
    if single_key("ctrl-d") != Some(k9rs_tui::keymap::normalize(key)) {
        return;
    }
    let ids: Vec<ForwardId> = if sel.marked.is_empty() {
        sel.key.iter().filter_map(|k| forward_id(&k.name)).collect()
    } else {
        sel.marked
            .iter()
            .filter_map(|k| forward_id(&k.name))
            .collect()
    };
    let lines: Vec<String> = forwards
        .list()
        .iter()
        .filter(|i| ids.contains(&i.id))
        .map(|i| {
            format!(
                "{} {}:{}",
                i.spec.target,
                i.local_port(),
                i.spec.container_port
            )
        })
        .collect();
    if lines.is_empty() {
        return;
    }
    if io
        .ask(ConfirmDialog::new("Stop port-forward", lines))
        .await
        .is_none()
    {
        return;
    }
    let n = ids.iter().filter(|id| forwards.stop(**id)).count();
    io.status(format!("stopped {n} port-forward(s)"));
}

// ------------------------------------------------------------------- dialog

/// A port that can be forwarded to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortChoice {
    /// Owning container; empty for service ports.
    pub container: String,
    /// Port name, possibly empty.
    pub name: String,
    /// Port number.
    pub port: u16,
}

impl PortChoice {
    fn label(&self) -> String {
        let owner = [&self.container, &self.name]
            .into_iter()
            .filter(|s| !s.is_empty())
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("/");
        if owner.is_empty() {
            self.port.to_string()
        } else {
            format!("{owner}:{}", self.port)
        }
    }
}

/// The declared TCP ports of a pod, service or workload object; `only` limits
/// them to one container.
pub fn port_choices(resource: &str, obj: &Value, only: Option<&str>) -> Vec<PortChoice> {
    let str_of = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
    let choice = |p: &Value, key: &str, container: &str| {
        if p.get("protocol").and_then(Value::as_str) == Some("UDP") {
            return None;
        }
        Some(PortChoice {
            container: container.to_owned(),
            name: str_of(p, "name"),
            port: u16::try_from(p.get(key)?.as_u64()?).ok()?,
        })
    };
    let array = |v: &Value, p: &str| {
        v.pointer(p)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    if resource == "services" {
        return array(obj, "/spec/ports")
            .iter()
            .filter_map(|p| choice(p, "port", ""))
            .collect();
    }
    let path = if resource == "pods" {
        "/spec/containers"
    } else {
        "/spec/template/spec/containers"
    };
    let mut out = Vec::new();
    for c in array(obj, path) {
        let name = str_of(&c, "name");
        if only.is_some_and(|o| o != name) {
            continue;
        }
        out.extend(
            array(&c, "/ports")
                .iter()
                .filter_map(|p| choice(p, "containerPort", &name)),
        );
    }
    out
}

async fn fetch(ctx: &ViewCtx, gvr: &Gvr, ns: &str, name: &str) -> Result<Value, String> {
    let kind = ApiResource {
        group: gvr.group.clone(),
        version: gvr.version.clone(),
        api_version: if gvr.group.is_empty() {
            gvr.version.clone()
        } else {
            format!("{}/{}", gvr.group, gvr.version)
        },
        kind: String::new(),
        plural: gvr.resource.clone(),
    };
    let api: Api<DynamicObject> = Api::namespaced_with(ctx.client.clone(), ns, &kind);
    let obj = api.get(name).await.map_err(|e| e.to_string())?;
    serde_json::to_value(obj).map_err(|e| e.to_string())
}

fn port_number(s: Option<&str>) -> Option<u16> {
    s.and_then(|s| s.trim().parse().ok())
}

/// `shift-f` on a pod (or one of its containers).
pub async fn forward_dialog(ctx: &ViewCtx, io: &Io, ns: &str, pod: &str, container: Option<&str>) {
    forward_object(ctx, io, &Gvr::pods(), ns, pod, container).await;
}

/// `shift-f` on a pod, service or workload of `gvr`.
pub async fn forward_object(
    ctx: &ViewCtx,
    io: &Io,
    gvr: &Gvr,
    ns: &str,
    name: &str,
    container: Option<&str>,
) {
    let Some(forwards) = ctx.exec.forwards.clone() else {
        return io.error("not connected");
    };
    if !allowed(ctx, io, "pods/portforward", ns).await {
        return;
    }
    let (ns, name) = (ns.to_owned(), name.to_owned());
    let obj = match fetch(ctx, gvr, &ns, &name).await {
        Ok(o) => o,
        Err(e) => return io.error(format!("{ns}/{name}: {e}")),
    };
    let target = match gvr.resource.as_str() {
        "pods" => ForwardTarget::Pod {
            ns: ns.clone(),
            name: name.clone(),
        },
        "services" => ForwardTarget::Service {
            ns: ns.clone(),
            name: name.clone(),
        },
        _ => ForwardTarget::Workload {
            gvr: gvr.clone(),
            ns: ns.clone(),
            name: name.clone(),
        },
    };
    let choices = port_choices(&gvr.resource, &obj, container);
    let port_field = if choices.is_empty() {
        FieldSpec::new(
            "port",
            "Container port",
            FieldKind::Integer { min: Some(1) },
        )
        .required()
    } else {
        FieldSpec::new(
            "port",
            "Container port",
            FieldKind::Dropdown(choices.iter().map(PortChoice::label).collect()),
        )
    };
    let mut local = FieldSpec::new(
        "local",
        "Local port (blank = same, 0 = auto)",
        FieldKind::Integer { min: Some(0) },
    );
    if let [only] = choices.as_slice() {
        local = local.default_value(only.port.to_string());
    }
    let settings = &ctx.exec.settings;
    let address = ctx
        .exec
        .context_config(
            ctx.cluster.cluster.as_deref().unwrap_or_default(),
            ctx.cluster.context.as_deref().unwrap_or_default(),
        )
        .map(|c| c.port_forward_address)
        .filter(|a| !a.is_empty())
        .unwrap_or_else(|| settings.port_forward_address.clone());
    let form = InputDialog::new(
        format!("Port-forward {target}"),
        vec![
            port_field,
            FieldSpec::new("address", "Address", FieldKind::Text).default_value(address),
            local,
        ],
    );
    let Some(v) = io.ask(form).await else { return };
    let picked = v.field("port");
    let (remote, owner) = match choices.iter().find(|c| Some(c.label().as_str()) == picked) {
        Some(c) => (c.port, c.container.clone()),
        None => match port_number(picked).filter(|p| *p > 0) {
            Some(p) => (p, container.unwrap_or_default().to_owned()),
            None => return io.error("the container port must be 1-65535"),
        },
    };
    let local_port = match v.field("local").map(str::trim) {
        None | Some("") => remote,
        s => match port_number(s) {
            Some(p) => p,
            None => return io.error("the local port must be 0-65535"),
        },
    };
    let mut spec = PortForwardSpec::new(target, remote);
    spec.local_port = local_port;
    if let Some(a) = v.field("address").map(str::trim).filter(|a| !a.is_empty()) {
        spec.local_address = a.to_owned();
    }
    let shown = spec.target.to_string();
    let address = spec.local_address.clone();
    match forwards.start(spec, owner).await {
        Ok(info) if io.stale() => {
            forwards.stop(info.id);
        }
        Ok(info) => io.status(format!(
            "forwarding {address}:{} -> {shown}:{remote}",
            info.local_port()
        )),
        Err(e) => io.error(format!("port-forward {shown}: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ports_come_from_containers_services_and_templates() {
        let pod = json!({"spec": {"containers": [
            {"name": "web", "ports": [{"containerPort": 80, "name": "http"}]},
            {"name": "dns", "ports": [{"containerPort": 53, "protocol": "UDP"}]},
            {"name": "m", "ports": [{"containerPort": 9090}]},
        ]}});
        let labels: Vec<String> = port_choices("pods", &pod, None)
            .iter()
            .map(PortChoice::label)
            .collect();
        assert_eq!(labels, ["web/http:80", "m:9090"]);
        assert_eq!(port_choices("pods", &pod, Some("m")).len(), 1);
        let svc = json!({"spec": {"ports": [{"port": 443, "targetPort": 8443}]}});
        assert_eq!(port_choices("services", &svc, None)[0].label(), "443");
        let dep = json!({"spec": {"template": {"spec": pod["spec"]}}});
        assert_eq!(port_choices("deployments", &dep, None).len(), 2);
    }

    #[test]
    fn byte_counts_are_short() {
        assert_eq!(bytes(0), "0");
        assert_eq!(bytes(1023), "1023");
        assert_eq!(bytes(1536), "1.5Ki");
        assert_eq!(bytes(3 << 20), "3.0Mi");
    }

    #[test]
    fn saved_forwards_are_kept_per_context() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/state.yaml");
        let a = Saved::new(path.clone(), "c/a".into());
        let b = Saved::new(path, "c/b".into());
        let spec = PortForwardSpec::new(
            ForwardTarget::Pod {
                ns: "ns".into(),
                name: "web".into(),
            },
            80,
        );
        let f = SavedForward::from_spec(&spec);
        a.remember(f.clone());
        a.remember(f.clone());
        assert_eq!(a.load(), std::slice::from_ref(&f));
        assert!(b.load().is_empty());
        a.forget(&f);
        assert!(a.load().is_empty());
    }

    #[test]
    fn the_pf_column_is_reused_or_added_after_name() {
        let mut marks = Marks::new();
        marks.insert(("pods".into(), "ns".into(), "web".into()));
        let row = |cells: &[&str]| Row {
            key: ObjectKey::new(Gvr::pods(), Some("ns".into()), "web"),
            cells: cells.iter().map(|c| CellValue::Text((*c).into())).collect(),
            health: Health::Ok,
            labels: BTreeMap::new(),
        };
        let mut cols = vec![ColumnSpec::text("NAME"), ColumnSpec::text("PF")];
        let pf = PfColumn::find_or_add(&mut cols);
        assert_eq!(cols.len(), 2);
        let mut r = row(&["web", ""]);
        pf.fill(&mut r, "pods", &marks);
        assert_eq!(r, row(&["web", MARK]));

        let mut cols = vec![ColumnSpec::text("NAME"), ColumnSpec::text("TYPE")];
        let pf = PfColumn::find_or_add(&mut cols);
        assert_eq!(cols[1].name, "PF");
        let mut r = row(&["web", "ClusterIP"]);
        pf.fill(&mut r, "pods", &marks);
        assert_eq!(r, row(&["web", MARK, "ClusterIP"]));
    }
}
