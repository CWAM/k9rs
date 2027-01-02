//! API discovery: which resources the cluster serves, and how to name them.
//!
//! [`Discovery::fetch`] uses *aggregated discovery* (two requests: `/api` and
//! `/apis` with the `apidiscovery.k8s.io` media type, Kubernetes ≥ 1.26) and falls
//! back to the classic per-group-version endpoints. kube's own `Discovery` drops
//! short names, singulars and categories, so this module parses the documents
//! itself.
//!
//! [`Discovery::resolve`] maps user input (`po`, `deploy`, `Deployment`,
//! `deployments.apps`, `crd`…) to a [`Gvr`]. [`Discovery::watch_changes`] watches
//! `CustomResourceDefinition` and `APIService` objects and emits
//! [`DiscoveryChanged`] so callers can call [`Discovery::refresh_group`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use k9rs_core::{Gvr, Scope, WatchEvent};
use kube::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::error::{Error, Result};
use crate::fetch::get_text;
use crate::reflector::{ReflectorManager, SharedSubscription};

/// What discovery knows about one served resource version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiResourceInfo {
    /// Kind, e.g. `Deployment`.
    pub kind: String,
    /// `true` for namespaced resources.
    pub namespaced: bool,
    /// Supported verbs (`list`, `watch`, `get`, …).
    pub verbs: Vec<String>,
    /// Short names (`deploy`).
    pub short_names: Vec<String>,
    /// Singular name (`deployment`); may be empty on old servers.
    pub singular: String,
    /// Categories (`all`).
    pub categories: Vec<String>,
    /// `true` if this is the group's preferred version.
    pub preferred: bool,
}

impl ApiResourceInfo {}

/// Emitted when the set of served APIs of `group` (`""` = core) may have changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryChanged(pub String);

/// Discovered resources and the alias index.
#[derive(Debug, Clone, Default)]
pub struct Discovery {
    resources: BTreeMap<Gvr, ApiResourceInfo>,
    aliases: HashMap<String, Gvr>,
    fetched_at: Option<SystemTime>,
    failed: Vec<String>,
}

const ACCEPT_AGGREGATED: &str = "application/json;g=apidiscovery.k8s.io;v=v2;as=APIGroupDiscoveryList,application/json;g=apidiscovery.k8s.io;v=v2beta1;as=APIGroupDiscoveryList,application/json";

impl Discovery {
    /// Run discovery against the cluster.
    pub async fn fetch(client: &Client) -> Result<Self> {
        let (mut found, failed) = match fetch_aggregated(client).await {
            Ok(Some(f)) => f,
            Ok(None) => fetch_legacy(client, None).await?,
            Err(e) => {
                tracing::debug!(error = %e, "aggregated discovery failed, falling back");
                fetch_legacy(client, None).await?
            }
        };
        found.sort_by(|a, b| a.0.cmp(&b.0));
        let mut out = Self::from_entries(found, Some(SystemTime::now()));
        out.failed = failed;
        Ok(out)
    }

    /// Re-run discovery for one `group` only (`""` = core) and replace its entries.
    /// Groups that no longer exist are removed.
    pub async fn refresh_group(&mut self, client: &Client, group: &str) -> Result<()> {
        let (fresh, failed) = fetch_legacy(client, Some(group)).await?;
        let mut entries: Vec<(Gvr, ApiResourceInfo)> = self
            .resources
            .iter()
            .filter(|(g, _)| g.group != group)
            .map(|(g, i)| (g.clone(), i.clone()))
            .collect();
        entries.extend(fresh);
        *self = Self::from_entries(entries, Some(SystemTime::now()));
        self.failed = failed;
        Ok(())
    }

    /// Load the cache file for `cache_key` from `dir` if it is younger than `ttl`,
    /// otherwise fetch and write it back. `cache_key` identifies the cluster
    /// (context name or server URL).
    pub async fn load_or_fetch(
        client: &Client,
        dir: &Path,
        cache_key: &str,
        ttl: Duration,
    ) -> Result<Self> {
        let path = cache_path(dir, cache_key);
        if let Some(d) = Self::load_cache(&path, ttl).await {
            return Ok(d);
        }
        let d = Self::fetch(client).await?;
        // A partial answer is not worth remembering.
        if d.failed.is_empty()
            && let Err(e) = d.save_cache(&path).await
        {
            tracing::warn!(error = %e, path = %path.display(), "cannot write discovery cache");
        }
        Ok(d)
    }

