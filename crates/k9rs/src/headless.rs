//! The modes that set up no terminal and write no state: `--check`,
//! `--snapshot` and `info`. Everything they ask the API server is a read.
//!
//! The output formats and exit codes are a contract: ADR-0015.

// The probes, the snapshot's shape and the info sections are ideas from sofka
// (https://github.com/nklmilojevic/sofka, src/main.rs, src/snapshot.rs and src/diagnostics.rs
// @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević.

use std::io::Write as _;
use std::sync::Arc;

use k9rs_config::{Env, K9rsConfig, paths};
use k9rs_core::text::escape_untrusted;
use k9rs_core::{Align, ColumnSpec, Gvr, Row, Scope, Timestamp};
use k9rs_filter::{FilterSpec, LabelSelector};
use k9rs_kube::{ClusterSession, Discovery};
use k9rs_tui::ordered_rows;
use serde::Serialize;

use crate::cli::{Cli, Cmd, SnapshotFormat};
use crate::command::{self, Command, NsArg, ResourceCmd};
use crate::controller::{DISCOVERY_TTL, nav};
use crate::drill::RowFilter;
use crate::live;
use crate::multi::Namespaces;
use crate::startup::{self, Prepared};
use crate::{nsstate, user_config};

/// Everything is fine.
pub const OK: i32 = 0;
/// No connection or authentication, or the table cannot be listed.
pub const FAILED: i32 = 1;
/// The command line asks for something that does not exist.
pub const USAGE: i32 = 2;
/// `--check`: connected, but a probe failed.
pub const DEGRADED: i32 = 3;

/// The words `--check` resolves.
const ALIASES: [&str; 7] = ["pods", "po", "deploy", "svc", "no", "ns", "cm"];

/// Why a mode ended early.
#[derive(Debug)]
enum Fail {
    Usage(String),
    Failed(String),
}

/// Run the headless mode `cli` asks for; the result is the exit code.
pub async fn run(cli: Cli) -> i32 {
    let done = match (&cli.cmd, cli.snapshot) {
        (Some(Cmd::Info { .. }), None) if !cli.check => info(&cli).await,
        (None, Some(format)) => snapshot(&cli, format).await,
        (None, None) => check(&cli).await,
        _ => Err(Fail::Usage(
            "--check and --snapshot take no subcommand".to_owned(),
        )),
    };
    match done {
        Ok(code) => code,
        Err(Fail::Usage(why)) => complain(&why, USAGE),
        Err(Fail::Failed(why)) => complain(&why, FAILED),
    }
}

fn complain(why: &str, code: i32) -> i32 {
    // A closed pipe is the reader's business.
    let _ = writeln!(std::io::stderr(), "error: {}", one_line(why));
    code
}

fn print(text: &str) {
    let _ = std::io::stdout().write_all(text.as_bytes());
}

/// `s` with nothing that could drive a terminal or break a line.
fn one_line(s: &str) -> String {
    escape_untrusted(s).replace(['\n', '\t'], " ")
}

/// The settings of this run, as the TUI would start with them.
struct Setup {
    ready: Prepared,
    /// `--context`, else `@context`, else the current one.
    context: Option<String>,
    namespace: Option<NsArg>,
}

impl Setup {
    fn load(cli: &Cli) -> Result<Self, Fail> {
        let env = Env::from_process();
        let loaded = K9rsConfig::load(&env);
        let ready =
            startup::prepare(cli, &env, loaded).map_err(|e| Fail::Failed(format!("{e:#}")))?;
        let context = ready
            .ccfg
            .context
            .clone()
            .or_else(|| ready.ccfg.kubeconfigs.current_context().map(str::to_owned));
        let namespace = ready.ccfg.namespace.clone();
        let mut setup = Self {
            ready,
            context,
            namespace,
        };
        setup.load_user_files();
        for p in &setup.ready.problems {
            let _ = writeln!(
                std::io::stderr(),
                "warning: {}",
                one_line(&format!("{p:?}"))
            );
        }
        Ok(setup)
    }

    fn cluster(&self) -> String {
        let name = self.context.as_deref().unwrap_or_default();
        let info = self.ready.ccfg.kubeconfigs.context(name);
        info.map_or_else(|| name.to_owned(), |c| c.cluster)
    }

    /// Aliases, views and sorting of the context.
    fn load_user_files(&mut self) {
        let cluster = self.cluster();
        let user = user_config::load(
            self.ready.ccfg.config_dir.as_deref(),
            self.context.as_deref().map(|c| (cluster.as_str(), c)),
            &self.ready.keys,
        );
        self.ready.ccfg.apply_user_settings(user);
    }

