//! The descriptor model (ADR-0002): serde types, validation, and row rendering.

use k9rs_filter::labels_of;
use std::sync::Arc;

use k9rs_core::{
    Align, CellValue, ColumnKind, ColumnSpec, Gvr, ObjectKey, Quantity, Row, Timestamp,
};
use serde::Deserialize;
use serde_json::Value;

use crate::funcs::pod;
use crate::funcs::{self, CellFn, Ctx, HealthFn, HealthReport};
use crate::jsonpath::{Path, PathError};
use crate::metrics::MetricsSet;
use crate::table::{ServerColumn, ServerRow};

/// Why a descriptor is invalid.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum DescriptorError {
    /// `fn:` names no registered function.
    #[error("{gvr}: column {column}: unknown function {name:?}")]
    UnknownFn {
        /// Descriptor.
        gvr: String,
        /// Column.
        column: String,
        /// The missing name.
        name: String,
    },
    /// `health:` names no registered function.
    #[error("{gvr}: unknown health function {name:?}")]
    UnknownHealth {
        /// Descriptor.
        gvr: String,
        /// The missing name.
        name: String,
    },
    /// A column must have exactly one of `path`, `fn`, `label`, `annotation`, `cell`.
    #[error("{gvr}: column {column}: exactly one of path/fn/label/annotation/cell is required")]
    BadSource {
        /// Descriptor.
        gvr: String,
        /// Column.
        column: String,
    },
    /// `path:` does not parse.
    #[error("{gvr}: column {column}: {source}")]
    BadPath {
        /// Descriptor.
        gvr: String,
        /// Column.
        column: String,
        /// Parse error.
        source: PathError,
    },
    /// YAML did not parse.
    #[error("descriptor YAML: {0}")]
    Yaml(String),
    /// Bad `gvr:` string.
    #[error("invalid gvr {0:?}")]
    BadGvr(String),
}

/// What a table of a kind has to download ([`Descriptor::source`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataSource {
    /// Whole objects.
    Full,
    /// Every column reads `metadata`: a metadata-only watch renders the rows.
    Metadata,
    /// Some columns need the body but the server's Table has them: watch the
    /// metadata, list the Table when it changes.
    ServerTable,
}

/// Value type of a column; selects coercion, alignment default and sort order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnType {
    /// Free text.
    #[default]
    Text,
    /// Integer.
    Int,
    /// Kubernetes quantity.
    Quantity,
    /// CPU quantity, shown as whole millicores (k9s style).
    Cpu,
    /// Memory quantity, shown as whole MiB (k9s style).
    Memory,
    /// Timestamp rendered as an age.
    Age,
    /// Duration.
    Duration,
    /// Percentage.
    Percent,
    /// Boolean.
    Bool,
}

impl ColumnType {
    /// The core column kind.
    pub fn kind(self) -> ColumnKind {
        match self {
            Self::Text => ColumnKind::Text,
            Self::Int => ColumnKind::Int,
            Self::Quantity => ColumnKind::Quantity,
            Self::Cpu => ColumnKind::Cpu,
            Self::Memory => ColumnKind::Memory,
            Self::Age => ColumnKind::Timestamp,
            Self::Duration => ColumnKind::Duration,
            Self::Percent => ColumnKind::Percent,
            Self::Bool => ColumnKind::Bool,
        }
    }
}

/// Column alignment override.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlignDef {
    /// Left.
    Left,
    /// Right.
    Right,
    /// Center.
    Center,
}

/// Condition under which a column is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum When {
    /// Only when listing all namespaces (the `NAMESPACE` column).
    AllNamespaces,
}

/// Where a column's value comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColumnSource {
    /// A path expression, see [`crate::jsonpath`].
    Path(String),
    /// A named computed function.
    Fn(String),
    /// A label value.
    Label(String),
    /// An annotation value.
    Annotation(String),
    /// Index into a server-side Table row's cells.
    Cell(usize),
}

