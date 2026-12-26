//! The `:helm` views: live release and history tables, detail content and the
//! `helm` rollback / uninstall flows.
//!
//! The tables are fed by **metadata-only** watches on secrets (helm's default
//! storage driver) and config maps (`HELM_DRIVER=configmap`), both restricted
//! to `owner=helm` by the API server. Payloads are fetched one by one, only for
//! the revisions a view shows, and memoised in a [`DecodeCache`].

use crate::multi::{Namespaces, Watch};
use k9rs_kube::{ReflectorManager, SharedEvent};
use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::stream::{self, StreamExt};
use k9rs_core::{Action, ConnState, Delta, Gvr, Row, Scope};
use k9rs_helm::rows;
use k9rs_helm::{
    DecodeCache, Driver, HelmAction, Release, ReleaseId, ReleaseIndex, ReleaseMeta, helm_cli_argv,
};
use k9rs_tui::{ConfirmDialog, DetailFeed, DetailUpdate, KeyHint, TypeNameDialog};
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

/// The resource `driver` stores releases in.
pub fn storage_gvr(driver: Driver) -> Gvr {
    let resource = match driver {
        Driver::Secret => "secrets",
        Driver::ConfigMap => "configmaps",
    };
    Gvr::new("", "v1", resource)
}

/// The metadata watches behind a helm view, one per storage driver.
pub struct Storage {
    secrets: Watch,
    config_maps: Watch,
}

impl Storage {
    /// Watch the release records in `namespaces`. `selector` must keep them to
    /// helm's own (`owner=helm`, possibly narrowed further).
    pub fn subscribe(mgr: &ReflectorManager, namespaces: &Namespaces, selector: &str) -> Self {
        Self::subscribe_listed(mgr, [Some(namespaces), Some(namespaces)], selector)
    }

    /// [`Self::subscribe`] where each driver (secrets, config maps) has its own
    /// namespaces; `None` for a resource that may not be listed.
    pub fn subscribe_listed(
        mgr: &ReflectorManager,
        [secrets, config_maps]: [Option<&Namespaces>; 2],
        selector: &str,
    ) -> Self {
        let watch = |driver, namespaces: Option<&Namespaces>| {
            Watch::new(
                namespaces
                    .map(Namespaces::scopes)
                    .unwrap_or_default()
                    .iter()
                    .map(|s| mgr.subscribe_metadata_selected(&storage_gvr(driver), s, selector))
                    .collect(),
            )
        };
        Self {
            secrets: watch(Driver::Secret, secrets),
            config_maps: watch(Driver::ConfigMap, config_maps),
        }
    }

    /// The next event of either driver. `None` once both watches have ended.
    async fn recv(&mut self) -> Option<(Driver, SharedEvent)> {
        tokio::select! {
            Some(e) = self.secrets.recv() => Some((Driver::Secret, e)),
            Some(e) = self.config_maps.recv() => Some((Driver::ConfigMap, e)),
            else => None,
        }
    }
}

/// Keeps a [`ReleaseIndex`] up to date from [`Storage`] events.
#[derive(Default)]
struct Feed {
    /// Drivers that may not be listed.
    forbidden: HashSet<Driver>,
    /// The state of each driver's watch.
    conn: [ConnState; 2],
    synced: bool,
}

impl Feed {
    /// Apply one event. Returns whether the index changed and what to tell the UI.
    fn apply(
        &mut self,
        index: &mut ReleaseIndex,
        driver: Driver,
        ev: SharedEvent,
    ) -> (bool, Option<Action>) {
        let changed = match ev {
            SharedEvent::Status(c) => return (false, Some(self.status(driver, c))),
            SharedEvent::Init => {
                index.clear(driver);
                false
            }
            SharedEvent::InitApply(o) => {
                index.apply_as(&o.value(), driver);
                false
            }
            SharedEvent::InitDone => {
                self.synced = true;
                true
            }
            SharedEvent::Apply(o) => index.apply_as(&o.value(), driver),
            SharedEvent::Delete(o) => index.remove_as(&o, driver),
        };
        (changed && self.synced, None)
    }

    /// A user allowed to read only one of the two resources still sees what is
    /// in it: the header reports `Forbidden` only when both are refused.
    fn status(&mut self, driver: Driver, c: ConnState) -> Action {
        let refused = matches!(c, ConnState::Forbidden(_));
        self.conn[usize::from(driver == Driver::ConfigMap)] = c;
        if refused {
            self.forbidden.insert(driver);
        }
        if !refused || self.forbidden.len() == 2 {
            Action::ConnState(crate::live::combined(self.conn.iter()))
        } else {
            Action::Status(format!(
                "helm: may not list {}; releases stored there are not shown",
                storage_gvr(driver).resource
            ))
        }
    }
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
        &storage_gvr(meta.driver),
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
    let view = Arc::new(view.clone());
    revisions(data, page)
        .iter()
        .map(|m| {
            let rel = data.cache.get(m);
            let mut row = match page {
                Page::Releases => rows::release_row(m, rel.as_deref()),
                Page::History(_) => rows::history_row(m, rel.as_deref()),
            };
            row.key.gvr = Arc::clone(&view);
            row
        })
        .collect()
}