    async fn connect(&self) -> Result<ClusterSession, String> {
        let ccfg = &self.ready.ccfg;
        let context = self.context.as_deref();
        if let Some(name) = context.filter(|n| ccfg.kubeconfigs.needs_terminal(n)) {
            return Err(format!(
                "the credential plugin of context {name:?} needs a terminal \
                 (interactiveMode: Always), which this mode never gives it"
            ));
        }
        let options = user_config::connect_options(
            &ccfg.kubeconfigs,
            ccfg.config_dir.as_deref(),
            context,
            &ccfg.connect,
        )?;
        ClusterSession::connect_with(&ccfg.kubeconfigs, context, &options)
            .await
            .map_err(|e| match e {
                k9rs_kube::error::Error::Connect(kube::Error::Auth(_)) => {
                    format!("{e} (a credential plugin cannot prompt here)")
                }
                e => e.to_string(),
            })
    }

    /// The namespaces a table opens with on this context.
    fn namespaces(&self, session: &ClusterSession) -> Namespaces {
        nsstate::starting(
            self.namespace.clone(),
            self.ready.ccfg.state_path.as_deref(),
            &self.cluster(),
            session.context_name().unwrap_or("default"),
            session.default_namespace(),
        )
    }

    /// Bound `work` by the connection timeout.
    async fn within<T>(
        &self,
        what: &str,
        work: impl Future<Output = Result<T, String>>,
    ) -> Result<T, String> {
        let after = self.ready.ccfg.connect.timeout;
        tokio::time::timeout(after, work)
            .await
            .unwrap_or_else(|_| Err(format!("{what}: no answer within {after:?}")))
    }

    async fn discover(&self, session: &ClusterSession) -> Result<Discovery, String> {
        self.within("discovery", async {
            Discovery::fetch(session.client())
                .await
                .map_err(|e| e.to_string())
        })
        .await
    }

    /// The discovery the TUI cached, if fresh. It is read, never written.
    async fn cached_discovery(&self, session: &ClusterSession) -> Option<Discovery> {
        let dir = self.ready.ccfg.cache_dir.as_deref()?;
        let key = session.context_name().unwrap_or("default");
        Discovery::cached(dir, key, DISCOVERY_TTL).await
    }
}

// ---------------------------------------------------------------- --check

async fn check(cli: &Cli) -> Result<i32, Fail> {
    let setup = Setup::load(cli)?;
    let (lines, code) = check_lines(&setup).await;
    print(&lines);
    Ok(code)
}

/// The `key: value` report and the exit code.
async fn check_lines(setup: &Setup) -> (String, i32) {
    let mut out = String::new();
    let mut put = |key: &str, value: &str| {
        out.push_str(&format!("{key}: {}\n", one_line(value)));
    };
    let context = setup.context.clone().unwrap_or_default();
    let server = setup
        .ready
        .ccfg
        .kubeconfigs
        .context(&context)
        .and_then(|c| c.server)
        .map(|s| without_userinfo(&s))
        .unwrap_or_default();
    let connected = async {
        let session = setup.connect().await?;
        let discovery = setup.discover(&session).await?;
        Ok::<_, String>((session, discovery))
    }
    .await;
    let (session, discovery) = match connected {
        Ok(c) => c,
        Err(why) => {
            put("connected", "no");
            put("context", &context);
            put("cluster", &setup.cluster());
            put("server", &server);
            put("error", &why);
            return (out, FAILED);
        }
    };
    let mut degraded = Vec::new();
    let version = session.server_version();
    let namespaces = setup.namespaces(&session);
    put("connected", "yes");
    put("context", &context);
    put("cluster", &setup.cluster());
    put("server", &server);
    put(
        "kubernetes",
        version.map_or("unknown", |v| v.git_version.as_str()),
    );
    put("namespace", &namespaces.label());
    put("kinds", &discovery.len().to_string());
    let failed = discovery.failed_groups();
    if failed.is_empty() {
        put("unread API groups", "none");
    } else {
        put("unread API groups", &failed.join(", "));
        degraded.push("API groups");
    }
    let mut unresolved = false;
    for alias in ALIASES {
        let found = command::resolve_kind(&discovery, &setup.ready.ccfg.aliases, alias);
        unresolved |= found.is_none();
        let value = found.map_or_else(|| "unresolved".to_owned(), |g| g.to_string());
        put(&format!("resolve {alias}"), &value);
    }
    if unresolved {
        degraded.push("resolve");
    }
    match setup.within("namespaces", namespace_count(&session)).await {
        Ok(n) => put("namespaces", &n),
        Err(why) => {
            put("namespaces", &why);
            degraded.push("namespaces");
        }
    }
    let what = format!("pods in {}", namespaces.label());
    let probe = async {
        let mut watch = nav::watch(session.reflectors(), &Gvr::pods(), &namespaces, true);
        live::initial_list(&mut watch, |_| {}).await
    };
    match setup.within("pods watch", probe).await {
        Ok(()) => put("watch", &format!("ok ({what})")),
        Err(why) => {
            put("watch", &format!("failed ({what}): {why}"));
            degraded.push("watch");
        }
    }
    if degraded.is_empty() {
        put("status", "ok");
        (out, OK)
    } else {
        put("status", &format!("degraded ({})", degraded.join(", ")));
        (out, DEGRADED)
    }
}