    /// The cache file [`Self::load_or_fetch`] wrote for `cache_key`, if it is
    /// younger than `ttl`. Reads only.
    pub async fn cached(dir: &Path, cache_key: &str, ttl: Duration) -> Option<Self> {
        Self::load_cache(&cache_path(dir, cache_key), ttl).await
    }

    async fn load_cache(path: &Path, ttl: Duration) -> Option<Self> {
        let bytes = tokio::fs::read(path).await.ok()?;
        let file: CacheFile = serde_json::from_slice(&bytes).ok()?;
        let fetched = UNIX_EPOCH + Duration::from_secs(file.fetched_at);
        let age = SystemTime::now().duration_since(fetched).ok()?;
        (age <= ttl).then(|| {
            let entries = file
                .resources
                .into_iter()
                .map(|e| (Gvr::new(e.group, e.version, e.resource), e.info))
                .collect();
            Self::from_entries(entries, Some(fetched))
        })
    }

    async fn save_cache(&self, path: &Path) -> std::io::Result<()> {
        let fetched_at = self
            .fetched_at
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        let file = CacheFile {
            fetched_at,
            resources: self
                .resources
                .iter()
                .map(|(g, i)| CacheEntry {
                    group: g.group.clone(),
                    version: g.version.clone(),
                    resource: g.resource.clone(),
                    info: i.clone(),
                })
                .collect(),
        };
        let bytes = serde_json::to_vec(&file).map_err(std::io::Error::other)?;
        crate::util::save_cache(path.to_owned(), bytes).await
    }

    fn from_entries(entries: Vec<(Gvr, ApiResourceInfo)>, fetched_at: Option<SystemTime>) -> Self {
        let resources: BTreeMap<Gvr, ApiResourceInfo> = entries.into_iter().collect();
        let mut best: HashMap<String, (Rank, Gvr)> = HashMap::new();
        for (gvr, info) in &resources {
            let rank = Rank::of(gvr, info);
            let mut names = vec![gvr.resource.clone(), info.kind.clone()];
            names.extend(info.short_names.iter().cloned());
            if !info.singular.is_empty() {
                names.push(info.singular.clone());
            }
            let mut keys: Vec<String> = Vec::new();
            for n in &names {
                keys.push(n.to_lowercase());
                if !gvr.group.is_empty() && (n == &gvr.resource || n == &info.kind) {
                    keys.push(format!("{}.{}", n.to_lowercase(), gvr.group));
                }
            }
            for k in keys {
                match best.get(&k) {
                    Some((r, _)) if *r <= rank => {}
                    _ => {
                        best.insert(k, (rank.clone(), gvr.clone()));
                    }
                }
            }
        }
        Self {
            aliases: best.into_iter().map(|(k, (_, g))| (k, g)).collect(),
            resources,
            fetched_at,
            failed: Vec::new(),
        }
    }

    /// Resolve user input to a [`Gvr`]: plural, singular, short name, kind,
    /// `plural.group`/`kind.group` (case-insensitive) or a full `group/version/plural`.
    /// On conflicts the preferred version wins, then core, `apps`, other built-in groups.
    pub fn resolve(&self, input: &str) -> Option<Gvr> {
        let input = input.trim();
        if input.contains('/')
            && let Ok(g) = input.parse::<Gvr>()
        {
            return self.resources.contains_key(&g).then_some(g);
        }
        self.aliases.get(&input.to_lowercase()).cloned()
    }

    /// Info for `gvr`.
    pub fn get(&self, gvr: &Gvr) -> Option<&ApiResourceInfo> {
        self.resources.get(gvr)
    }

    /// All served resource versions, ordered by [`Gvr`].
    pub fn iter(&self) -> impl Iterator<Item = (&Gvr, &ApiResourceInfo)> {
        self.resources.iter()
    }

