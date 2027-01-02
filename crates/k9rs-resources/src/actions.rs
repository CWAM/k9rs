//! The action table as data (ADR-0002): the single owner of *which actions
//! exist*, their default keys, what RBAC they need and how they are confirmed.
//!
//! Default keys were verified against k9s (`internal/view/*.go`). The UI maps
//! [`ActionDef::id`] to keys (user overrides win) and to the matching
//! `k9rs_kube::ops` function; it never decides availability itself — it asks
//! [`available_actions`].
//!
//! In read-only mode [`available_actions`] drops every `mutating` action, so
//! none is offered. That is not the only guard: a front end checks the live
//! mode again right before it changes anything (the TUI's `Io::writable`).

use k9rs_core::Gvr;

use crate::descriptor::{Capability, Descriptor};

/// How an action is confirmed before it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirm {
    /// Runs immediately.
    None,
    /// Yes/No dialog.
    YesNo,
    /// The user must type the object's name (destructive, hard to undo).
    TypeName,
}

/// Static definition of one action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActionDef {
    /// Stable identifier, e.g. `delete`, used in keymaps and plugins.
    pub id: &'static str,
    /// Human label for menus and help.
    pub label: &'static str,
    /// k9s default key(s), e.g. `"ctrl-d"`, `"shift-f"`, `"s"`.
    pub default_keys: &'static [&'static str],
    /// Descriptor capability that must be present.
    pub requires: Capability,
    /// If non-empty, only these resources (plural names) get the action.
    pub resources: &'static [&'static str],
    /// RBAC verb needed (`get`, `patch`, `create`, `delete`).
    pub verb: &'static str,
    /// RBAC target when it differs from the descriptor's resource: a
    /// subresource (`pods/exec`) or another kind (`jobs` for cronjob trigger).
    pub access_resource: Option<&'static str>,
    /// Changes cluster state or opens a shell into a workload; removed in
    /// read-only mode.
    pub mutating: bool,
    /// Destructive or disruptive (drain, kill): the UI should emphasise it.
    pub dangerous: bool,
    /// Confirmation required.
    pub confirm: Confirm,
    /// Its keys are built in only on the kinds that offer the action: a k9s
    /// plugin on the same key keeps it on every other kind, and is shadowed
    /// (with a warning) on these unless it sets `override: true`.
    pub local_keys: bool,
}

/// Does deleting an object of `gvr` take much more with it than itself? Such
/// a delete needs the name typed back, in the TUI and in the MCP server.
#[must_use]
pub fn high_blast_radius(gvr: &Gvr) -> bool {
    matches!(
        (gvr.group.as_str(), gvr.resource.as_str()),
        ("", "namespaces" | "nodes" | "persistentvolumes")
            | ("apiextensions.k8s.io", "customresourcedefinitions")
            | (
                "rbac.authorization.k8s.io",
                "clusterroles" | "clusterrolebindings"
            )
    )
}

const fn def(
    id: &'static str,
    label: &'static str,
    keys: &'static [&'static str],
    requires: Capability,
    verb: &'static str,
) -> ActionDef {
    ActionDef {
        id,
        label,
        default_keys: keys,
        requires,
        resources: &[],
        verb,
        access_resource: None,
        mutating: false,
        dangerous: false,
        confirm: Confirm::None,
        local_keys: false,
    }
}

impl ActionDef {
    const fn mutating(mut self, confirm: Confirm) -> Self {
        self.mutating = true;
        self.confirm = confirm;
        self
    }
    const fn dangerous(mut self) -> Self {
        self.dangerous = true;
        self
    }
    const fn on(mut self, resources: &'static [&'static str]) -> Self {
        self.resources = resources;
        self
    }
    const fn via(mut self, access: &'static str) -> Self {
        self.access_resource = Some(access);
        self
    }
    const fn local_keys(mut self) -> Self {
        self.local_keys = true;
        self
    }
}

