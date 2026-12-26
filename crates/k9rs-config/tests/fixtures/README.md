# Fixtures from k9s

These files are copied from [k9s](https://github.com/derailed/k9s) (commit 8aff312,
`internal/config/testdata/` and `skins/`) and are licensed under Apache-2.0; see
`LICENSE-k9s`. They pin the compatibility tests required by ADR-0005.

`k9s/` holds copies, unchanged, from the same commit, so that the compatibility
tests run everywhere:

| Here | In k9s |
|---|---|
| `k9s/skins/` | `skins/*.yaml` |
| `k9s/plugins/` | `plugins/*.yaml` (also read by `k9rs-plugin`'s tests) |
| `k9s/contexts/` | `internal/config/data/testdata/configs/*.yaml` |
| `k9s/aliases-plain.yaml` | `internal/config/testdata/aliases/plain.yaml` |
| `k9s/config-default.yaml` | `internal/config/testdata/configs/default.yaml` |