/// One column of a [`Descriptor`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each bool is a key of the YAML"
)]
pub struct ColumnDef {
    /// Header text.
    pub name: String,
    /// Path source.
    #[serde(default)]
    pub path: Option<String>,
    /// Function source.
    #[serde(default, rename = "fn")]
    pub func: Option<String>,
    /// Label source.
    #[serde(default)]
    pub label: Option<String>,
    /// Annotation source.
    #[serde(default)]
    pub annotation: Option<String>,
    /// Server Table cell source.
    #[serde(default)]
    pub cell: Option<usize>,
    /// Show only the first value a `path` matches (CRD printer columns)
    /// instead of all of them.
    #[serde(default)]
    pub first: bool,
    /// The server Table column (`Data`) that holds this value, for tables
    /// that do not download object bodies ([`DataSource::ServerTable`]).
    #[serde(default)]
    pub server: Option<String>,
    /// Value type.
    #[serde(default, rename = "type", alias = "kind")]
    pub ty: ColumnType,
    /// Only shown in wide mode.
    #[serde(default)]
    pub wide: bool,
    /// Visibility condition.
    #[serde(default)]
    pub when: Option<When>,
    /// Column is computed from metrics (hidden when metrics are unavailable).
    #[serde(default)]
    pub metrics: bool,
    /// Alignment override.
    #[serde(default)]
    pub align: Option<AlignDef>,
    /// Colour hint for the UI (`status`, …).
    #[serde(default)]
    pub color: Option<String>,
    /// Integer value when a path is absent (status counters omit zero).
    #[serde(default)]
    pub default: Option<i64>,
    /// Never shown (still evaluated for sorting/filtering by callers that want it).
    #[serde(default)]
    pub hide: bool,
}

impl ColumnDef {
    /// Whether the column can be read from an object's `metadata` alone.
    fn reads_metadata_only(&self) -> bool {
        self.label.is_some()
            || self.annotation.is_some()
            || self.path.as_deref().is_some_and(|p| p.starts_with(".metadata."))
            // Without a health function there is nothing to call invalid.
            || matches!(self.func.as_deref(), Some("valid" | "labels"))
    }
}

impl ColumnDef {
    /// The single configured source.
    pub fn source(&self) -> Option<ColumnSource> {
        let mut found = None;
        let mut n = 0;
        if let Some(p) = &self.path {
            found = Some(ColumnSource::Path(p.clone()));
            n += 1;
        }
        if let Some(f) = &self.func {
            found = Some(ColumnSource::Fn(f.clone()));
            n += 1;
        }
        if let Some(l) = &self.label {
            found = Some(ColumnSource::Label(l.clone()));
            n += 1;
        }
        if let Some(a) = &self.annotation {
            found = Some(ColumnSource::Annotation(a.clone()));
            n += 1;
        }
        if let Some(c) = self.cell {
            found = Some(ColumnSource::Cell(c));
            n += 1;
        }
        if n == 1 { found } else { None }
    }
}

/// UI capabilities of a kind; the action table filters on these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
#[expect(missing_docs, reason = "a variant's name says which capability it is")]
pub enum Capability {
    Logs,
    Exec,
    Attach,
    PortForward,
    Delete,
    Describe,
    Edit,
    Yaml,
    Debug,
    Scale,
    Restart,
    Rollback,
    Trigger,
    Suspend,
    Cordon,
    Drain,
    Decode,
    SetImage,
    /// Flux CD: ask the controller to reconcile now (ADR-0012).
    Reconcile,
    /// Argo CD Application: compare with Git again (ADR-0012).
    Refresh,
    /// Argo CD Application: start a sync operation (ADR-0012).
    Sync,
    /// Argo CD Application or ApplicationSet: turn automated sync off and on
    /// (ADR-0012).
    AutoSync,
}

/// What `Enter` does on a row.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Enter {
    /// Kind (alias or GVR resource) to show, e.g. `containers`, `pods`.
    pub show: String,
}

#[derive(Debug, Clone)]
enum Eval {
    Path(Path),
    Func(CellFn),
    Label(String),
    Annotation(String),
    Cell(usize),
}

#[derive(Debug, Clone)]
struct PlanCol {
    def: usize,
    spec: ColumnSpec,
    all_ns_only: bool,
    eval: Eval,
}

#[derive(Debug, Clone, Default)]
struct Plan {
    cols: Vec<PlanCol>,
    health: Option<HealthFn>,
}

/// The fields of a pod or node that its metric columns read, taken once while
/// the object is parsed, so that a metrics poll need not parse it again.
#[derive(Debug, Clone)]
pub struct MetricsBase(Base);

#[derive(Debug, Clone)]
enum Base {
    Pod(pod::Res),
    /// A node's `status.capacity` and `status.allocatable`.
    Node(Box<Value>),
}