    /// Number of resource versions.
    pub fn len(&self) -> usize {
        self.resources.len()
    }

    /// `true` if nothing was discovered.
    pub fn is_empty(&self) -> bool {
        self.resources.is_empty()
    }

    /// Group versions (`group/version`) the server could not describe; their
    /// kinds are missing.
    pub fn failed_groups(&self) -> &[String] {
        &self.failed
    }

    /// When this data was fetched from the server.
    pub fn fetched_at(&self) -> Option<SystemTime> {
        self.fetched_at
    }

    /// Watch CRDs and `APIService`s and emit [`DiscoveryChanged`] for the affected group.
    ///
    /// Uses metadata-only watches. CRD updates emit only when `metadata.generation`
    /// changed (spec edits), not for status churn; `APIService` updates likewise.
    pub fn watch_changes(manager: &ReflectorManager) -> DiscoveryWatcher {
        let crds = manager.subscribe_metadata(&Gvr::crds(), &Scope::Cluster);
        let apis = manager.subscribe_metadata(
            &Gvr::new("apiregistration.k8s.io", "v1", "apiservices"),
            &Scope::Cluster,
        );
        let (tx, rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            let mut crds = ChangeTracker::new(crds, false);
            let mut apis = ChangeTracker::new(apis, true);
            loop {
                let group = tokio::select! {
                    g = crds.next() => g,
                    g = apis.next() => g,
                };
                match group {
                    Some(g) => {
                        if tx.send(DiscoveryChanged(g)).is_err() {
                            return;
                        }
                    }
                    None => return,
                }
            }
        });
        DiscoveryWatcher { rx, task }
    }
}

/// Stream of [`DiscoveryChanged`] events. Dropping it stops the watches.
pub struct DiscoveryWatcher {
    /// Changed groups, in arrival order.
    pub rx: mpsc::UnboundedReceiver<DiscoveryChanged>,
    task: JoinHandle<()>,
}

impl Drop for DiscoveryWatcher {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct ChangeTracker {
    sub: SharedSubscription,
    synced: bool,
    /// `true`: object name is `<version>.<group>`; `false`: `<plural>.<group>`.
    /// Both reduce to "everything after the first dot".
    _apiservice: bool,
    generations: HashMap<String, Option<i64>>,
    /// What was known when the relist in progress began.
    before: Option<HashMap<String, Option<i64>>>,
    /// Groups still to be reported.
    changed: BTreeSet<String>,
    closed: bool,
}

impl ChangeTracker {
    fn new(sub: SharedSubscription, apiservice: bool) -> Self {
        Self {
            sub,
            synced: false,
            _apiservice: apiservice,
            generations: HashMap::new(),
            before: None,
            changed: BTreeSet::new(),
            closed: false,
        }
    }