/// How many namespaces may be listed.
async fn namespace_count(session: &ClusterSession) -> Result<String, String> {
    let namespaces = Gvr::core("v1", "namespaces");
    match k9rs_kube::fetch::fetch_table(session.client(), &namespaces, None, None, None).await {
        Ok(table) => {
            let rows = table.get("rows").and_then(serde_json::Value::as_array);
            Ok(rows.map_or(0, Vec::len).to_string())
        }
        Err(k9rs_kube::error::Error::Connect(kube::Error::Api(s))) if s.code == 403 => {
            Err("not permitted".to_owned())
        }
        Err(e) => Err(format!("error: {e}")),
    }
}

/// A server URL without the credentials it may carry.
fn without_userinfo(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    format!("{scheme}://{host}{path}")
}

// ------------------------------------------------------------- info

async fn info(cli: &Cli) -> Result<i32, Fail> {
    let offline = matches!(cli.cmd, Some(Cmd::Info { offline: true }));
    let env = Env::from_process();
    let mut out = String::new();
    let mut put = |key: &str, value: &str| {
        out.push_str(&format!("{key}: {}\n", one_line(value)));
    };
    let dir = |d: Option<std::path::PathBuf>| {
        d.map_or_else(|| "none".to_owned(), |d| d.display().to_string())
    };
    put("version", env!("CARGO_PKG_VERSION"));
    put("commit", env!("K9RS_COMMIT"));
    put("target", env!("K9RS_TARGET"));
    // There are none yet (ADR-0007).
    put("features", "none");
    put("config dir", &dir(paths::config_dir_in(&env)));
    put("state dir", &dir(paths::state_dir_in(&env)));
    let setup = Setup::load(cli);
    match &setup {
        Ok(s) => {
            let kubeconfigs = &s.ready.ccfg.kubeconfigs;
            for file in kubeconfigs.sources() {
                put("kubeconfig", &file.display().to_string());
            }
            put(
                "current context",
                kubeconfigs.current_context().unwrap_or("none"),
            );
        }
        Err(Fail::Usage(why) | Fail::Failed(why)) => put("kubeconfig", why),
    }
    print(&out);
    if offline {
        return Ok(OK);
    }
    let (lines, code) = check_lines(&setup?).await;
    print(&lines);
    Ok(code)
}

// ---------------------------------------------------------------- --snapshot

/// One table at one moment.
#[derive(Debug, Serialize)]
struct Snapshot {
    captured_at: String,
    context: String,
    cluster: String,
    /// `all`, `ns` or `ns1,ns2`; empty for cluster-scoped kinds.
    namespace: String,
    resource: String,
    filter: String,
    columns: Vec<String>,
    rows: Vec<Vec<String>>,
    #[serde(skip)]
    right: Vec<bool>,
}

impl Snapshot {
    /// The cells of the columns a table shows (not the wide ones), escaped.
    fn cells(columns: &[ColumnSpec], rows: &[Arc<Row>], now: Timestamp) -> Self {
        let shown: Vec<(usize, &ColumnSpec)> = columns
            .iter()
            .enumerate()
            .filter(|(_, c)| !c.wide)
            .collect();
        let cells = |row: &Arc<Row>| {
            let cell = |i: &usize| row.cells.get(*i).map(|c| c.display(now));
            shown
                .iter()
                .map(|(i, _)| one_line(&cell(i).unwrap_or_default()))
                .collect()
        };
        Self {
            captured_at: now.to_string(),
            context: String::new(),
            cluster: String::new(),
            namespace: String::new(),
            resource: String::new(),
            filter: String::new(),
            columns: shown.iter().map(|(_, c)| one_line(&c.name)).collect(),
            right: shown.iter().map(|(_, c)| c.align == Align::Right).collect(),
            rows: rows.iter().map(cells).collect(),
        }
    }

