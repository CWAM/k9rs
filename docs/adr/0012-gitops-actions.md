# ADR-0012: Flux CD and Argo CD actions are patches of the object

- Status: Proposed (2027-01-02)
- Date: 2027-01-02

## Context

Clusters run by Flux CD or Argo CD are operated through their objects: a Kustomization to reconcile, a
HelmRelease to suspend, an Application to refresh or sync. k9s leaves this to plugins that shell out to the
`flux` and `argocd` CLIs (the k9s plugin collection has `flux.yaml` and `argocd.yaml`). Those CLIs must be
installed, must match the cluster's controller versions, and `argocd` also needs a login to the Argo CD API
server, which is often not reachable from where the kubeconfig is.

Every one of these actions is a change the controllers read from the object itself:

- Flux: `reconcile.fluxcd.io/requestedAt` asks for a reconcile; with `reconcile.fluxcd.io/forceAt` of the same
  value, a forced one (HelmRelease and the Flux Operator's ResourceSetInputProvider and FluxInstance);
  `spec.suspend`, or the Flux Operator's `fluxcd.controlplane.io/reconcile: disabled|enabled`, pauses it.
- Argo CD: `argocd.argoproj.io/refresh: normal|hard` asks the application controller to compare again; the
  top-level `operation` field is how the API server itself starts a sync; `spec.syncPolicy.automated` turns
  automated sync on and off.

sofka (https://github.com/nklmilojevic/sofka, MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević) showed
that a cluster UI can offer all of these as plain patches, and which kinds want them (its `flux_suspendable`
list). k9rs takes the idea, not the code.

## Decision

- **Every Flux and Argo CD action is one JSON merge patch** of the object through the Kubernetes API
  (`k9rs_kube::ops::gitops`). No `flux` or `argocd` CLI, no Argo CD API server. RBAC is the `patch` verb on the
  kind, asked of the `AccessCache` like every other action; read-only mode removes them.
- **Kinds:** built-in descriptors for the 15 Flux kinds (toolkit, image automation, notification,
  tofu-controller, Flux Operator) with READY, SUSPENDED, MESSAGE and REVISION, and for Argo CD Applications
  (SYNC, HEALTH, REVISION, AUTO-SYNC) and ApplicationSets. The descriptors ignore the API version, so a cluster
  on an older served version gets them too; kinds the cluster does not serve do not appear.
- **Actions and keys** (data in `k9rs_resources::actions::ACTIONS`):
  - Flux: `r` reconcile, `shift-r` force reconcile (HelmRelease, ResourceSetInputProvider, FluxInstance only),
    `s` suspend/resume (the `suspend` action of CronJobs, routed by API group).
  - Argo CD Application: `r` refresh, `shift-r` hard refresh, `shift-z` sync, `s` auto-sync off/on.
  - ApplicationSet: `s` only, which sets `spec.syncPolicy.applicationsSync: create-only` and back.
  - Reconcile, force reconcile, refresh and hard refresh act on every marked row with no dialog: they are
    requests the controller takes when it gets to them. Suspend, auto-sync and sync act on one object.
- **Sync** sets `operation` with `initiatedBy.username: k9rs`, `sync.prune` as asked (off by default; on needs
  the name typed), and `syncOptions` and `retry` copied from `spec.syncPolicy`, which the controller reads only
  from the operation. It is refused while an operation is pending or running.
- **Auto-sync off keeps the policy.** Turning it off removes `spec.syncPolicy.automated` and keeps it as JSON in
  the annotation `k9rs.dev/argocd-automated`; turning it on restores it, or sets `automated: {}` (Argo CD's
  defaults) when there is none. Turning it off again keeps the first copy. ApplicationSets keep their
  `applicationsSync` in `k9rs.dev/argocd-applications-sync` the same way. The `k9rs.dev` domain is already the
  one k9rs writes (`k9rs.dev/owner`).
- **Stale objects:** patches that depend on what the user saw (sync, auto-sync) pin `metadata.resourceVersion`.
  On `409 Conflict` k9rs reads the object again, builds the patch again and tries once more, then reports.
- **Keys local to their kinds.** `shift-r` and `shift-z` are plugin keys elsewhere (cert-manager,
  external-secrets, CloudNativePG, Carvel, the Flux plugins on Helm and OCI repositories). They are built in
  only on the kinds that offer the action (`ActionDef::local_keys`): a k9s plugin on such a key keeps it on every
  other kind, is shadowed on these unless it has `override: true`, and `:warnings` names it. `r` and `s` were
  built-in keys already.

## Consequences

- GitOps clusters are usable with no extra tool, against any Flux or Argo CD version whose fields these are,
  and from anywhere the kubeconfig works.
- k9rs writes two annotations of its own on Argo CD objects while auto-sync is off. Argo CD ignores them; a
  GitOps-managed Application with `k9rs.dev/*` in Git would see them as drift, like any hand edit.
- Hot keys on `shift-r` or `shift-z` need `override: true`, as hot keys work in every view.
- Still open (ROADMAP Phase 4 "GitOps status"): ownership (which Kustomization or Application manages a row),
  Argo CD resource trees and per-resource sync, HelmRelease reset, MCP tools.

## Alternatives considered

- **k9s plugins calling the CLIs** (what k9s users do today): needs the CLIs and, for Argo CD, a session with
  its API server. Kept working: they load as before and may override the built-in keys.
- **The Argo CD API server** for sync and refresh: needs its address and a token, and does the same patch of
  the Application in the end.
- **Global `shift-r`/`shift-z`:** simpler, but would have skipped every k9s plugin on those keys on all kinds.
- **Keeping the automated policy base64-encoded**, as sofka does: JSON in the annotation is readable with
  `kubectl get -o yaml` and needs no decoding.
