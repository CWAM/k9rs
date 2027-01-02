//! The descriptor registry: built-ins, then user `views.yaml` overrides.

use std::collections::BTreeMap;

use k9rs_core::Gvr;
use serde_json::Value;

use crate::descriptor::{AlignDef, ColumnDef, ColumnType, Descriptor, DescriptorError};
use crate::funcs::container_objects;

const BUILTIN_YAML: &str = include_str!("../descriptors/builtin.yaml");

/// A user's column selection for one kind (from `views.yaml`), in the k9s syntax:
/// `NAME` (existing column), `Zone:.metadata.labels.zone|WR` (custom column).
/// Flags: `W` wide, `S` show, `H` hide, `L`/`R` align, `T` age, `N` quantity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserColumns {
    /// Kind the override applies to.
    pub gvr: Gvr,
    /// Column specs, in display order.
    pub columns: Vec<String>,
}

/// Descriptors keyed by [`Gvr`].
#[derive(Debug, Default, Clone)]
pub struct Registry {
    by_gvr: BTreeMap<Gvr, Descriptor>,
}

impl Registry {
    /// The embedded built-in descriptors.
    pub fn builtin() -> Self {
        Self::try_builtin().expect("embedded descriptors are validated by unit tests")
    }

    /// Like [`Registry::builtin`] but reports invalid descriptors.
    pub fn try_builtin() -> Result<Self, DescriptorError> {
        let mut r = Self::default();
        for d in Descriptor::from_yaml(BUILTIN_YAML)? {
            r.by_gvr.insert((*d.gvr).clone(), d);
        }
        Ok(r)
    }

    /// Add or replace a descriptor (prepares it first).
    pub fn insert(&mut self, mut d: Descriptor) -> Result<(), DescriptorError> {
        if !d.is_prepared() {
            d.prepare()?;
        }
        self.by_gvr.insert((*d.gvr).clone(), d);
        Ok(())
    }

    /// Look up a descriptor.
    pub fn get(&self, gvr: &Gvr) -> Option<&Descriptor> {
        self.by_gvr.get(gvr)
    }

    /// The descriptor of `gvr`, else one of the same group and resource at
    /// another version.
    pub fn for_gvr(&self, gvr: &Gvr) -> Option<&Descriptor> {
        self.get(gvr).or_else(|| {
            self.iter()
                .find(|d| d.gvr.group == gvr.group && d.gvr.resource == gvr.resource)
        })
    }

    /// All descriptors, ordered by GVR.
    pub fn iter(&self) -> impl Iterator<Item = &Descriptor> {
        self.by_gvr.values()
    }

    /// Number of descriptors.
    pub fn len(&self) -> usize {
        self.by_gvr.len()
    }

    /// No descriptors.
    pub fn is_empty(&self) -> bool {
        self.by_gvr.is_empty()
    }

    /// The pseudo-GVR of the container sub-view.
    pub fn containers_gvr() -> Gvr {
        Gvr::core("v1", "containers")
    }

    /// Objects for the container sub-view of `pod`; render them with the
    /// descriptor at [`Registry::containers_gvr`].
    pub fn container_objects(pod: &Value) -> Vec<Value> {
        container_objects(pod)
    }

    /// Apply user column selections. Unknown kinds and columns are skipped;
    /// the returned strings describe each problem.
    pub fn merge_user_views(&mut self, user: &[UserColumns]) -> Vec<String> {
        let mut warnings = Vec::new();
        for u in user {
            let Some(base) = self.by_gvr.get(&u.gvr) else {
                warnings.push(format!("views: no descriptor for {}", u.gvr));
                continue;
            };
            let mut cols: Vec<ColumnDef> = base
                .columns
                .iter()
                .filter(|c| c.when.is_some())
                .cloned()
                .collect();
            for spec in &u.columns {
                let head = spec.split([':', '|']).next().unwrap_or("").trim();
                if base
                    .columns
                    .iter()
                    .any(|c| c.when.is_some() && c.name.eq_ignore_ascii_case(head))
                {
                    continue; // auto-included
                }
                match user_column(spec, &base.columns) {
                    Ok(c) => cols.push(c),
                    Err(w) => warnings.push(format!("views: {}: {w}", u.gvr)),
                }
            }
            // NAMESPACE (when: all-namespaces) must not be duplicated.
            let mut seen = Vec::new();
            cols.retain(|c| {
                let dup = c.when.is_some() && seen.contains(&c.name);
                seen.push(c.name.clone());
                !dup
            });
            let mut merged = base.clone();
            merged.columns = cols;
            match merged.prepare() {
                Ok(()) => {
                    self.by_gvr.insert(u.gvr.clone(), merged);
                }
                Err(e) => warnings.push(format!("views: {e}")),
            }
        }
        warnings
    }
}

fn user_column(spec: &str, existing: &[ColumnDef]) -> Result<ColumnDef, String> {
    let (body, flags) = match spec.rsplit_once('|') {
        Some((b, f)) if f.chars().all(|c| "NTWSLRH".contains(c)) => (b, f),
        _ => (spec, ""),
    };
    let (name, path) = match body.split_once(':') {
        Some((n, p)) => (n.trim(), Some(p.trim())),
        None => (body.trim(), None),
    };
    let mut col = match path.filter(|p| !p.is_empty()) {
        Some(p) => ColumnDef {
            name: name.to_owned(),
            path: Some(p.to_owned()),
            ..ColumnDef::default()
        },
        None => existing
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name) && c.when.is_none())
            .cloned()
            .ok_or_else(|| format!("unknown column {name:?}"))?,
    };
    for f in flags.chars() {
        match f {
            'W' => col.wide = true,
            'S' => col.wide = false,
            'H' => col.hide = true,
            'L' => col.align = Some(AlignDef::Left),
            'R' => col.align = Some(AlignDef::Right),
            'T' => col.ty = ColumnType::Age,
            'N' => {
                col.ty = ColumnType::Quantity;
                col.align = Some(AlignDef::Right);
            }
            _ => {}
        }
    }
    Ok(col)
}
