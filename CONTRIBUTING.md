# Contributing to k9rs

Thanks for helping. Read [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) first; the
decisions are in [docs/adr/](docs/adr/).

## Licensing

k9rs is dual-licensed **Unlicense OR MIT** ([ADR-0009](docs/adr/0009-license.md)).
Contributions are accepted under the same terms (inbound = outbound): by opening
a pull request you agree your work may be used under either licence. Do not copy
code from GPL/AGPL projects. k9s itself is Apache-2.0: you may read it for
behaviour, but do not paste its code.

## Getting set up

* Rust stable. MSRV is **1.95** (set in `Cargo.toml`; there is deliberately no
  `rust-toolchain.toml`, so your installed stable is used).
* Optional: `cargo-nextest`, `cargo-insta`, `cargo-deny`, `cargo-machete`, Node (for `jscpd`).
* Tip: `export CARGO_TARGET_DIR=~/target-shared` to share build output across checkouts.

## Running the checks

```sh
cargo xtask ci        # cargo fmt --check, clippy -D warnings, cargo test
```

CI also runs on Linux, macOS and Windows: `cargo doc`, an MSRV (1.95) build,
`cargo deny check`, `cargo machete` and the duplication gate below.

## How to add a resource kind

The target is **one descriptor entry and no new view code** (ADR-0002).

1. Open `crates/k9rs-resources/src/lib.rs` and add a `Descriptor` to `Registry::builtin()`:
   the `Gvr`, whether it is namespaced, and its `ColumnSpec`s.
2. If a column needs a computed value (like pod status), add **one** function in
   `k9rs-resources` and reference it from the descriptor. Do not compute it in the UI.
3. Add a unit test that renders a sample JSON object into a `Row`.
4. Kinds with no descriptor still work through the generic fallback (server-side
   `Table` columns), so only add one when you need custom columns, health or actions.

Phase 0 ships only the descriptor skeleton; the full column/health/action model
arrives in Phase 1.

## Duplication gate and the ratchet

`jscpd` scans `crates/` (tests and snapshots excluded, see `.jscpd.json`) with
`--min-tokens 70`. CI fails if duplicated code exceeds `JSCPD_THRESHOLD`
(in `.github/workflows/ci.yml`, currently **1 %**; the measured baseline is 0 %).

It is a ratchet: when the real number drops, lower the threshold in the same PR;
**never raise it**. If you hit a false positive (descriptors and generated code
are the usual suspects), prefer restructuring; otherwise discuss exclusions in the PR.
Run it locally with `npx jscpd@4 crates --config .jscpd.json`.

## Pull request checklist

(also in the PR template, from [ADR-0008](docs/adr/0008-redundancy-gates.md))

- [ ] `cargo xtask ci` passes.
- [ ] Does this duplicate an existing helper? Check the "one owner per concept" table in ARCHITECTURE.md.
- [ ] Could it be a descriptor or config entry instead of code?
- [ ] New behaviour has a test; screens have an `insta` snapshot.
- [ ] No new dependency without a reason (machete and deny must stay green).
- [ ] Docs or an ADR are updated if a decision changed.

## Commit style

Conventional commits (`feat(tui): …`, `fix(kube): …`, `docs: …`), small and logical.
