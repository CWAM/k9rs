//! Metadata-only release index (no payload decoding).

use std::collections::BTreeMap;
use std::fmt;

use jiff::Timestamp;
use serde_json::Value;

/// Prefix of Helm storage object names.
pub const NAME_PREFIX: &str = "sh.helm.release.v1.";

/// Helm release status (`status` label / `info.status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Status {
    /// Successfully deployed.
    Deployed,
    /// Failed.
    Failed,
    /// Install in progress.
    PendingInstall,
    /// Upgrade in progress.
    PendingUpgrade,
    /// Rollback in progress.
    PendingRollback,
    /// Replaced by a newer revision.
    Superseded,
    /// Uninstalled (kept history).
    Uninstalled,
    /// Uninstall in progress.
    Uninstalling,
    /// Anything else.
    #[default]
    Unknown,
}

impl Status {
    /// Parse Helm's status string.
    pub fn parse(s: &str) -> Self {
        match s {
            "deployed" => Self::Deployed,
            "failed" => Self::Failed,
            "pending-install" => Self::PendingInstall,
            "pending-upgrade" => Self::PendingUpgrade,
            "pending-rollback" => Self::PendingRollback,
            "superseded" => Self::Superseded,
            "uninstalled" => Self::Uninstalled,
            "uninstalling" => Self::Uninstalling,
            _ => Self::Unknown,
        }
    }

    /// Helm's string form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Deployed => "deployed",
            Self::Failed => "failed",
            Self::PendingInstall => "pending-install",
            Self::PendingUpgrade => "pending-upgrade",
            Self::PendingRollback => "pending-rollback",
            Self::Superseded => "superseded",
            Self::Uninstalled => "uninstalled",
            Self::Uninstalling => "uninstalling",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Which Helm storage driver produced an object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Driver {
    /// `Secret` (default).
    Secret,
    /// `ConfigMap` (`HELM_DRIVER=configmap`).
    ConfigMap,
}

/// Identity of a release: `(namespace, name)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ReleaseId {
    /// Namespace.
    pub namespace: String,
    /// Release name.
    pub name: String,
}

/// What can be known about one revision from object metadata alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseMeta {
    /// Release identity.
    pub id: ReleaseId,
    /// Revision (`version` label).
    pub revision: u32,
    /// Status (`status` label).
    pub status: Status,
    /// `modifiedAt` label (unix seconds), if present.
    pub modified_at: Option<Timestamp>,
    /// Name of the storage object (`sh.helm.release.v1.<name>.v<rev>`).
    pub object_name: String,
    /// `metadata.resourceVersion`, for cache keys.
    pub resource_version: String,
    /// Storage driver.
    pub driver: Driver,
}

impl ReleaseMeta {
    /// Parse a Secret/ConfigMap (metadata is enough; `data` is never read).
    /// Returns `None` for objects that are not Helm release records.
    pub fn from_object(obj: &Value) -> Option<Self> {
        let meta = obj.get("metadata")?;
        let object_name = meta.get("name")?.as_str()?;
        let rest = object_name.strip_prefix(NAME_PREFIX)?;
        let labels = meta.get("labels");
        let label = |k: &str| labels.and_then(|l| l.get(k)).and_then(Value::as_str);
        if let Some(owner) = label("owner")
            && owner != "helm"
        {
            return None;
        }
        // `<name>.v<rev>`: release names may contain dots, so split from the right.
        let (name_from_obj, rev_from_obj) = rest.rsplit_once(".v")?;
        let revision = label("version")
            .and_then(|v| v.parse().ok())
            .or_else(|| rev_from_obj.parse().ok())?;
        let name = label("name").unwrap_or(name_from_obj);
        let driver = match obj.get("kind").and_then(Value::as_str) {
            Some("ConfigMap") => Driver::ConfigMap,
            Some(_) | None => Driver::Secret,
        };
        Some(Self {
            id: ReleaseId {
                namespace: meta
                    .get("namespace")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                name: name.to_owned(),
            },
            revision,
            status: label("status").map(Status::parse).unwrap_or_default(),
            modified_at: label("modifiedAt")
                .and_then(|s| s.parse::<i64>().ok())
                .and_then(|s| Timestamp::from_second(s).ok()),
            object_name: object_name.to_owned(),
            resource_version: meta
                .get("resourceVersion")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            driver,
        })
    }
}

