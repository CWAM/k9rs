# k9rs

A Kubernetes terminal UI written in Rust — a ground-up rewrite of
[k9s](https://github.com/derailed/k9s), aiming to be faster, leaner, and more
capable, borrowing ideas from Lens and from best-in-class Rust CLIs such as
ripgrep and bat.

> Status: **Phase 0 (foundations)**. The workspace, core contracts, TEA loop and CI exist; the binary opens an empty TUI and quits. No cluster features yet — see the roadmap.

## Docs

| Doc | What it is |
|---|---|
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | Crate graph, core contracts, data flow |
| [CONTRIBUTING.md](CONTRIBUTING.md) | Checks, adding a resource kind, PR checklist |
| [docs/ROADMAP.md](docs/ROADMAP.md) | Phased plan from skeleton to 1.0 and beyond |
| [docs/research/](docs/research/) | Source research: k9s architecture, GitHub feature requests, Lens & competitors, Rust ecosystem |
| [docs/adr/](docs/adr/) | Architecture Decision Records |

## Goals

1. Feature parity with k9s for daily workflows, with less code: one generic
   resource pipeline instead of per-kind copy-paste.
2. Fast on big clusters: bounded memory, virtualized tables, incremental updates.
3. Features k9s users have asked for for years, plus the best of Lens, in a terminal.
4. Compatible where it counts: reads existing k9s config, skins, aliases and plugins.

## License

Dual-licensed under the [Unlicense](UNLICENSE) or [MIT](LICENSE-MIT), at your
option (same as ripgrep). See [COPYING](COPYING) and
[ADR-0009](docs/adr/0009-license.md).