/// Kinds whose controller honours a forced reconcile
/// (`reconcile.fluxcd.io/forceAt`): Flux's HelmRelease and the Flux
/// Operator's ResourceSetInputProvider and FluxInstance.
pub const FORCE_RECONCILE: &[&str] =
    &["helmreleases", "resourcesetinputproviders", "fluxinstances"];

use Capability as C;

/// Every action k9rs knows. Order is menu order.
pub static ACTIONS: &[ActionDef] = &[
    def("yaml", "YAML", &["y"], C::Yaml, "get"),
    def("describe", "Describe", &["d"], C::Describe, "get"),
    def("decode", "Decode", &["x"], C::Decode, "get"),
    def("logs", "Logs", &["l"], C::Logs, "get").via("pods/log"),
    def("logs_previous", "Previous logs", &["p"], C::Logs, "get").via("pods/log"),
    def("edit", "Edit", &["e"], C::Edit, "patch").mutating(Confirm::None),
    def("delete", "Delete", &["ctrl-d"], C::Delete, "delete").mutating(Confirm::YesNo),
    def("kill", "Kill", &["ctrl-k"], C::Delete, "delete")
        .on(&["pods"])
        .mutating(Confirm::YesNo),
    // Deletes every completed or failed pod of the view, not the selected row.
    def("sanitize", "Sanitize", &["z"], C::Delete, "delete")
        .on(&["pods"])
        .mutating(Confirm::TypeName)
        .dangerous(),
    def("shell", "Shell", &["s"], C::Exec, "create")
        .via("pods/exec")
        .mutating(Confirm::None),
    def("attach", "Attach", &["a"], C::Attach, "create")
        .via("pods/attach")
        .mutating(Confirm::None),
    def(
        "port_forward",
        "Port-forward",
        &["shift-f"],
        C::PortForward,
        "create",
    )
    .via("pods/portforward"),
    def("debug", "Debug container", &["shift-d"], C::Exec, "patch")
        .on(&["pods", "containers"])
        .via("pods/ephemeralcontainers")
        .mutating(Confirm::None),
    def("transfer", "Copy files", &["t"], C::Exec, "create")
        .on(&["pods", "containers"])
        .via("pods/exec")
        .mutating(Confirm::None),
    def("create", "Create", &["ctrl-n"], C::Yaml, "create").mutating(Confirm::None),
    def("scale", "Scale", &["s"], C::Scale, "patch")
        .via("deployments/scale")
        .mutating(Confirm::None),
    def("restart", "Restart", &["r"], C::Restart, "patch").mutating(Confirm::YesNo),
    def("rollback", "Rollback", &["ctrl-l"], C::Rollback, "patch")
        .on(&["replicasets", "deployments"])
        .mutating(Confirm::YesNo),
    def("set_image", "Set image", &["i"], C::SetImage, "patch").mutating(Confirm::None),
    def("trigger", "Trigger", &["t"], C::Trigger, "create")
        .via("jobs")
        .mutating(Confirm::YesNo),
    def("suspend", "Suspend/Resume", &["s"], C::Suspend, "patch").mutating(Confirm::None),
    // Flux CD and Argo CD (ADR-0012): each is a patch of the object, with the
    // keys of the k9s flux and argocd plugins. Idea from sofka
    // (https://github.com/nklmilojevic/sofka, src/app/mod.rs @ 91ad233),
    // MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević.
    def("reconcile", "Reconcile", &["r"], C::Reconcile, "patch")
        .mutating(Confirm::None)
        .local_keys(),
    def(
        "force_reconcile",
        "Force reconcile",
        &["shift-r"],
        C::Reconcile,
        "patch",
    )
    .on(FORCE_RECONCILE)
    .mutating(Confirm::None)
    .local_keys(),
    def("refresh", "Refresh", &["r"], C::Refresh, "patch")
        .mutating(Confirm::None)
        .local_keys(),
    def(
        "hard_refresh",
        "Hard refresh",
        &["shift-r"],
        C::Refresh,
        "patch",
    )
    .mutating(Confirm::None)
    .local_keys(),
    // Prune asks for the name typed back.
    def("sync", "Sync", &["shift-z"], C::Sync, "patch")
        .mutating(Confirm::YesNo)
        .dangerous()
        .local_keys(),
    def("autosync", "Auto-sync off/on", &["s"], C::AutoSync, "patch")
        .mutating(Confirm::YesNo)
        .local_keys(),
    def("cordon", "Cordon", &["c"], C::Cordon, "patch").mutating(Confirm::YesNo),
    def("uncordon", "Uncordon", &["u"], C::Cordon, "patch").mutating(Confirm::YesNo),
    def("drain", "Drain", &["r"], C::Drain, "patch")
        .mutating(Confirm::TypeName)
        .dangerous(),
    // Read-only navigation between related objects (k9s' `o`, `f`, `shift-j`
    // and `z`).
    def("show_node", "Show node", &["o"], C::Yaml, "get").on(&["pods"]),
    def(
        "show_forwards",
        "Show port-forwards",
        &["f"],
        C::PortForward,
        "get",
    ),
    def("jump_owner", "Jump owner", &["shift-j"], C::Yaml, "get"),
    def("used_by", "Used by", &["u"], C::Yaml, "get").on(crate::usedby::USED_BY),
    def("replicasets", "ReplicaSets", &["z"], C::Yaml, "get").on(&["deployments"]),
];