/// Index of every revision of every release, built from metadata only.
#[derive(Debug, Default, Clone)]
pub struct ReleaseIndex {
    releases: BTreeMap<ReleaseId, BTreeMap<u32, ReleaseMeta>>,
}

impl ReleaseIndex {
    /// Empty index.
    pub fn new() -> Self {
        Self::default()
    }

    /// Build from a list of Secrets/ConfigMaps. Non-Helm objects are ignored.
    pub fn build<'a>(objects: impl IntoIterator<Item = &'a Value>) -> Self {
        let mut idx = Self::new();
        for o in objects {
            idx.apply(o);
        }
        idx
    }

    /// Insert or replace one revision (watch Added/Modified). Returns `false`
    /// if the object is not a Helm release record.
    pub fn apply(&mut self, obj: &Value) -> bool {
        let Some(m) = ReleaseMeta::from_object(obj) else {
            return false;
        };
        self.insert(m);
        true
    }

    /// [`apply`](Self::apply) for an object from the watch of `driver`. Metadata
    /// watches do not say what `kind` they list, so the caller must.
    pub fn apply_as(&mut self, obj: &Value, driver: Driver) -> bool {
        let Some(m) = ReleaseMeta::from_object(obj) else {
            return false;
        };
        self.insert(ReleaseMeta { driver, ..m });
        true
    }

    fn insert(&mut self, m: ReleaseMeta) {
        self.releases
            .entry(m.id.clone())
            .or_default()
            .insert(m.revision, m);
    }

    /// Forget every revision stored by `driver` (its watch relists).
    pub fn clear(&mut self, driver: Driver) {
        self.releases.retain(|_, revs| {
            revs.retain(|_, m| m.driver != driver);
            !revs.is_empty()
        });
    }

    /// Remove one revision (watch Deleted).
    pub fn remove(&mut self, obj: &Value) -> bool {
        ReleaseMeta::from_object(obj).is_some_and(|m| self.forget(&m))
    }

    /// [`remove`](Self::remove) for an object from the watch of `driver`: a
    /// revision the other driver also holds is left alone.
    pub fn remove_as(&mut self, obj: &Value, driver: Driver) -> bool {
        ReleaseMeta::from_object(obj).is_some_and(|m| self.forget(&ReleaseMeta { driver, ..m }))
    }

    fn forget(&mut self, m: &ReleaseMeta) -> bool {
        let Some(revs) = self.releases.get_mut(&m.id) else {
            return false;
        };
        let gone = revs
            .get(&m.revision)
            .is_some_and(|stored| stored.driver == m.driver)
            && revs.remove(&m.revision).is_some();
        if revs.is_empty() {
            self.releases.remove(&m.id);
        }
        gone
    }

    /// Number of distinct releases.
    pub fn len(&self) -> usize {
        self.releases.len()
    }

    /// `true` when there are no releases.
    pub fn is_empty(&self) -> bool {
        self.releases.is_empty()
    }

    /// Latest revision of each release, ordered by (namespace, name).
    pub fn latest(&self) -> impl Iterator<Item = &ReleaseMeta> {
        self.releases
            .values()
            .filter_map(|r| r.values().next_back())
    }

    /// Latest revision of one release.
    pub fn latest_of(&self, id: &ReleaseId) -> Option<&ReleaseMeta> {
        self.releases.get(id)?.values().next_back()
    }

    /// All revisions of a release, oldest first.
    pub fn history(&self, id: &ReleaseId) -> Vec<&ReleaseMeta> {
        self.releases
            .get(id)
            .map(|r| r.values().collect())
            .unwrap_or_default()
    }

    /// One specific revision.
    pub fn revision(&self, id: &ReleaseId, rev: u32) -> Option<&ReleaseMeta> {
        self.releases.get(id)?.get(&rev)
    }
}