/// Declarative description of one resource kind. See ADR-0002.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Descriptor {
    /// The resource, e.g. `apps/v1/deployments`.
    #[serde(deserialize_with = "shared_gvr")]
    pub gvr: Arc<Gvr>,
    /// Whether objects are namespaced.
    #[serde(default = "yes")]
    pub namespaced: bool,
    /// Columns, in display order.
    pub columns: Vec<ColumnDef>,
    /// Name of the health function.
    #[serde(default)]
    pub health: Option<String>,
    /// Default sort, `COLUMN:asc|desc`.
    #[serde(default)]
    pub default_sort: Option<String>,
    /// What the UI may offer for this kind.
    #[serde(default)]
    pub capabilities: Vec<Capability>,
    /// Behaviour of `Enter`.
    #[serde(default)]
    pub enter: Option<Enter>,
    #[serde(skip)]
    plan: Option<Plan>,
}

fn yes() -> bool {
    true
}

fn shared_gvr<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Arc<Gvr>, D::Error> {
    let s = String::deserialize(d)?;
    s.parse()
        .map(Arc::new)
        .map_err(|_| serde::de::Error::custom(format!("invalid gvr {s:?}")))
}

/// Everything that varies per refresh.
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderCtx<'a> {
    /// Listing all namespaces (shows `when: all-namespaces` columns).
    pub all_namespaces: bool,
    /// Usage metrics, if the metrics API is available.
    pub metrics: Option<&'a MetricsSet>,
}

impl Descriptor {
    /// A descriptor with no columns resolved yet; call [`Descriptor::prepare`].
    pub fn new(gvr: Gvr, namespaced: bool, columns: Vec<ColumnDef>) -> Self {
        Self {
            gvr: Arc::new(gvr),
            namespaced,
            columns,
            health: None,
            default_sort: None,
            capabilities: Vec::new(),
            enter: None,
            plan: None,
        }
    }

    /// Parse a YAML list of descriptors and prepare each.
    pub fn from_yaml(yaml: &str) -> Result<Vec<Self>, DescriptorError> {
        let mut v: Vec<Self> =
            serde_saphyr::from_str(yaml).map_err(|e| DescriptorError::Yaml(e.to_string()))?;
        for d in &mut v {
            d.prepare()?;
        }
        Ok(v)
    }

    /// Resolve function names and parse paths. Must run before rendering.
    pub fn prepare(&mut self) -> Result<(), DescriptorError> {
        let gvr = self.gvr.to_string();
        let mut plan = Plan::default();
        if let Some(h) = &self.health {
            plan.health =
                Some(
                    funcs::health_fn(h).ok_or_else(|| DescriptorError::UnknownHealth {
                        gvr: gvr.clone(),
                        name: h.clone(),
                    })?,
                );
        }
        for (i, c) in self.columns.iter().enumerate() {
            let bad = || DescriptorError::BadSource {
                gvr: gvr.clone(),
                column: c.name.clone(),
            };
            let eval =
                match c.source().ok_or_else(bad)? {
                    ColumnSource::Path(p) => {
                        Eval::Path(Path::parse(&p).map_err(|source| DescriptorError::BadPath {
                            gvr: gvr.clone(),
                            column: c.name.clone(),
                            source,
                        })?)
                    }
                    ColumnSource::Fn(n) => Eval::Func(funcs::cell_fn(&n).ok_or_else(|| {
                        DescriptorError::UnknownFn {
                            gvr: gvr.clone(),
                            column: c.name.clone(),
                            name: n,
                        }
                    })?),
                    ColumnSource::Label(l) => Eval::Label(l),
                    ColumnSource::Annotation(a) => Eval::Annotation(a),
                    ColumnSource::Cell(n) => Eval::Cell(n),
                };
            let kind = c.ty.kind();
            let align = match c.align {
                Some(AlignDef::Left) => Align::Left,
                Some(AlignDef::Right) => Align::Right,
                Some(AlignDef::Center) => Align::Center,
                None if matches!(
                    kind,
                    ColumnKind::Int
                        | ColumnKind::Quantity
                        | ColumnKind::Cpu
                        | ColumnKind::Memory
                        | ColumnKind::Percent
                ) =>
                {
                    Align::Right
                }
                None => Align::Left,
            };
            plan.cols.push(PlanCol {
                def: i,
                spec: ColumnSpec {
                    name: c.name.clone(),
                    wide: c.wide,
                    align,
                    kind,
                },
                all_ns_only: c.when == Some(When::AllNamespaces),
                eval,
            });
        }
        self.plan = Some(plan);
        Ok(())
    }