    fn render(&self, format: SnapshotFormat) -> Result<String, Fail> {
        let failed = |e: &dyn std::fmt::Display| Fail::Failed(format!("cannot serialise: {e}"));
        Ok(match format {
            SnapshotFormat::Text => self.text(),
            SnapshotFormat::Json => {
                serde_json::to_string_pretty(self).map_err(|e| failed(&e))? + "\n"
            }
            SnapshotFormat::Yaml => serde_saphyr::to_string(self).map_err(|e| failed(&e))?,
        })
    }

    /// Aligned columns, two spaces apart, under their names.
    fn text(&self) -> String {
        let lines = || std::iter::once(&self.columns).chain(&self.rows);
        let widths: Vec<usize> = (0..self.columns.len())
            .map(|i| {
                lines()
                    .map(|l| l.get(i).map_or(0, |c| c.chars().count()))
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        let mut out = String::new();
        for cells in lines() {
            let mut line = String::new();
            for ((cell, &width), &right) in cells.iter().zip(&widths).zip(&self.right) {
                if right {
                    line.push_str(&format!("{cell:>width$}  "));
                } else {
                    line.push_str(&format!("{cell:<width$}  "));
                }
            }
            out.push_str(line.trim_end());
            out.push('\n');
        }
        out
    }
}

/// The resource list `-c` asks for, as the `:` prompt reads it.
fn requested(line: &str, setup: &Setup) -> Result<ResourceCmd, Fail> {
    let ccfg = &setup.ready.ccfg;
    let expanded = command::expand_aliases(line, &ccfg.aliases).map_err(Fail::Usage)?;
    let only_tables = || Fail::Usage(format!("{line:?}: --snapshot prints a resource table only"));
    let named = |name: &str| ResourceCmd {
        resource: name.to_owned(),
        ..ResourceCmd::default()
    };
    let r = match command::parse(&expanded) {
        Some(Command::Resource(r)) => r,
        Some(Command::Crd) => named("customresourcedefinitions"),
        Some(Command::Ns(None)) => named("namespaces"),
        Some(Command::Invalid(usage)) => return Err(Fail::Usage(usage)),
        _ => return Err(only_tables()),
    };
    if crate::helm_view::is_helm_alias(&r.resource) {
        return Err(only_tables());
    }
    if r.resource.contains(',') || ccfg.views.contains_key(&r.resource) {
        return Err(Fail::Usage(
            "--snapshot prints one kind, not a mixed view".to_owned(),
        ));
    }
    Ok(r)
}

/// `unknown resource`, with the closest name discovery has.
fn unknown(discovery: &Discovery, name: &str) -> Fail {
    let wanted = name.to_lowercase();
    let closest = discovery
        .iter()
        .flat_map(|(gvr, info)| info.short_names.iter().chain([&gvr.resource]))
        .map(|n| (strsim::damerau_levenshtein(&wanted, n), n))
        .min()
        .filter(|(distance, _)| *distance <= 1.max(wanted.chars().count() / 3));
    let hint = closest.map_or_else(
        || "see `:aliases` in the UI".to_owned(),
        |(_, n)| format!("did you mean {n:?}?"),
    );
    Fail::Usage(format!("unknown resource {name:?}; {hint}"))
}

async fn snapshot(cli: &Cli, format: SnapshotFormat) -> Result<i32, Fail> {
    let mut setup = Setup::load(cli)?;
    let line = cli.command.as_deref().unwrap_or_default();
    let r = requested(line, &setup)?;
    // As `:pods @ctx`: the other context starts with its own namespace.
    if let Some(context) = &r.context {
        setup.context = Some(context.clone());
        setup.namespace = None;
        setup.load_user_files();
    }
    let filter = RowFilter::of(r.selector.as_deref(), r.fields.as_deref());
    if let Some(selector) = &r.selector {
        LabelSelector::parse(selector).map_err(|e| Fail::Usage(format!("-l: {e}")))?;
    }
    let session = setup.connect().await.map_err(Fail::Failed)?;
    let resolve = |d: &Discovery| command::resolve_kind(d, &setup.ready.ccfg.aliases, &r.resource);
    let cached = setup.cached_discovery(&session).await;
    // No cache, or one older than the kind: ask the server.
    let (discovery, gvr) = if let Some(found) = cached.and_then(|d| resolve(&d).map(|g| (d, g))) {
        found
    } else {
        let d = setup.discover(&session).await.map_err(Fail::Failed)?;
        let gvr = resolve(&d).ok_or_else(|| unknown(&d, &r.resource))?;
        (d, gvr)
    };
    let ccfg = &setup.ready.ccfg;
    let namespaced = discovery
        .get(&gvr)
        .map(|i| i.namespaced)
        .or_else(|| ccfg.registry.get(&gvr).map(|d| d.namespaced))
        .unwrap_or(true);
    let listed = if namespaced {
        let asked = r.namespace.clone().map(Namespaces::from);
        asked.unwrap_or_else(|| setup.namespaces(&session))
    } else {
        Scope::Cluster.into()
    };
    // The configured default applies unless a filter was typed.
    let text = r
        .filter
        .clone()
        .or_else(|| ccfg.default_filters.get(&gvr.resource).cloned())
        .unwrap_or_default();
    let spec = FilterSpec::parse(&text).map_err(|e| Fail::Usage(format!("filter: {e}")))?;
    let desc = ccfg.registry.for_gvr(&gvr).map(|d| Arc::new(d.clone()));
    let table = live::once(live::Once {
        session: &session,
        gvr: gvr.clone(),
        listed: listed.clone(),
        namespaced,
        desc,
        filter,
        count_pods: !ccfg.settings.disable_pod_counting,
    });
    let (columns, rows) = setup
        .within(&gvr.resource, table)
        .await
        .map_err(Fail::Failed)?;

    // As the table view: the configured sort, else by name.
    let named = |name: &str| columns.iter().position(|c| c.name == name);
    let sort = ccfg.sorts.get(&gvr).and_then(|s| {
        let column = named(&s.column)?;
        Some((column, s.descending(&ccfg.registry, &gvr)))
    });
    let (column, descending) = sort.unwrap_or_else(|| (named("NAME").unwrap_or(0), false));
    let now = Timestamp::now();
    let rows = ordered_rows(rows, column, descending, spec, now);

    let restrictions = [
        r.selector.as_ref().map(|s| format!("-l {s}")),
        r.fields.as_ref().map(|f| format!("--fields {f}")),
        (!text.is_empty()).then(|| format!("/{text}")),
    ];
    let snapshot = Snapshot {
        context: one_line(session.context_name().unwrap_or_default()),
        cluster: one_line(&setup.cluster()),
        namespace: if namespaced {
            one_line(&listed.label())
        } else {
            String::new()
        },
        resource: one_line(&gvr.to_string()),
        filter: one_line(
            &restrictions
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" "),
        ),
        ..Snapshot::cells(&columns, &rows, now)
    };
    print(&snapshot.render(format)?);
    Ok(OK)
}

#[cfg(test)]
mod tests {
    use k9rs_core::{CellValue, Health, Labels, ObjectKey};

