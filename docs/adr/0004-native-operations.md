# ADR-0004: Native exec, attach, edit and port-forward, no kubectl runtime dependency

- Status: Proposed
- Date: 2026-12-20

## Context

k9s shells out to the `kubectl` binary for edit, shell, attach and the `dir` view (`view/exec.go`, 10
call sites). The dependency is undocumented and untested. kube-rs 5.3 supports exec, attach and port-forward
over WebSocket (`v4`/`v5.channel.k8s.io`), but **not SPDY**. Recent kubectl releases (from roughly Kubernetes 1.30/1.31)
already default to WebSocket for exec and port-forward.

## Decision

- **Exec and attach:** use kube-rs `AttachedProcess` with a raw-mode PTY bridge. Suspend the TUI, hand the
  terminal over, and restore it on exit and on panic. A spike in Phase 3 evaluates an embedded `tui-term` pane.
- **Edit:** fetch the object and strip `managedFields` and `status`. Write a temp file, open `$KUBE_EDITOR` or
  `$EDITOR`, then send what the user changed as a **JSON merge patch** (field manager `k9rs-edit`), as
  `kubectl edit` does: removed fields are `null`, a changed list is sent whole, and the patch carries the
  `resourceVersion` the edit started from, so a concurrent change is a `409` and the changes are offered for
  another edit of the fresh object. Validation errors reopen the editor with the error added as a comment at
  the top, the way kubectl does.
  Server-side apply is for whole manifests (`:apply`, `:create`) only. It was tried for edits and dropped: an
  apply states everything its manager wants to own, so applying only the changed fields removes what an
  earlier edit had set.
- **Port-forward:** kube-rs `Portforwarder` with a local listener per forward. Forwards reconnect to a new
  pod behind the same Service or workload.
- **File copy:** a native tar stream over exec (`tar cf - path` / `tar xf -`) with progress. Show a clear
  error when the container has no `tar`.
- **Fallback:** if a WebSocket upgrade fails with a protocol error, retry with `kubectl` if it is
  on PATH, and tell the user once. The `--legacy-exec` option forces the fallback.

## Consequences

- One static binary works on a machine without kubectl.
- Exec, port-forward and edit get end-to-end tests on kind in CI.
- PTY handling on Windows (ConPTY) needs early testing.

## Alternatives considered

- **Keep shelling out** (k9s): fewer lines of code, but untestable and a hidden dependency.
- **Implement SPDY ourselves:** high effort for a shrinking set of clusters.
