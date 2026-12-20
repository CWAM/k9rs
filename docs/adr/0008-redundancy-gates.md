# ADR-0008: Redundancy is prevented by architecture and CI gates

- Status: Proposed
- Date: 2026-12-20

## Context

The project brief says redundant code should be caught and removed. k9s shows how duplication builds
up: 4 registries, 2 pod-status implementations, 2 worker pools (one unused), 4 near-identical
fsnotify watchers, `logOptions` in 6 views, and `GetInstance` in 7 DAOs.

## Decision

1. **One owner per concept.** The architecture ([ROADMAP §3](../ROADMAP.md#3-architecture-at-a-glance)) names a
   single module for each of: the resource registry, computed status functions, the action table, the file-watch
   service, the filter engine, the job runner, and Quantity and time formatting. `CONTRIBUTING.md` lists them.
2. **CI gates** (blocking):
   - `cargo clippy -D warnings` with workspace lints (`pedantic` warn).
   - `cargo machete` for unused dependencies.
   - `cargo deny check` for advisories, licences, and duplicate crate versions (`multiple-versions = "warn"`, ratcheted to `deny`).
   - A copy-paste detector over `crates/**.rs` (`jscpd`, or a Rust-aware tool if it proves better) with a
     token threshold. The baseline is committed and can only shrink.
3. **Signals** (non-blocking): `cargo llvm-cov` coverage reported on each PR, so dead code shows as uncovered;
   a quarterly `cargo +nightly udeps` and dead-code sweep tracked as an issue.
4. **PR template** asks: "Does this duplicate an existing helper? Could it be a descriptor or config entry instead of code?"

## Consequences

- Some friction for contributors. The ratchet keeps it proportional.
- Copy-paste detection has false positives (tests, descriptors). Exclude `tests/` and generated files, and review the baseline on purpose.

## Alternatives considered

- **Review only:** k9s shows that this doesn't hold up over 7 years and 2,400 issues.
