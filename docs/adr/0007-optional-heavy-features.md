# ADR-0007: Heavy features (vuln scanning, benchmarks) are optional

- Status: Proposed
- Date: 2026-12-20

## Context

k9s embeds grype and syft for image vulnerability scanning, which dominates its ~430-line `go.mod`, and
embeds `hey` for HTTP benchmarks. Few users need these features, but everyone pays for them in build time,
binary size and attack surface.

## Decision

- The default build includes only what daily cluster work needs.
- **Vulnerability data:** first read reports that already exist in the cluster (Trivy Operator
  `VulnerabilityReport` and Kubescape CRDs) through descriptors. On-demand scans run an external `trivy` or
  `grype` binary when one is on PATH, and parse its JSON output. No scanner libraries are embedded.
- **Benchmarks:** deferred. If they come back, a small built-in HTTP load runner sits behind
  `--features bench` and is reached through a port-forward.
- Optional capabilities would use cargo features (`lua`, `bench`), listed by a `k9rs info` command.

**As built so far:** there are no cargo features, and `k9rs info` says `features: none`
([ADR-0015](0015-headless-output-and-exit-codes.md)); MCP is a separate binary (`k9rs-mcp`).
On-demand scans, report descriptors and benchmarks are not built.

## Consequences

- A smaller, faster-building default binary with fewer advisories to track.
- Users who relied on built-in k9s scanning need trivy or grype installed, or a scanner operator in the cluster.

## Alternatives considered

- **Embed a Rust scanner:** no mature equivalent exists, and it would bring the same weight back.