    /// Build a descriptor from a server-side Table's `columnDefinitions`.
    ///
    /// `priority > 0` becomes `wide`; headers are upper-cased; numeric OpenAPI types
    /// get typed cells so they sort numerically.
    pub fn from_table_columns(gvr: Gvr, namespaced: bool, cols: &[ServerColumn]) -> Self {
        let mut columns = Vec::with_capacity(cols.len() + 1);
        if namespaced {
            columns.push(ColumnDef {
                name: "NAMESPACE".into(),
                path: Some(".metadata.namespace".into()),
                when: Some(When::AllNamespaces),
                ..ColumnDef::default()
            });
        }
        // As k9s: an `Age` column goes last.
        let age = cols
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case("age"))
            .filter(|at| *at > 0);
        let order = (0..cols.len())
            .filter(|i| Some(*i) != age)
            .chain(age)
            .filter_map(|i| Some((i, cols.get(i)?)));
        for (i, c) in order {
            columns.push(ColumnDef {
                name: c.name.to_uppercase(),
                cell: Some(i),
                ty: match c.kind.as_str() {
                    "integer" => ColumnType::Int,
                    "boolean" => ColumnType::Bool,
                    _ => ColumnType::Text,
                },
                wide: c.priority > 0,
                ..ColumnDef::default()
            });
        }
        let mut d = Self::new(gvr, namespaced, columns);
        // Cannot fail: only path/cell sources with a fixed valid path.
        let _ = d.prepare();
        d
    }

    /// Visible-set column specs (wide ones flagged), honouring `all_namespaces`.
    pub fn column_specs(&self, all_namespaces: bool) -> Vec<ColumnSpec> {
        self.visible(all_namespaces)
            .map(|c| c.spec.clone())
            .collect()
    }

    fn visible(&self, all_namespaces: bool) -> impl Iterator<Item = &PlanCol> {
        self.plan
            .iter()
            .flat_map(|p| p.cols.iter())
            .filter(move |c| (all_namespaces || !c.all_ns_only) && !self.columns[c.def].hide)
    }

    /// The least a table of this kind has to download. Health and metrics
    /// read whole objects, as does a column that is neither metadata nor
    /// mapped to a server Table column (`server:`).
    pub fn source(&self) -> DataSource {
        if self.health.is_some() || self.uses_metrics() {
            return DataSource::Full;
        }
        let mut source = DataSource::Metadata;
        for c in self.columns.iter().filter(|c| !c.hide) {
            if !c.reads_metadata_only() {
                if c.server.is_none() {
                    return DataSource::Full;
                }
                source = DataSource::ServerTable;
            }
        }
        source
    }

    /// Whether rows that show only the columns named in `shown` (with health,
    /// labels and whatever is in `metadata`) need more than the metadata of an
    /// object. A mixed-kind view shows few columns, so for kinds such as
    /// secrets and config maps it does not (#4248).
    pub fn needs_body(&self, shown: &[&str]) -> bool {
        self.health.is_some()
            || self
                .columns
                .iter()
                .any(|c| !c.hide && shown.contains(&c.name.as_str()) && !c.reads_metadata_only())
    }

    /// This descriptor reading its `server:` columns from the cells of a server
    /// Table with these columns, for [`Self::render_table_row`]. A column the
    /// server does not send renders empty.
    #[must_use]
    pub fn with_server_cells(&self, cols: &[ServerColumn]) -> Self {
        let mut d = self.clone();
        for c in &mut d.columns {
            if let Some(name) = &c.server {
                (c.path, c.func) = (None, None);
                let at = cols.iter().position(|s| s.name.eq_ignore_ascii_case(name));
                c.cell = Some(at.unwrap_or(cols.len()));
            }
        }
        // Cannot fail: the other sources were valid before.
        let _ = d.prepare();
        d
    }

    /// Whether any column needs metrics.
    pub fn uses_metrics(&self) -> bool {
        self.columns.iter().any(|c| c.metrics)
    }

    /// Whether [`Descriptor::prepare`] has run successfully.
    pub fn is_prepared(&self) -> bool {
        self.plan.is_some()
    }

    /// Render a raw object. `None` if the object has no name or the descriptor
    /// is not prepared.
    pub fn render(&self, obj: &Value, rc: &RenderCtx<'_>) -> Option<Row> {
        self.render_inner(obj, None, rc)
    }

    /// Only the cells of the `metrics` columns of `obj`, as `(index into
    /// [`Row::cells`], value)`: what a metrics poll can change in a row already
    /// rendered, without computing its status, labels or other columns. Empty if
    /// [`Self::render`] would return `None`.
    pub fn render_metrics(&self, obj: &Value, rc: &RenderCtx<'_>) -> Vec<(usize, CellValue)> {
        let Some(key) = ObjectKey::from_value(&self.gvr, obj) else {
            return Vec::new();
        };
        self.metric_cells(&key, obj, None, rc)
    }

    fn metric_cells(
        &self,
        key: &ObjectKey,
        obj: &Value,
        resources: Option<pod::Res>,
        rc: &RenderCtx<'_>,
    ) -> Vec<(usize, CellValue)> {
        let (metrics, pod_count) = self.metrics_for(key, obj, rc);
        let health = HealthReport::default();
        let ctx = Ctx {
            obj,
            metrics,
            pod_count,
            health: &health,
            cells: None,
            resources,
        };
        self.visible(rc.all_namespaces)
            .enumerate()
            .filter(|(_, c)| self.columns[c.def].metrics)
            .map(|(i, c)| (i, self.eval_col(c, &ctx)))
            .collect()
    }

    /// What [`Self::render_metrics_from`] needs of `obj`. `None` if this is
    /// not a pod or node table, or a metric column reads the object in a way
    /// only the whole object can answer.
    pub fn metrics_base(&self, obj: &Value) -> Option<MetricsBase> {
        let plan = self.plan.as_ref()?;
        let computed = plan
            .cols
            .iter()
            .filter(|c| self.columns[c.def].metrics)
            .all(|c| matches!(c.eval, Eval::Func(_)));
        if !computed || !self.gvr.group.is_empty() {
            return None;
        }
        match self.gvr.resource.as_str() {
            "pods" => Some(MetricsBase(Base::Pod(pod::pod_resources(obj)))),
            "nodes" => {
                let mut status = serde_json::Map::new();
                for field in ["capacity", "allocatable"] {
                    if let Some(v) = obj.pointer(&format!("/status/{field}")) {
                        status.insert(field.to_owned(), v.clone());
                    }
                }
                let slim = serde_json::json!({ "status": status });
                Some(MetricsBase(Base::Node(Box::new(slim))))
            }
            _ => None,
        }
    }

    /// [`Self::render_metrics`] of the object `namespace`/`name`, from what
    /// [`Self::metrics_base`] kept of it.
    pub fn render_metrics_from(
        &self,
        namespace: Option<&str>,
        name: &str,
        base: &MetricsBase,
        rc: &RenderCtx<'_>,
    ) -> Vec<(usize, CellValue)> {
        let key = ObjectKey::new(self.gvr.clone(), namespace.map(str::to_owned), name);
        let (obj, resources) = match &base.0 {
            Base::Pod(r) => (&Value::Null, Some(*r)),
            Base::Node(slim) => (&**slim, None),
        };
        self.metric_cells(&key, obj, resources, rc)
    }

    /// Only the cell of column `index` of [`Self::column_specs`], in a row
    /// that otherwise holds the object's key: enough to order rows by that
    /// column without rendering them. `None` if [`Self::render`] would return
    /// `None` or there is no such column.
    pub fn render_column(&self, obj: &Value, index: usize, rc: &RenderCtx<'_>) -> Option<Row> {
        let plan = self.plan.as_ref()?;
        let col = self.visible(rc.all_namespaces).nth(index)?;
        let key = ObjectKey::from_value(&self.gvr, obj)?;
        let (metrics, pod_count) = self.metrics_for(&key, obj, rc);
        let none = HealthReport::default();
        let mut ctx = Ctx {
            obj,
            metrics,
            pod_count,
            health: &none,
            cells: None,
            resources: None,
        };
        let report = plan.health.map_or_else(HealthReport::default, |f| f(&ctx));
        ctx.health = &report;
        Some(Row {
            key,
            cells: vec![self.eval_col(col, &ctx)],
            health: report.health,
            labels: k9rs_core::Labels::default(),
        })
    }

    /// Render many objects, skipping nameless ones.
    pub fn render_all(&self, objs: &[Value], rc: &RenderCtx<'_>) -> Vec<Row> {
        objs.iter().filter_map(|o| self.render(o, rc)).collect()
    }

    /// Render a server-side Table row against a descriptor from
    /// [`Descriptor::from_table_columns`].
    pub fn render_table_row(&self, row: &ServerRow, rc: &RenderCtx<'_>) -> Option<Row> {
        if row.object.pointer("/metadata/name").is_some() {
            return self.render_inner(&row.object, Some(&row.cells), rc);
        }
        let name = row.cells.first().and_then(Value::as_str)?;
        let synth = serde_json::json!({"metadata": {"name": name}});
        self.render_inner(&synth, Some(&row.cells), rc)
    }

    fn render_inner(
        &self,
        obj: &Value,
        cells: Option<&[Value]>,
        rc: &RenderCtx<'_>,
    ) -> Option<Row> {
        let plan = self.plan.as_ref()?;
        let key = ObjectKey::from_value(&self.gvr, obj)?;
        let (metrics, pod_count) = self.metrics_for(&key, obj, rc);
        let none = HealthReport::default();
        let mut ctx = Ctx {
            obj,
            metrics,
            pod_count,
            health: &none,
            cells,
            resources: None,
        };
        let report = plan.health.map_or_else(HealthReport::default, |f| f(&ctx));
        ctx.health = &report;

        let out: Vec<CellValue> = self
            .visible(rc.all_namespaces)
            .map(|c| self.eval_col(c, &ctx))
            .collect();
        Some(Row {
            key,
            cells: out,
            health: report.health,
            labels: Arc::new(labels_of(obj)),
        })
    }

    fn metrics_for(
        &self,
        key: &ObjectKey,
        obj: &Value,
        rc: &RenderCtx<'_>,
    ) -> (Option<crate::MetricsSample>, Option<usize>) {
        let Some(m) = rc.metrics else {
            return (None, None);
        };
        match self.gvr.resource.as_str() {
            "containers" => {
                let pod = ObjectKey::new(
                    Gvr::pods(),
                    obj.pointer("/pod/namespace")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    obj.pointer("/pod/name")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                );
                (m.container_sample(&pod, &key.name), None)
            }
            "nodes" => (m.sample(key), m.node_pod_count(&key.name)),
            _ => (m.sample(key), None),
        }
    }

    fn eval_col(&self, col: &PlanCol, ctx: &Ctx<'_>) -> CellValue {
        let def = &self.columns[col.def];
        match &col.eval {
            Eval::Func(f) => retype(f(ctx), def.ty),
            Eval::Path(p) => {
                if p.is_multi() && !def.first {
                    let vals = p.select(ctx.obj);
                    if vals.is_empty() {
                        return default_cell(def);
                    }
                    let parts: Vec<String> = vals.iter().filter_map(|v| scalar_text(v)).collect();
                    return CellValue::Text(parts.join(","));
                }
                coerce(p.first(ctx.obj), def)
            }
            Eval::Label(k) => coerce(
                ctx.obj.pointer("/metadata/labels").and_then(|l| l.get(k)),
                def,
            ),
            Eval::Annotation(k) => coerce(
                ctx.obj
                    .pointer("/metadata/annotations")
                    .and_then(|l| l.get(k)),
                def,
            ),
            Eval::Cell(i) => {
                let v = ctx.cells.and_then(|c| c.get(*i));
                match v {
                    Some(Value::String(s)) if def.ty != ColumnType::Text => {
                        CellValue::parse_typed(def.ty.kind(), s)
                    }
                    other => coerce(other, def),
                }
            }
        }
    }
}