/// What a revision diff view follows.
pub struct DiffSource {
    /// Where the watches come from.
    pub mgr: ReflectorManager,
    /// API client.
    pub client: Client,
    /// Decoded payloads are shared with the table.
    pub data: SharedHelm,
    /// The release.
    pub id: ReleaseId,
    /// The revision to compare with its predecessor; `None`: the latest.
    pub revision: Option<u32>,
}

/// The revision a diff shows and the one before it.
fn diff_pair(
    index: &ReleaseIndex,
    id: &ReleaseId,
    revision: Option<u32>,
) -> Option<(ReleaseMeta, ReleaseMeta)> {
    let new = match revision {
        Some(rev) => index.revision(id, rev),
        None => index.latest_of(id),
    }?;
    let old = index
        .history(id)
        .into_iter()
        .rev()
        .find(|m| m.revision < new.revision)?;
    Some((old.clone(), new.clone()))
}

/// Keep a revision diff current: republish it when the release's records change.
pub async fn follow_diff(source: DiffSource, feed: DetailFeed, tx: UnboundedSender<Action>) {
    let namespace = Scope::Namespace(source.id.namespace.clone());
    let selector = format!("owner=helm,name={}", source.id.name);
    let mut storage = Storage::subscribe(&source.mgr, &namespace.into(), &selector);
    let mut state = Feed::default();
    let mut index = ReleaseIndex::new();
    let mut dirty = false;
    let mut tick = tokio::time::interval(FLUSH);
    let mut shown = None;
    loop {
        tokio::select! {
            ev = storage.recv() => {
                let Some((driver, ev)) = ev else { break };
                dirty |= state.apply(&mut index, driver, ev).0;
            }
            _ = tick.tick() => {
                if !std::mem::take(&mut dirty) {
                    continue;
                }
                let pair = diff_pair(&index, &source.id, source.revision);
                if pair == shown {
                    continue;
                }
                shown.clone_from(&pair);
                let update = match pair {
                    Some((old, new)) => diff_update(&source, &old, &new).await,
                    None => Ok(DetailUpdate {
                        title: None,
                        text: "the revisions compared here are gone\n".to_owned(),
                        gutter: Vec::new(),
                    }),
                };
                match update {
                    Ok(update) => {
                        feed.publish(update);
                        let _ = tx.send(Action::Render);
                    }
                    Err(e) => {
                        let _ = tx.send(Action::Error(e));
                    }
                }
            }
        }
    }
}

async fn diff_update(
    source: &DiffSource,
    old: &ReleaseMeta,
    new: &ReleaseMeta,
) -> Result<DetailUpdate, String> {
    let old = load(&source.client, &source.data, old).await?;
    let new = load(&source.client, &source.data, new).await?;
    let (title, text, gutter) = render(&new, &Content::Diff(old));
    Ok(DetailUpdate {
        title: Some(title),
        text,
        gutter: gutter.unwrap_or_default(),
    })
}

/// Everything a helm table task needs.
pub struct TableArgs {
    /// The unique GVR the TUI view listens on.
    pub view: Gvr,
    /// Which table.
    pub page: Page,
    /// The release records.
    pub storage: Storage,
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
    let mut feed = Feed::default();
    let mut dirty = false;
    let mut tick = tokio::time::interval(FLUSH);
    loop {
        tokio::select! {
            ev = a.storage.recv() => {
                let Some((driver, ev)) = ev else { break };
                let (changed, action) = feed.apply(&mut a.data.lock().index, driver, ev);
                dirty |= changed;
                if let Some(action) = action {
                    // The feed reports its watches; they feed this view only.
                    let action = match action {
                        Action::ConnState(c) => Action::ViewConn(a.view.clone(), c),
                        other => other,
                    };
                    let _ = a.tx.send(action);
                }
            }
            _ = tick.tick() => {
                if !dirty {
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
    /// Where the release is stored (`HELM_DRIVER` of the child).
    pub driver: Driver,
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
    if !confirmed || !io.writable(false, "helm changes") {
        return;
    }
    let kubeconfig = m.kubeconfig;
    let driver = match m.driver {
        Driver::Secret => "secret",
        Driver::ConfigMap => "configmap",
    };
    let result = suspended(rt.suspend.as_ref(), move || {
        let mut cmd = std::process::Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .stderr(std::process::Stdio::piped())
            .stdin(std::process::Stdio::null())
            .env("HELM_DRIVER", driver);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_forbidden_storage_is_a_note_and_two_are_a_state() {
        let mut feed = Feed::default();
        let mut index = ReleaseIndex::new();
        let refused = || SharedEvent::Status(ConnState::Forbidden("no".into()));
        let (_, first) = feed.apply(&mut index, Driver::ConfigMap, refused());
        assert!(matches!(first, Some(Action::Status(m)) if m.contains("configmaps")));
        let (_, second) = feed.apply(&mut index, Driver::Secret, refused());
        assert!(matches!(
            second,
            Some(Action::ConnState(ConnState::Forbidden(_)))
        ));
    }
}