    /// Next changed group; pends forever once the source closed (so `select!`
    /// keeps serving the other source), returns `None` only when both would.
    async fn next(&mut self) -> Option<String> {
        loop {
            if let Some(group) = self.changed.pop_first() {
                return Some(group);
            }
            if self.closed {
                return std::future::pending().await;
            }
            let Some(ev) = self.sub.recv().await else {
                self.closed = true;
                continue;
            };
            match ev {
                // A relist: keep what was known, to report what changed
                // while the watch was down.
                WatchEvent::Init => {
                    if self.synced {
                        self.before = Some(std::mem::take(&mut self.generations));
                    } else {
                        self.generations.clear();
                    }
                    self.synced = false;
                }
                WatchEvent::InitApply(o) => {
                    if let Some((n, g)) = name_gen(&o) {
                        self.generations.insert(n, g);
                    }
                }
                WatchEvent::InitDone => {
                    self.synced = true;
                    if let Some(before) = self.before.take() {
                        self.changed
                            .extend(changed_groups(&before, &self.generations));
                    }
                }
                WatchEvent::Apply(o) if self.synced => {
                    if let Some((name, generation)) = name_gen(&o) {
                        let prev = self.generations.insert(name.clone(), generation);
                        let changed = match prev {
                            None => true,
                            Some(p) => p != generation,
                        };
                        if changed {
                            return Some(group_of(&name));
                        }
                    }
                }
                WatchEvent::Delete(o) if self.synced => {
                    if let Some((name, _)) = name_gen(&o) {
                        self.generations.remove(&name);
                        return Some(group_of(&name));
                    }
                }
                _ => {}
            }
        }
    }
}

/// The groups of the names that appeared, vanished or got a new generation.
fn changed_groups(
    before: &HashMap<String, Option<i64>>,
    after: &HashMap<String, Option<i64>>,
) -> BTreeSet<String> {
    let differs = |a: &HashMap<String, Option<i64>>, b: &HashMap<String, Option<i64>>| {
        a.iter()
            .filter(|(name, generation)| b.get(*name) != Some(*generation))
            .map(|(name, _)| group_of(name))
            .collect::<Vec<_>>()
    };
    differs(before, after)
        .into_iter()
        .chain(differs(after, before))
        .collect()
}

fn name_gen(o: &serde_json::Value) -> Option<(String, Option<i64>)> {
    let name = o.pointer("/metadata/name")?.as_str()?.to_owned();
    Some((
        name,
        o.pointer("/metadata/generation")
            .and_then(serde_json::Value::as_i64),
    ))
}

/// `<plural>.<group>` / `<version>.<group>` → `<group>`.
fn group_of(name: &str) -> String {
    name.split_once('.')
        .map(|(_, g)| g.to_owned())
        .unwrap_or_default()
}

// ---- ranking -------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Rank {
    not_preferred: bool,
    group_class: u8,
    gvr: Gvr,
}

impl Rank {
    fn of(gvr: &Gvr, info: &ApiResourceInfo) -> Self {
        let group_class = match gvr.group.as_str() {
            "" => 0,
            "apps" => 1,
            "batch" | "policy" | "autoscaling" => 2,
            g if g.ends_with(".k8s.io") => 2,
            _ => 3,
        };
        Self {
            not_preferred: !info.preferred,
            group_class,
            gvr: gvr.clone(),
        }
    }
}

// ---- cache ---------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct CacheFile {
    fetched_at: u64,
    resources: Vec<CacheEntry>,
}

#[derive(Serialize, Deserialize)]
struct CacheEntry {
    group: String,
    version: String,
    resource: String,
    #[serde(flatten)]
    info: ApiResourceInfo,
}

fn cache_path(dir: &Path, key: &str) -> PathBuf {
    let safe: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    dir.join(format!("discovery-{safe}.json"))
}

// ---- wire formats --------------------------------------------------------

#[derive(Deserialize)]
struct AggList {
    kind: Option<String>,
    #[serde(default)]
    items: Vec<AggGroup>,
}

#[derive(Deserialize)]
struct AggGroup {
    metadata: Option<AggMeta>,
    #[serde(default)]
    versions: Vec<AggVersion>,
}

#[derive(Deserialize)]
struct AggMeta {
    name: Option<String>,
}