/// Quantities produced by column functions take the column's declared
/// presentation (`cpu` / `memory` types render as millicores / MiB).
fn retype(cell: CellValue, ty: ColumnType) -> CellValue {
    match (cell, ty) {
        (CellValue::Quantity(q), ColumnType::Cpu) => CellValue::Cpu(q),
        (CellValue::Quantity(q), ColumnType::Memory) => CellValue::Memory(q),
        (other, _) => other,
    }
}

fn default_cell(def: &ColumnDef) -> CellValue {
    match (def.ty, def.default) {
        (ColumnType::Int, Some(n)) => CellValue::Int(n),
        (ColumnType::Bool, _) => CellValue::Bool(false),
        _ => CellValue::Missing,
    }
}

fn scalar_text(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        other => Some(other.to_string()),
    }
}

/// Coerce a JSON value to the column's declared type.
fn coerce(v: Option<&Value>, def: &ColumnDef) -> CellValue {
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return default_cell(def);
    };
    match def.ty {
        ColumnType::Text => scalar_text(v).map_or(CellValue::Missing, CellValue::Text),
        ColumnType::Int => v
            .as_i64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
            .map_or_else(|| default_cell(def), CellValue::Int),
        ColumnType::Quantity | ColumnType::Cpu | ColumnType::Memory => v
            .as_str()
            .and_then(|s| Quantity::parse(s).ok())
            .or_else(|| v.as_i64().map(|n| Quantity::from_units(i128::from(n))))
            .map_or(CellValue::Missing, |q| match def.ty {
                ColumnType::Cpu => CellValue::Cpu(q),
                ColumnType::Memory => CellValue::Memory(q),
                _ => CellValue::Quantity(q),
            }),
        ColumnType::Age => v
            .as_str()
            .and_then(|s| s.parse::<Timestamp>().ok())
            .map_or(CellValue::Missing, CellValue::Timestamp),
        ColumnType::Duration => v.as_i64().map_or(CellValue::Missing, |s| {
            CellValue::Duration(k9rs_core::SignedDuration::from_secs(s))
        }),
        ColumnType::Percent => v.as_f64().map_or(CellValue::Missing, CellValue::Percent),
        ColumnType::Bool => v
            .as_bool()
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            .map_or(CellValue::Missing, CellValue::Bool),
    }
}