/// Why an action is shown but cannot run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisabledReason {
    /// RBAC says the current user may not `verb` the target.
    Forbidden {
        /// The verb.
        verb: &'static str,
        /// The `resource` or `resource/subresource` checked.
        resource: String,
    },
}

/// Whether an available action can be used right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionState {
    /// Usable.
    Enabled,
    /// Shown greyed out with the reason.
    Disabled(DisabledReason),
}

/// Actions offered for `descriptor`, in menu order.
///
/// * In `read_only` mode every `mutating` action is **absent** (this is the
///   only place read-only is enforced for the menu).
/// * `can_i(verb, gvr, namespace)` answers RBAC (typically backed by
///   `k9rs_kube::AccessCache`, cached). For subresources the `gvr.resource`
///   is `resource/subresource` (e.g. `pods/exec`). A denied action is kept
///   but [`ActionState::Disabled`].
pub fn available_actions(
    descriptor: &Descriptor,
    namespace: Option<&str>,
    read_only: bool,
    can_i: impl Fn(&str, &Gvr, Option<&str>) -> bool,
) -> Vec<(ActionDef, ActionState)> {
    ACTIONS
        .iter()
        .filter(|a| descriptor.capabilities.contains(&a.requires))
        .filter(|a| {
            a.resources.is_empty() || a.resources.contains(&descriptor.gvr.resource.as_str())
        })
        .filter(|a| !(read_only && a.mutating))
        .map(|a| {
            let resource = match a.access_resource {
                // `deployments/scale` style entries are generic: swap in the real kind.
                Some(r) if r.ends_with("/scale") => format!("{}/scale", descriptor.gvr.resource),
                Some(r) => r.to_owned(),
                None => descriptor.gvr.resource.clone(),
            };
            let ns = if descriptor.namespaced {
                namespace
            } else {
                None
            };
            let gvr = descriptor.gvr.with_resource(&resource);
            // Subresources of other kinds live in other groups.
            let gvr = match a.access_resource {
                Some("jobs") => Gvr::jobs(),
                Some(r) if r.starts_with("pods/") => Gvr::pods().with_resource(r),
                _ => gvr,
            };
            let state = if can_i(a.verb, &gvr, ns) {
                ActionState::Enabled
            } else {
                ActionState::Disabled(DisabledReason::Forbidden {
                    verb: a.verb,
                    resource: gvr.resource.clone(),
                })
            };
            (*a, state)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Registry;

    fn desc(resource: &str) -> Descriptor {
        let reg = Registry::builtin();
        reg.iter()
            .find(|d| d.gvr.resource == resource)
            .unwrap_or_else(|| panic!("no descriptor for {resource}"))
            .clone()
    }

    fn ids(v: &[(ActionDef, ActionState)]) -> Vec<&'static str> {
        v.iter().map(|(a, _)| a.id).collect()
    }

    #[test]
    fn pod_actions_and_keys() {
        let acts = available_actions(&desc("pods"), Some("default"), false, |_, _, _| true);
        let got = ids(&acts);
        for id in [
            "yaml",
            "logs",
            "logs_previous",
            "edit",
            "delete",
            "kill",
            "shell",
            "attach",
            "port_forward",
        ] {
            assert!(got.contains(&id), "missing {id}: {got:?}");
        }
        assert!(!got.contains(&"scale"));
        let key = |id| {
            acts.iter()
                .find(|(a, _)| a.id == id)
                .unwrap()
                .0
                .default_keys[0]
        };
        assert_eq!(key("delete"), "ctrl-d");
        assert_eq!(key("kill"), "ctrl-k");
        assert_eq!(key("port_forward"), "shift-f");
        assert_eq!(key("shell"), "s");

        // Other kinds offer their own.
        for (resource, has, lacks) in [
            ("nodes", &["cordon", "uncordon", "drain"][..], "restart"),
            (
                "deployments",
                &["scale", "restart", "rollback"][..],
                "drain",
            ),
            ("statefulsets", &["scale"][..], "kill"),
        ] {
            let got = ids(&available_actions(
                &desc(resource),
                Some("d"),
                false,
                |_, _, _| true,
            ));
            assert!(has.iter().all(|a| got.contains(a)), "{resource}: {got:?}");
            assert!(!got.contains(&lacks), "{resource}: {got:?}");
        }
        // Draining asks for the node's name.
        let drain = ACTIONS.iter().find(|a| a.id == "drain").unwrap();
        assert!(drain.dangerous && drain.confirm == Confirm::TypeName);
    }

    #[test]
    fn read_only_removes_mutating_in_one_place() {
        for d in Registry::builtin().iter() {
            let acts = available_actions(d, None, true, |_, _, _| true);
            assert!(acts.iter().all(|(a, _)| !a.mutating), "{}", d.gvr);
        }
        let ro = ids(&available_actions(&desc("pods"), None, true, |_, _, _| {
            true
        }));
        assert!(ro.contains(&"logs") && ro.contains(&"yaml") && ro.contains(&"port_forward"));
        assert!(!ro.contains(&"shell") && !ro.contains(&"delete"));
    }

    #[test]
    fn rbac_denial_disables() {
        let acts = available_actions(&desc("pods"), Some("ns"), false, |verb, gvr, ns| {
            assert_eq!(ns, Some("ns"));
            !(verb == "create" && gvr.resource == "pods/exec")
        });
        let shell = acts.iter().find(|(a, _)| a.id == "shell").unwrap();
        assert_eq!(
            shell.1,
            ActionState::Disabled(DisabledReason::Forbidden {
                verb: "create",
                resource: "pods/exec".into()
            })
        );
        let del = acts.iter().find(|(a, _)| a.id == "delete").unwrap();
        assert_eq!(del.1, ActionState::Enabled);
    }

    #[test]
    fn rbac_target_for_scale_trigger_and_cluster_scope() {
        let seen = std::cell::RefCell::new(Vec::new());
        let rec = |v: &str, g: &Gvr, n: Option<&str>| {
            seen.borrow_mut()
                .push((v.to_owned(), g.clone(), n.map(str::to_owned)));
            true
        };
        available_actions(&desc("deployments"), Some("d"), false, rec);
        assert!(seen.borrow().iter().any(|(v, g, _)| v == "patch"
            && g.resource == "deployments/scale"
            && g.group == "apps"));
        seen.borrow_mut().clear();
        available_actions(&desc("cronjobs"), Some("d"), false, rec);
        assert!(
            seen.borrow()
                .iter()
                .any(|(v, g, _)| v == "create" && g.resource == "jobs")
        );
        seen.borrow_mut().clear();
        available_actions(&desc("nodes"), Some("d"), false, rec);
        assert!(seen.borrow().iter().all(|(_, _, n)| n.is_none()));
    }

    const GITOPS: [&str; 6] = [
        "reconcile",
        "force_reconcile",
        "refresh",
        "hard_refresh",
        "sync",
        "autosync",
    ];

    fn gitops_ids(resource: &str) -> Vec<&'static str> {
        let acts = available_actions(&desc(resource), Some("n"), false, |_, _, _| true);
        ids(&acts)
            .into_iter()
            .filter(|id| GITOPS.contains(id) || *id == "suspend")
            .collect()
    }

    #[test]
    fn gitops_kinds_offer_their_actions() {
        assert_eq!(gitops_ids("kustomizations"), ["suspend", "reconcile"]);
        for force in FORCE_RECONCILE {
            assert_eq!(
                gitops_ids(force),
                ["suspend", "reconcile", "force_reconcile"],
                "{force}"
            );
        }
        assert_eq!(
            gitops_ids("applications"),
            ["refresh", "hard_refresh", "sync", "autosync"]
        );
        // An ApplicationSet has no operation to start: no sync, no refresh.
        assert_eq!(gitops_ids("applicationsets"), ["autosync"]);
        // Every Flux kind of the list, and no built-in kind besides them.
        let flux: Vec<_> = Registry::builtin()
            .iter()
            .filter(|d| d.capabilities.contains(&C::Reconcile))
            .map(|d| d.gvr.group.clone())
            .collect();
        assert_eq!(flux.len(), 15);
        assert!(
            flux.iter()
                .all(|g| g.ends_with(".fluxcd.io") || g == "fluxcd.controlplane.io"),
            "{flux:?}"
        );
        let sync = ACTIONS.iter().find(|a| a.id == "sync").unwrap();
        assert!(sync.dangerous && sync.mutating && sync.local_keys);
        assert!(
            ACTIONS
                .iter()
                .all(|a| GITOPS.contains(&a.id) == a.local_keys)
        );
    }

    #[test]
    fn read_only_removes_every_gitops_action() {
        for resource in [
            "kustomizations",
            "helmreleases",
            "applications",
            "applicationsets",
        ] {
            let ro = ids(&available_actions(
                &desc(resource),
                Some("n"),
                true,
                |_, _, _| true,
            ));
            assert!(
                ro.iter().all(|id| !GITOPS.contains(id) && *id != "suspend"),
                "{resource}: {ro:?}"
            );
            assert!(ro.contains(&"yaml"), "{resource}: {ro:?}");
        }
    }

    #[test]
    fn a_denied_patch_greys_out_every_gitops_action() {
        for resource in [
            "kustomizations",
            "helmreleases",
            "applications",
            "applicationsets",
        ] {
            let acts = available_actions(&desc(resource), Some("n"), false, |verb, gvr, _| {
                !(verb == "patch" && gvr.resource == resource)
            });
            let gitops: Vec<_> = acts
                .iter()
                .filter(|(a, _)| GITOPS.contains(&a.id))
                .collect();
            assert!(!gitops.is_empty(), "{resource}");
            for (a, state) in gitops {
                assert_eq!(
                    *state,
                    ActionState::Disabled(DisabledReason::Forbidden {
                        verb: "patch",
                        resource: resource.to_owned(),
                    }),
                    "{resource} {}",
                    a.id
                );
            }
        }
    }

    #[test]
    fn ids_unique_and_no_key_collisions_per_kind() {
        let mut seen = std::collections::HashSet::new();
        assert!(ACTIONS.iter().all(|a| seen.insert(a.id)));
        for d in Registry::builtin().iter() {
            let acts = available_actions(d, Some("n"), false, |_, _, _| true);
            let mut keys = std::collections::HashMap::new();
            for (a, _) in &acts {
                for k in a.default_keys {
                    if let Some(prev) = keys.insert(*k, a.id) {
                        panic!("{}: key {k} used by {prev} and {}", d.gvr, a.id);
                    }
                }
            }
        }
    }
}
