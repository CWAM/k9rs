# ADR-0009: License — Unlicense OR MIT

- Status: Accepted (2026-12-21)
- Date: 2026-12-21

## Context

Maintainer direction: "use whatever license is the most free." The usual options:

| License | What users must do | Notes |
|---|---|---|
| Unlicense / CC0 / 0BSD | Nothing | Public-domain dedication (Unlicense, CC0) or no-attribution permissive (0BSD). Some legal teams distrust public-domain dedications, because not every jurisdiction lets you give up copyright |
| MIT | Keep the copyright notice | The most widely accepted permissive license |
| MIT OR Apache-2.0 | Keep the notice; Apache adds an explicit patent grant | The Rust ecosystem's default (bat, kube-rs, ratatui) |
| GPL / AGPL | Share modifications under the same terms | "Free" in the copyleft sense, but restrictive for anyone embedding the code |

## Decision

**Dual-license `Unlicense OR MIT`**, exactly as ripgrep does (`license = "Unlicense OR MIT"` in its `Cargo.toml`,
with `UNLICENSE`, `LICENSE-MIT` and `COPYING` at the repo root).

- The Unlicense puts the code in the public domain, which is as free as it gets.
- MIT is the fallback for jurisdictions or companies that won't accept a public-domain dedication, so nobody is blocked.
- Contributions are accepted under the same dual license (inbound = outbound), stated in `CONTRIBUTING.md`.

## Consequences

- No explicit patent grant (Apache-2.0 has one, MIT and the Unlicense don't). This matches ripgrep and is acceptable for a client tool.
- **Third-party material keeps its own license.** k9s is Apache-2.0. k9rs contains no k9s code, because the
  design was learned by reading it. What is copied verbatim today is test data: the k9s config, skin
  and plugin files in `crates/k9rs-config/tests/fixtures/`, beside k9s's licence (`LICENSE-k9s`) and a README
  naming the commit, and left out of the published crate. Anything copied into what k9rs ships (bundled skins,
  say) goes in `third_party/` with k9s's `LICENSE` and a `NOTICE` entry, listed in `COPYING`.
- `cargo-deny` allows only licences compatible with distributing a binary (MIT, Apache-2.0, BSD, ISC,
  Unicode, Zlib, MPL-2.0 file-level), so every dependency stays permissive.

## Alternatives considered

- **MIT OR Apache-2.0:** the Rust default, with a patent grant, but less free than a public-domain option.
- **0BSD alone:** maximally permissive, but less familiar to legal reviewers than MIT.
- **CC0:** it explicitly withholds any patent grant, and Fedora stopped accepting it for code in 2022.