    use super::*;

    #[test]
    fn credentials_are_cut_from_the_server_url() {
        assert_eq!(without_userinfo("https://u:p@h:6443/x"), "https://h:6443/x");
        assert_eq!(without_userinfo("https://h:6443"), "https://h:6443");
    }

    #[test]
    fn text_is_aligned_escaped_and_without_wide_columns() {
        let now: Timestamp = "2026-01-02T00:00:00Z".parse().expect("time");
        let then: Timestamp = "2026-01-01T00:00:00Z".parse().expect("time");
        let mut wide = ColumnSpec::text("IP");
        wide.wide = true;
        let mut restarts = ColumnSpec::text("RESTARTS");
        restarts.align = Align::Right;
        let columns = [
            ColumnSpec::text("NAME"),
            restarts,
            wide,
            ColumnSpec::text("AGE"),
        ];
        let row = |name: &str, n: i64| {
            Arc::new(Row {
                key: ObjectKey::new(Gvr::pods(), None, name),
                cells: vec![
                    CellValue::Text(name.to_owned()),
                    CellValue::Int(n),
                    CellValue::Text("10.0.0.1".to_owned()),
                    CellValue::Timestamp(then),
                ],
                health: Health::Ok,
                labels: Labels::default(),
            })
        };
        let rows = [row("web", 12), row("evil\x1b[31m\nname", 0)];
        let snapshot = Snapshot::cells(&columns, &rows, now);
        insta::assert_snapshot!(snapshot.text());
    }
}
