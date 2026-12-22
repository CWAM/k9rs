//! The `:helm` views: live release and history tables, detail content and the
//! `helm` rollback / uninstall flows.
//!
//! The tables are fed by a **metadata-only** watch on secrets (helm's default
//! storage driver). Payloads are fetched one by one, only for the revisions a
//! view shows, and memoised in a [`DecodeCache`].
// TODO(phase-3): the ConfigMap storage driver, and a server-side `owner=helm`
// selector once `ReflectorManager` accepts one.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::stream::{self, StreamExt};
use k9rs_core::{Action, Delta, Gvr, Row, WatchEvent};
use k9rs_helm::rows;
use k9rs_helm::{
    DecodeCache, HelmAction, Release, ReleaseId, ReleaseIndex, ReleaseMeta, helm_cli_argv,
};
use k9rs_kube::SharedSubscription;
use k9rs_tui::{ConfirmDialog, KeyHint, TypeNameDialog};
use kube::Client;
use tokio::sync::mpsc::UnboundedSender;

use crate::actions::{Io, Runtime, suspended};
use crate::diff_view::{self, Gutter};

/// Decoded releases kept at most.
const CACHE: usize = 256;
/// Parallel payload fetches.
const FETCHES: usize = 8;
/// Watch events are batched for this long.
const FLUSH: Duration = Duration::from_millis(100);

/// What a helm view knows: the revisions and the payloads decoded so far.
pub struct HelmData {
    /// Revisions, from metadata.
    pub index: ReleaseIndex,
    /// Decoded payloads.
    pub cache: DecodeCache,
}

/// [`HelmData`] shared by a table task and the controller.
#[derive(Clone)]
pub struct SharedHelm(Arc<Mutex<HelmData>>);

impl Default for SharedHelm {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(HelmData {
            index: ReleaseIndex::new(),
            cache: DecodeCache::new(CACHE),
        })))
    }
}

impl SharedHelm {
    /// Lock the data.
    pub fn lock(&self) -> MutexGuard<'_, HelmData> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The resource helm stores releases in.
pub fn secrets_gvr() -> Gvr {
    Gvr::new("", "v1", "secrets")
}

/// Is `alias` one of k9s's names for the releases view?
pub fn is_helm_alias(alias: &str) -> bool {
    matches!(alias, "helm" | "hm" | "chart" | "charts")
}

/// The decoded payload of one revision, fetching the full secret if needed.
///
/// # Errors
/// The fetch or the decode failed (message for the flash line).
pub async fn load(
    client: &Client,
    data: &SharedHelm,
    meta: &ReleaseMeta,
) -> Result<Arc<Release>, String> {
    if let Some(r) = data.lock().cache.get(meta) {
        return Ok(r);
    }
    let fail = |e: String| format!("{}: {e}", meta.object_name);
    let obj = k9rs_kube::fetch::get_object(
        client,
        &secrets_gvr(),
        Some(&meta.id.namespace),
        &meta.object_name,
    )
    .await
    .map_err(|e| fail(e.to_string()))?;
    data.lock()
        .cache
        .get_or_decode(meta, &obj)
        .map_err(|e| fail(e.to_string()))
}

/// Which table to feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Page {
    /// Latest revision of every release.
    Releases,
    /// All revisions of one release.
    History(ReleaseId),
}

fn revisions(data: &HelmData, page: &Page) -> Vec<ReleaseMeta> {
    match page {
        Page::Releases => data.index.latest().cloned().collect(),
        Page::History(id) => data.index.history(id).into_iter().cloned().collect(),
    }
}

fn table_rows(data: &HelmData, page: &Page, view: &Gvr) -> Vec<Row> {
    revisions(data, page)
        .iter()
        .map(|m| {
            let rel = data.cache.get(m);
            let mut row = match page {
                Page::Releases => rows::release_row(m, rel.as_deref()),
                Page::History(_) => rows::history_row(m, rel.as_deref()),
            };
            row.key.gvr = view.clone();
            row
        })
        .collect()
}

/// Everything a helm table task needs.
pub struct TableArgs {
    /// The unique GVR the TUI view listens on.
    pub view: Gvr,
    /// Which table.
    pub page: Page,
    /// Metadata watch on secrets.
    pub sub: SharedSubscription,
    /// Shared index and cache.
    pub data: SharedHelm,
    /// API client.
    pub client: Client,
    /// Where actions go.
    pub tx: UnboundedSender<Action>,
}

