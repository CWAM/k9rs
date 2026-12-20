# Architecture Decision Records

Lightweight ADRs: one decision per file, numbered, never rewritten. A new ADR
supersedes an old one. Status values: *Proposed* → *Accepted* → (*Superseded by NNNN*).

| # | Decision | Status |
|---|---|---|
| [0001](0001-watch-driven-data-plane.md) | Watch-driven data plane on kube-runtime reflectors | Proposed |
| [0002](0002-descriptor-driven-resources.md) | Descriptor-driven resources and actions as data | Proposed |
| [0003](0003-tui-stack.md) | ratatui + crossterm + tokio, TEA action loop, virtualised table | Proposed |
| [0004](0004-native-operations.md) | Native exec, attach, edit and port-forward, no kubectl runtime dependency | Proposed |
| [0005](0005-k9s-config-compatibility.md) | Read k9s config formats, own state separately | Proposed |
| [0006](0006-plugin-tiers.md) | Plugin tiers: k9s shell plugins → JSON-RPC → scripting | Proposed |
| [0007](0007-optional-heavy-features.md) | Heavy features (vuln scanning, benchmarks) are optional | Proposed |
| [0008](0008-redundancy-gates.md) | Redundancy is prevented by architecture and CI gates | Proposed |

Template: Context · Decision · Consequences · Alternatives considered.
