# ADR-0010: Supported Kubernetes versions follow kube-rs

- Status: Accepted (2026-12-21)
- Date: 2026-12-21

## Context

Maintainer direction: "copy what other folks do." Reference points:

- **Upstream Kubernetes** maintains the three most recent minor releases, each with about a year of patches.
- **kube-rs** (our client) defines a Minimum Supported Kubernetes Version (MK8SV) as **5 releases below the
  latest** version in its generated types, "intended to match stable channel support within major cloud
  providers" ([kube.rs/kubernetes-version](https://kube.rs/kubernetes-version/)).
- **Cloud providers** typically offer 3–4 minors, plus extended support for older ones.
- k8s-openapi 0.29.0 (used with kube 5.3) ships types for `v1_33` … `v1_37`.

## Decision

- **Adopt kube-rs's policy as ours:** the newest Kubernetes minor in the `k8s-openapi` we use, and the 5 minors
  below it. With kube 5.3 and k8s-openapi 0.29 that is **1.32–1.37**. 1.32 has no generated types, so it works
  through dynamic objects on a best-effort basis.
- Build with the `latest` k8s-openapi feature. Typed structs are used only for mutating actions. Views use
  `DynamicObject` and server-side columns, so newer and older clusters degrade gracefully instead of failing.
- **CI matrix (kind), planned:** oldest typed (1.33), middle (1.35) and newest (1.37). Today the e2e job
  runs one kind version. Each kube or k8s-openapi upgrade moves the window.
- The README states the supported window.
- **Behaviour outside the window:** k9rs still connects and says so once in the status line (*cluster 1.29 is
  older than the supported range 1.32-1.37*). It disables nothing: a feature whose API is missing reports the
  server's error. The range is `SUPPORTED` in `crates/k9rs/src/controller/version.rs`; change it with
  `k8s-openapi`.

## Consequences

- There is no separate policy to maintain: upgrading kube is the support policy.
- Users on very old clusters, such as long-lived on-prem ones, get best-effort support, as in kdash, kubetui and k9s today.