/// Feed a helm table until the watch closes (or the task is aborted).
pub async fn run_table(mut a: TableArgs) {
    let cols = match a.page {
        Page::Releases => rows::release_columns(),
        Page::History(_) => rows::history_columns(),
    };
    let _ = a.tx.send(Action::SetColumns(a.view.clone(), cols));
    let send = |data: &SharedHelm| {
        let rows = table_rows(&data.lock(), &a.page, &a.view);
        let _ =
            a.tx.send(Action::TableDelta(a.view.clone(), Delta::reset(rows)));
    };
    // Payloads that could not be read: do not retry until they change.
    let mut broken: HashSet<(String, String)> = HashSet::new();
    let (mut synced, mut dirty) = (false, false);
    let mut tick = tokio::time::interval(FLUSH);
    loop {
        tokio::select! {
            ev = a.sub.rx.recv() => {
                let Some(ev) = ev else { break };
                match ev {
                    WatchEvent::Status(c) => { let _ = a.tx.send(Action::ConnState(c)); }
                    WatchEvent::Init => a.data.lock().index = ReleaseIndex::new(),
                    WatchEvent::InitApply(o) => { a.data.lock().index.apply(&o); }
                    WatchEvent::InitDone => { synced = true; dirty = true; }
                    WatchEvent::Apply(o) => dirty |= a.data.lock().index.apply(&o),
                    WatchEvent::Delete(o) => dirty |= a.data.lock().index.remove(&o),
                }
            }
            _ = tick.tick() => {
                if !(synced && dirty) {
                    continue;
                }
                dirty = false;
                send(&a.data);
                let missing: Vec<ReleaseMeta> = {
                    let data = a.data.lock();
                    revisions(&data, &a.page)
                        .into_iter()
                        .filter(|m| data.cache.get(m).is_none())
                        .filter(|m| !broken.contains(&(m.object_name.clone(), m.resource_version.clone())))
                        .take(CACHE)
                        .collect()
                };
                if missing.is_empty() {
                    continue;
                }
                let results: Vec<_> = stream::iter(missing)
                    .map(|m| {
                        let (client, data) = (&a.client, &a.data);
                        async move { (load(client, data, &m).await, m) }
                    })
                    .buffer_unordered(FETCHES)
                    .collect()
                    .await;
                for (res, m) in results {
                    if let Err(e) = res {
                        let _ = a.tx.send(Action::Error(e));
                        broken.insert((m.object_name, m.resource_version));
                    }
                }
                send(&a.data);
            }
        }
    }
}

/// What a helm detail view shows.
#[derive(Debug, Clone)]
pub enum Content {
    /// Values: all (chart defaults merged) or only the user's.
    Values {
        /// Computed values instead of user-supplied ones.
        all: bool,
    },
    /// The rendered manifest.
    Manifest,
    /// NOTES.txt.
    Notes,
    /// Changes since the given (previous) revision.
    Diff(Arc<Release>),
}

/// Title, text and gutter of a helm detail view.
pub fn render(rel: &Release, content: &Content) -> (String, String, Option<Gutter>) {
    let who = format!("{}/{}:{}", rel.namespace, rel.name, rel.version);
    match content {
        Content::Values { all } => {
            let which = if *all { "all" } else { "user" };
            let body = k9rs_helm::content::values_yaml(rel, *all);
            let text = format!("# {which} values; a toggles\n{body}");
            (format!("values {who}"), text, None)
        }
        Content::Manifest => (
            format!("manifest {who}"),
            k9rs_helm::manifest(rel).to_owned(),
            None,
        ),
        Content::Notes => (
            format!("notes {who}"),
            k9rs_helm::notes(rel).to_owned(),
            None,
        ),
        Content::Diff(prev) => {
            let title = format!("diff {who} vs :{}", prev.version);
            let d = k9rs_helm::diff(prev, rel);
            if d.is_empty() {
                (title, "no changes".to_owned(), None)
            } else {
                let (text, gutter) = diff_view::from_unified(&d);
                (title, text, Some(gutter))
            }
        }
    }
}

/// Footer hints of the releases and history tables.
pub fn hints(page: &Page, mutable: bool) -> Vec<KeyHint> {
    let mut h = Vec::new();
    if *page == Page::Releases {
        h.push(KeyHint::new("enter", "history"));
    }
    h.extend(
        [
            ("v", "values"),
            ("m", "manifest"),
            ("n", "notes"),
            ("shift-d", "diff"),
        ]
        .map(|(k, v)| KeyHint::new(k, v)),
    );
    if mutable {
        h.push(match page {
            Page::Releases => KeyHint::new("ctrl-d", "uninstall"),
            Page::History(_) => KeyHint::new("r", "rollback"),
        });
    }
    h
}

/// A confirmed `helm` mutation.
pub struct Mutation {
    /// Rollback or uninstall.
    pub action: HelmAction,
    /// The release.
    pub id: ReleaseId,
    /// `--kube-context`.
    pub context: String,
    /// `KUBECONFIG` of the child (empty: inherit).
    pub kubeconfig: String,
}

/// Ask for confirmation, then run `helm` with the terminal suspended.
pub async fn mutate(io: Io, rt: Runtime, m: Mutation) {
    let argv = helm_cli_argv(
        &m.action,
        &m.id.name,
        &m.id.namespace,
        Some(&m.context),
        None,
    );
    let lines = vec![argv.join(" ")];
    let confirmed = match &m.action {
        HelmAction::Uninstall => io
            .ask(TypeNameDialog::new(
                format!("Uninstall {}/{}", m.id.namespace, m.id.name),
                lines,
                m.id.name.clone(),
            ))
            .await
            .is_some(),
        HelmAction::Rollback { rev } => io
            .ask(ConfirmDialog::new(
                format!("Roll back {} to revision {rev}?", m.id.name),
                lines,
            ))
            .await
            .is_some(),
    };
    if !confirmed {
        return;
    }
    let kubeconfig = m.kubeconfig;
    let result = suspended(rt.suspend.as_ref(), move || {
        let mut cmd = std::process::Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .stderr(std::process::Stdio::piped())
            .stdin(std::process::Stdio::null());
        if !kubeconfig.is_empty() {
            cmd.env("KUBECONFIG", kubeconfig);
        }
        cmd.spawn().and_then(std::process::Child::wait_with_output)
    })
    .await;
    match result {
        Some(Ok(o)) if o.status.success() => io.status(format!("helm: {} done", m.id.name)),
        Some(Ok(o)) => io.error(format!("helm: {}", String::from_utf8_lossy(&o.stderr))),
        Some(Err(e)) => io.error(format!("cannot run helm: {e}")),
        None => io.error("the terminal could not be suspended"),
    }
}
