# Changelog

## 0.1.0 - 2026-12-29

The first release: a Kubernetes TUI written in Rust that reads and keeps the
k9s config, skins, plugins and aliases. This entry summarises what is in it;
the 395 commits that built it are in the git history.

### Features

- **Watch-driven tables** for any kind, CRDs included, with built-in columns
  for 46 common kinds, custom columns from `views.yaml`, and CPU and memory
  from metrics-server.
- **k9s-style commands and filters:** `:pods kube-system`, `-l app=web`,
  `@context`, regex with smart case, `!` inverse, `-f` fuzzy.
- **YAML and describe** for every kind, highlighted, with search, copy and
  secret decoding on request.
- **Logs** for pods and workloads: time windows, previous containers,
  timestamps, JSON mode, level filter, per-source muting, marks, save and pipe.
- **Actions:** edit, delete, kill, scale, restart, rollback, set image,
  cronjob trigger and suspend, cordon, drain, and purging completed and failed
  pods. RBAC-aware, all gone in read-only mode, and deletes bound to the
  selected object's UID.
- **Shell, attach, node shell and port-forwards** without `kubectl`, which
  stays an optional fallback.
- **Helm releases** (`:helm`), an **xray** tree (`:xray`), and **diffs**
  against last-applied or across namespaces and contexts (`:diff`).
- **Tabs and split panes**, each with its own views, namespace and filter;
  `restore_tabs` reopens them.
- **k9s compatibility:** first-run import of the k9s config, skins, plugins,
  aliases, hotkeys and views; kubeconfigs are referenced by path, never copied.
  Keys can be changed in `keymap.yaml`.
- **`k9rs-mcp`**, an MCP server for AI assistants: read-only by default;
  with `--allow-write`, writes are confirmed by the user through the client
  where it can ask (`--require-elicitation` refuses them otherwise).

### Safety

- Cluster text (names, labels, annotations, logs) that reaches a file, a
  pipe, the clipboard or an MCP client shows control, bidi and zero-width
  characters as visible `<U+XXXX>`.
- Plugins that pass cluster values to a shell script (POSIX shells,
  PowerShell, `cmd`) ask first when a value contains shell syntax.
- Credential-bearing files are written readable by you only; the window
  title and screen never carry raw escape sequences.

### Install

Archives for Linux (x86_64 and aarch64, glibc and musl), macOS (Intel and
Apple silicon) and Windows (x86_64), shell and PowerShell installers, a
Homebrew formula (`cwam/homebrew-tap`), and `cargo install k9rs`.