#[derive(Deserialize)]
struct AggVersion {
    version: String,
    freshness: Option<String>,
    #[serde(default)]
    resources: Vec<AggResource>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AggResource {
    resource: String,
    response_kind: Option<AggKind>,
    scope: Option<String>,
    singular_resource: Option<String>,
    #[serde(default)]
    verbs: Vec<String>,
    #[serde(default)]
    short_names: Vec<String>,
    #[serde(default)]
    categories: Vec<String>,
}

#[derive(Deserialize)]
struct AggKind {
    kind: String,
}

/// Resources found, and the group versions that could not be read.
type Found = (Vec<(Gvr, ApiResourceInfo)>, Vec<String>);

async fn fetch_aggregated(client: &Client) -> Result<Option<Found>> {
    let (core, apis) = tokio::try_join!(
        get_text(client, "/api", Some(ACCEPT_AGGREGATED)),
        get_text(client, "/apis", Some(ACCEPT_AGGREGATED)),
    )?;
    let mut out = Vec::new();
    let mut failed = Vec::new();
    for text in [core, apis] {
        let list: AggList = serde_json::from_str(&text)
            .map_err(|e| Error::Discovery(format!("bad aggregated discovery: {e}")))?;
        if list.kind.as_deref() != Some("APIGroupDiscoveryList") {
            return Ok(None); // server ignored the media type
        }
        for g in list.items {
            let group = g.metadata.and_then(|m| m.name).unwrap_or_default();
            for (i, v) in g.versions.iter().enumerate() {
                if v.freshness.as_deref() == Some("Stale") {
                    failed.push(format!("{group}/{}", v.version));
                }
                for r in &v.resources {
                    out.push((
                        Gvr::new(group.clone(), v.version.clone(), r.resource.clone()),
                        ApiResourceInfo {
                            kind: r
                                .response_kind
                                .as_ref()
                                .map(|k| k.kind.clone())
                                .unwrap_or_default(),
                            namespaced: r.scope.as_deref() == Some("Namespaced"),
                            verbs: r.verbs.clone(),
                            short_names: r.short_names.clone(),
                            singular: r.singular_resource.clone().unwrap_or_default(),
                            categories: r.categories.clone(),
                            // Versions are listed in preference order.
                            preferred: i == 0,
                        },
                    ));
                }
            }
        }
    }
    Ok(Some((out, failed)))
}

#[derive(Deserialize)]
struct VersionsDoc {
    #[serde(default)]
    versions: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GroupList {
    #[serde(default)]
    groups: Vec<LegacyGroup>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyGroup {
    name: String,
    #[serde(default)]
    versions: Vec<LegacyGv>,
    preferred_version: Option<LegacyGv>,
}

#[derive(Deserialize)]
struct LegacyGv {
    version: String,
}

#[derive(Deserialize)]
struct ResourceList {
    #[serde(default)]
    resources: Vec<LegacyResource>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyResource {
    name: String,
    #[serde(default)]
    singular_name: String,
    #[serde(default)]
    namespaced: bool,
    kind: String,
    #[serde(default)]
    verbs: Vec<String>,
    #[serde(default)]
    short_names: Vec<String>,
    #[serde(default)]
    categories: Vec<String>,
}

/// Classic discovery. `only_group` restricts it to one group (`""` = core).
async fn fetch_legacy(client: &Client, only_group: Option<&str>) -> Result<Found> {
    let mut targets: Vec<(String, String, bool)> = Vec::new(); // group, version, preferred
    if only_group.is_none_or(str::is_empty) {
        let doc: VersionsDoc = parse(&get_text(client, "/api", None).await?)?;
        targets.extend(
            doc.versions
                .into_iter()
                .map(|v| (String::new(), v.clone(), v == "v1")),
        );
    }
    if only_group.is_none_or(|g| !g.is_empty()) {
        let list: GroupList = parse(&get_text(client, "/apis", None).await?)?;
        for g in list.groups {
            if only_group.is_some_and(|o| o != g.name) {
                continue;
            }
            let pref = g.preferred_version.map(|p| p.version);
            for v in g.versions {
                let is_pref = pref.as_deref() == Some(v.version.as_str());
                targets.push((g.name.clone(), v.version, is_pref));
            }
        }
    }
    let mut out = Vec::new();
    let mut failed = Vec::new();
    for (group, version, preferred) in targets {
        let path = if group.is_empty() {
            format!("/api/{version}")
        } else {
            format!("/apis/{group}/{version}")
        };
        let list: ResourceList = match get_text(client, &path, None).await {
            Ok(t) => parse(&t)?,
            Err(e) => {
                // A broken aggregated APIService must not hide everything else.
                tracing::warn!(%path, error = %e, "skipping group version");
                failed.push(format!("{group}/{version}"));
                continue;
            }
        };
        for r in list.resources.into_iter().filter(|r| !r.name.contains('/')) {
            out.push((
                Gvr::new(group.clone(), version.clone(), r.name),
                ApiResourceInfo {
                    kind: r.kind,
                    namespaced: r.namespaced,
                    verbs: r.verbs,
                    short_names: r.short_names,
                    singular: r.singular_name,
                    categories: r.categories,
                    preferred,
                },
            ));
        }
    }
    Ok((out, failed))
}

fn parse<T: serde::de::DeserializeOwned>(text: &str) -> Result<T> {
    serde_json::from_str(text).map_err(|e| Error::Discovery(e.to_string()))
}
