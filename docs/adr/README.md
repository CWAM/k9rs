# Architecture Decision Records

Lightweight ADRs: one decision per file, numbered, never rewritten. A new ADR
supersedes an old one. Status values: *Proposed* → *Accepted* → (*Superseded by NNNN*).

| # | Decision | Status |
|---|---|---|
| [0001](0001-watch-driven-data-plane.md) | Watch-driven data plane on kube-runtime reflectors | Proposed |
| [0002](0002-descriptor-driven-resources.md) | Descriptor-driven resources and actions as data | Proposed |
| [0003](0003-tui-stack.md) | ratatui + crossterm + tokio, TEA action loop, virtualised table | Proposed |
| [0004](0004-native-operations.md) | Native exec, attach, edit and port-forward, no kubectl runtime dependency | Proposed |
| [0005](0005-k9s-config-compatibility.md) | First-run import of k9s config; kubeconfigs referenced, not copied | Accepted |
| [0006](0006-plugin-tiers.md) | Plugin tiers: k9s shell plugins → JSON-RPC → scripting | Proposed |
| [0007](0007-optional-heavy-features.md) | Heavy features (vuln scanning, benchmarks) are optional | Proposed |
| [0008](0008-redundancy-gates.md) | Redundancy is prevented by architecture and CI gates | Proposed |
| [0009](0009-license.md) | License: Unlicense OR MIT (as ripgrep) | Accepted |
| [0010](0010-kubernetes-version-support.md) | Supported Kubernetes versions follow kube-rs (latest and 5 below) | Accepted |
| [0011](0011-state-and-per-context-config-layout.md) | Where state and per-context config live | Accepted |
| [0012](0012-gitops-actions.md) | Flux CD and Argo CD actions are patches of the object | Proposed |
| [0013](0013-why-and-timeline.md) | Why and timeline: evidence rules and an in-memory log fed by the watches | Proposed |
| [0015](0015-headless-output-and-exit-codes.md) | Headless modes: output and exit codes | Accepted |
| [0016](0016-tls-workarounds.md) | Opt-in TLS workarounds: v1 client certificates, no resumption, exact-CA server certificates | Accepted |
| [0017](0017-linux-package-repositories.md) | Signed apt, rpm, pacman and apk repositories | Proposed |

Template: Context · Decision · Consequences · Alternatives considered.
