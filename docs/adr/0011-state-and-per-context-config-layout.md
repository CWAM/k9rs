# ADR-0011: Where state and per-context config live

- Status: Accepted
- Date: 2026-12-21

## Context

Two layouts for per-context config had grown up: the importer wrote
`contexts/<cluster>/<context>/config.yaml`, while theme selection and favourites
read `clusters/…`, so imported per-context skins and favourites were ignored.
Favourite namespaces and saved port-forwards had their own files beside
`state.yaml`.

## Decision

1. **One path, k9s's.** Per-context config is
   `<config dir>/clusters/<cluster>/<context>/config.yaml`
   (ADR-0005: the k9rs dir mirrors k9s formats). Names are made path-safe as k9s
   does (`[:/]+` → `-`; other unsafe characters → `-`).
   `k9rs_config::paths::context_config_path` is the only function that builds
   it, and `load_context_config` the only loader.
2. **One state file.** `state.yaml` holds, per `cluster/context`: `namespace`,
   `view`, `favorites` and `port_forwards`. `k9rs-config` defines
   `SavedForwardConfig`; the binary converts it to and from the kube type, so
   config does not depend on kube.
3. **Writes are safe.** All writes go through `StateFile::update`: unknown
   fields are kept, the file is replaced atomically, and an unreadable file is
   never overwritten.
4. **One-time migration** at startup (`k9rs_config::migrate`): `favorites.yaml`
   and `port_forwards.yaml` are merged into `state.yaml` and removed only after
   it is written; `contexts/…` files move to `clusters/…` (an existing file
   there wins). Each step is logged.

## Consequences

- An older k9rs build run afterwards does not see the moved files.
- Two different names can sanitise to the same directory, as in k9s.
- The import only knows k9s's sanitised directory names, so the state it writes
  may be keyed by them; `StateFile::context` looks up both spellings.
- The write lock is per process. Two k9rs processes writing at once can lose one
  update, though the file stays valid.

## Alternatives considered

- **Keep `contexts/`:** differs from k9s for no benefit.
- **Read both directories for ever:** two layouts to maintain.
