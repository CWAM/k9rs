# k9rs-mcp

A [Model Context Protocol](https://modelcontextprotocol.io) server that lets an
AI assistant inspect a Kubernetes cluster through the same data plane as k9rs.
It speaks MCP over stdio. It is **read-only unless you say otherwise**.

```sh
cargo install --path crates/k9rs-mcp
k9rs-mcp --context my-dev-cluster
```

## How it works

MCP is a small protocol that lets an AI app (the *client*: Claude Desktop,
Claude Code, others) call tools that a separate program (the *server*: this
binary) provides. With the stdio transport there is no network port:

1. The client starts `k9rs-mcp` as a child process, with the command and
   arguments from its config, and talks to it over stdin and stdout. Each
   line is one JSON-RPC 2.0 message. Logs and the audit trail go to stderr,
   so they never mix with the protocol.
2. **Handshake.** The client sends `initialize`; the server answers with its
   name, version and capabilities (tools only), plus short instructions for
   the model.
3. **Discovery.** The client sends `tools/list`. The server returns each tool's
   name, a one-line description and a JSON Schema of its arguments
   (`src/tools.rs`). The client shows these to the model. Without
   `--allow-write` the mutating tools are not in the list at all.
4. **Calls.** When the model decides a tool helps, the client sends
   `tools/call` with the name and arguments, for example
   `{"name":"get_logs","arguments":{"pod":"web-1","tail_lines":200}}`.
   The server checks them, makes the Kubernetes API calls through the same
   `k9rs-kube` client and `k9rs-resources` descriptors as the TUI, redacts
   Secrets (`src/sanitize.rs`), trims the result to `--max-response-bytes`,
   and returns it as text. Errors (RBAC denied, not found, timeout) come back
   as tool errors the model can read and react to.
5. The client closes stdin when the chat ends, and the server exits.

The model never talks to the cluster directly and never sees your
kubeconfig: it only sees tool descriptions and tool results. The
[`rmcp`](https://crates.io/crates/rmcp) crate does the JSON-RPC framing;
`src/server.rs` implements its `ServerHandler` (handshake, list, dispatch) and
`src/read.rs` / `src/write.rs` hold the tools.

To watch the messages yourself, run the MCP Inspector:
`npx @modelcontextprotocol/inspector k9rs-mcp --kubeconfig target/e2e/kubeconfig --context kind-k9rs-e2e`
(the throwaway cluster from `cargo xtask e2e --keep`, or any context of yours).

## Client configuration

Claude Desktop (`claude_desktop_config.json`), or a project's `.mcp.json` for
Claude Code. Use an absolute path to the binary if it is not on the client's `PATH`.

```json
{
  "mcpServers": {
    "kubernetes": {
      "command": "k9rs-mcp",
      "args": ["--context", "my-dev-cluster", "--kubeconfig", "/home/me/.kube/config"]
    }
  }
}
```

Claude Code can also add it from the command line:

```sh
claude mcp add kubernetes -- k9rs-mcp --context my-dev-cluster
```

Name the context explicitly. Without `--context` the server takes the
kubeconfig's current context, which may not be the one you expect.

## Options

| Flag | Default | Meaning |
|---|---|---|
| `--kubeconfig <path or glob>` | `$KUBECONFIG`, else `~/.kube/config` | Repeatable; files are merged. |
| `--context <name>` | current context | The one cluster this server talks to. |
| `--allow-write` | off | Offer the mutating tools. |
| `--allow-secrets` | off | Let `get_resource` return Secret values. |
| `--connect-timeout <s>` | 10 | Connecting and API discovery. |
| `--request-timeout <s>` | 30 | One tool call. |
| `--max-response-bytes <n>` | 100000 | Longer results are cut and marked. |

## Tools

| Tool | Arguments (`?` = optional) |
|---|---|
| `list_contexts` | |
| `list_resources` | `kind`, `namespace?`, `label_selector?`, `field_selector?`, `limit?`, `format?` (table, json), `wide?` |
| `get_resource` | `kind`, `name`, `namespace?`, `format?` (yaml, json), `reveal_secrets?` |
| `describe` | `kind`, `name`, `namespace?` |
| `get_events` | `namespace?`, `involved_object?` (`name` or `Kind/name`), `limit?` |
| `get_logs` | `pod`, `container?`, `namespace?`, `tail_lines?`, `since_seconds?`, `previous?` |
| `top_pods` | `namespace?`, `sort_by?` (cpu, memory), `limit?` |
| `top_nodes` | `sort_by?`, `limit?` |
| `xray` | `kind`, `name`, `namespace?` |
| `diff_last_applied` | `kind`, `name`, `namespace?` |
| `can_i` | `verb`, `resource` (`pods`, `pods/exec`), `namespace?` |
| `scale` ✎ | `kind`, `name`, `namespace`, `replicas`, `confirm` |
| `restart` ✎ | `kind`, `name`, `namespace`, `confirm` |
| `delete` ✎ | `kind`, `name`, `namespace?` (required if namespaced), `confirm` |
| `cordon` ✎ | `node`, `uncordon?`, `confirm` |

✎ only with `--allow-write`.

`kind` accepts anything k9rs does: `pods`, `po`, `Deployment`, `svc`,
`apps/v1/deployments`, CRD short names. In `list_resources`, `get_events` and
`top_pods` an omitted namespace means **all namespaces**; elsewhere it means the
context's namespace.

## Safety model

* **RBAC is the boundary.** The server acts as your kubeconfig user. To give an
  assistant less than you have, point `--kubeconfig` at a restricted service
  account.
* **Read-only by default.** Without `--allow-write` the mutating tools are not
  listed and cannot be called.
* **`confirm: true`** is required on every mutating call. It is a guard against
  accidents, not against a determined model: the model supplies the argument.
  Keep your client's per-tool approval on for the ✎ tools.
* **Audit:** each mutating call is written to stderr when requested and again
  with its outcome.
* **Secrets:** values are shown as `<redacted>`. Seeing them takes both
  `--allow-secrets` and `reveal_secrets: true`. This covers Secret objects only:
  credentials written into ConfigMaps, environment variables, logs, events or
  custom resources are returned as they are, and anyone who may create pods or
  exec can obtain Secrets by other means.
* **Untrusted content:** logs, events and annotations can contain text written
  to influence a model. Treat that as a reason to stay read-only on clusters you
  do not fully control.