/// Does `cell` match the declared column kind (or is it `Missing`)?
pub fn cell_matches_kind(cell: &CellValue, kind: ColumnKind) -> bool {
    matches!(
        (cell, kind),
        (CellValue::Missing, _)
            | (CellValue::Text(_), ColumnKind::Text)
            | (CellValue::Int(_), ColumnKind::Int)
            | (CellValue::Quantity(_), ColumnKind::Quantity)
            | (CellValue::Cpu(_), ColumnKind::Cpu)
            | (CellValue::Memory(_), ColumnKind::Memory)
            | (CellValue::Timestamp(_), ColumnKind::Timestamp)
            | (CellValue::Duration(_), ColumnKind::Duration)
            | (CellValue::Percent(_), ColumnKind::Percent)
            | (CellValue::Bool(_), ColumnKind::Bool)
    )
}

#[cfg(test)]
mod tests {
    use k9rs_core::{Gvr, ObjectKey};
    use serde_json::json;

    use super::RenderCtx;
    use crate::{MetricsSample, MetricsSet, Registry};

    #[test]
    fn usage_computed_from_the_kept_fields_matches_the_whole_object() {
        let reg = Registry::builtin();
        let pod = json!({"metadata": {"name": "p", "namespace": "n"}, "spec": {
            "initContainers": [{"name": "s", "restartPolicy": "Always",
                "resources": {"requests": {"cpu": "10m"}}}],
            "containers": [{"name": "a", "resources": {
                "requests": {"cpu": "100m", "memory": "1Mi"}, "limits": {"memory": "4Mi"}}}]}});
        let node = json!({"metadata": {"name": "p"}, "status": {
            "allocatable": {"cpu": "2", "memory": "1Gi", "nvidia.com/gpu": "1"},
            "capacity": {"nvidia.com/gpu": "2"}}});
        for (gvr, obj, ns) in [(Gvr::pods(), pod, Some("n")), (Gvr::nodes(), node, None)] {
            let d = reg.get(&gvr).expect("descriptor");
            let mut m = MetricsSet::new();
            let key = ObjectKey::new(gvr.clone(), ns.map(str::to_owned), "p");
            m.insert_object(key, MetricsSample::parse("50m", "2Mi"));
            let rc = RenderCtx {
                all_namespaces: true,
                metrics: Some(&m),
            };
            let base = d.metrics_base(&obj).expect("kept");
            let whole = d.render_metrics(&obj, &rc);
            assert!(!whole.is_empty(), "nothing was rendered");
            assert_eq!(d.render_metrics_from(ns, "p", &base, &rc), whole);
        }
    }
}
