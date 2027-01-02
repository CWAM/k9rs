# ADR-0015: Headless modes, their output and exit codes

- Status: Accepted
- Date: 2027-01-02

## Context

Scripts, CI jobs and bug reports need answers without a terminal: can k9rs reach the cluster, what is in a
table, which build and which files are in use. What scripts read cannot change freely.

The modes follow ideas from [sofka](https://github.com/nklmilojevic/sofka) (`src/main.rs`, `src/snapshot.rs`,
`src/diagnostics.rs` @ 91ad233, MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević); the code is k9rs's own.

## Decision

`k9rs --check`, `k9rs --snapshot <text|json|yaml> -c <command>` and `k9rs info [--offline]` set up no terminal,
write no state (no log unless `--log-file` is given, no discovery cache, no migration or first-run import) and
only read from the API server. Exec credential plugins never get a terminal; one with `interactiveMode: Always`
is refused.

**Exit codes**

| Code | Meaning |
|---|---|
| 0 | Everything asked for worked |
| 1 | Cannot connect or authenticate; `--snapshot`: the table cannot be listed (403 included) or the context is unknown |
| 2 | Usage: bad flags, not a resource table, unknown resource, bad filter or selector |
| 3 | `--check` only: connected, but a probe failed |

**`--check`** prints `key: value` lines: `connected`, `context`, `cluster`, `server` (without credentials),
`kubernetes`, `namespace`, `kinds`, `unread API groups`, `resolve <word>` for `pods po deploy svc no ns cm`,
`namespaces` (a count, or `not permitted`), `watch`, `status`. Scripts should look keys up, not count lines.
Any of these makes it 3: an unread API group, an unresolved word, a namespace list that fails (403 included), a
pods watch that does not deliver its first list within the connection timeout.

**`--snapshot`** takes what `-c` takes for one resource table: aliases, a namespace (or `-n`/`-A`), `-l`,
`--fields`, `/filter`, `@context`. Mixed views, Helm and other commands are usage errors.

- JSON and YAML: `{captured_at, context, cluster, namespace, resource, filter, columns, rows}`. `captured_at`
  is RFC 3339 UTC; `namespace` is `all`, one name or `a,b`, and empty for cluster-scoped kinds; `resource` is
  `group/version/plural`; `columns` is a list of names and `rows` a list of lists of strings, in column order.
- Text: the column names and the rows, aligned, two or more spaces apart. No header lines, no colour.
- Every string from the cluster is escaped (`<U+001B>`) in all three formats, as the TUI shows it; newlines and
  tabs become spaces.
- The table is the TUI's: the same descriptor (`views.yaml` included), server `Table` or CRD columns, filter,
  default filter and sort (`views.yaml` `sortColumn`, else `NAME`). Ages are text, as displayed.

Not in a snapshot: wide columns, the column layout chosen with the picker, hidden completed pods, and the
live-only `EV`, port-forward marks and CPU sparkline. Where RBAC refuses a cluster-wide list, the TUI narrows to
permitted namespaces; a snapshot fails instead, so that a script never takes part of a table for all of it.

## Consequences

- Removing or renaming a key, changing an exit code or the JSON shape is a breaking change.
- Columns may be added to a built-in descriptor; scripts should find cells by column name.

## Alternatives considered

- **Draw the TUI into an off-screen buffer and print it:** truncates to a fixed size and gives scripts nothing to
  parse.
- **Raw objects:** `kubectl get -o json` does that, and it would print Secret data.
- **`--headless`:** taken: it is k9s's flag that hides the header.
