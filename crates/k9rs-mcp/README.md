# k9rs-mcp

A [Model Context Protocol](https://modelcontextprotocol.io) server that lets an
AI assistant inspect a Kubernetes cluster through the same data plane as k9rs.
It speaks MCP over stdio or Streamable HTTP. It is **read-only unless you say
otherwise**.

```sh
cargo install --path crates/k9rs-mcp
k9rs-mcp --context my-dev-cluster
```

## How it works

MCP is a small protocol that lets an AI app (the *client*: Claude Desktop,
Claude Code, others) call tools that a separate program (the *server*: this
binary) provides: *tools* the model calls and *resources* (documents addressed
by URI) the client can attach to a conversation. With the default stdio
transport there is no network port:

1. The client starts `k9rs-mcp` as a child process, with the command and
   arguments from its config, and talks to it over stdin and stdout. Each
   line is one JSON-RPC 2.0 message. Logs and the audit trail go to stderr,
   so they never mix with the protocol.
2. **Handshake.** The client sends `initialize`; the server answers with its
   name, version and capabilities (tools and resources), plus short
   instructions for the model.
3. **Discovery.** The client sends `tools/list`. The server returns each tool's
   name, a one-line description and a JSON Schema of its arguments
   (`src/tools.rs`). The client shows these to the model. Without
   `--allow-write` (or on a [read-only](#safety-model) context) the mutating tools are not in the list at all.
   `resources/list` and `resources/templates/list` do the same for
   [resources](#resources).
4. **Calls.** When the model decides a tool helps, the client sends
   `tools/call` with the name and arguments, for example
   `{"name":"get_logs","arguments":{"pod":"web-1","tail_lines":200}}`.
   The server checks them, makes the Kubernetes API calls through the same
   `k9rs-kube` client and `k9rs-resources` descriptors as the TUI, redacts
   Secrets (`k9rs_resources::redact`, as in the TUI), trims the result to `--max-response-bytes`,
   and returns it as text. Errors (RBAC denied, not found, timeout) come back
   as tool errors the model can read and react to.
5. A `resources/read` goes through the same code as the matching tool.
6. The client closes stdin when the chat ends, and the server exits.

The model never talks to the cluster directly and never sees your
kubeconfig: it only sees tool descriptions and tool results. The
[`rmcp`](https://crates.io/crates/rmcp) crate does the JSON-RPC framing;
`src/server.rs` implements its `ServerHandler` (handshake, list, dispatch),
`src/read.rs` / `src/write.rs` hold the tools, `src/resources.rs` maps URIs to
them and `src/http.rs` is the [HTTP transport](#http-transport), which carries
the same messages as `POST` requests instead of lines.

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

## HTTP transport

```sh
# A token you choose, kept in a file only you can read:
(umask 077 && openssl rand -hex 32 > ~/.config/k9rs-mcp.token)
k9rs-mcp --context my-dev-cluster --http 127.0.0.1:8080 \
  --http-token-file ~/.config/k9rs-mcp.token
```

The endpoint is `http://127.0.0.1:8080/mcp` (MCP Streamable HTTP, stateless:
no session ids, each `POST` is answered with JSON, `GET` is not offered).
A token file that group or others can read or write is refused. Without
`--http-token-file` a random 256-bit token is generated at start; it changes on
every restart. On a terminal it is printed to stderr; otherwise (a supervisor or
IDE that logs stderr) it is written, readable by you only, to
`<k9rs state dir>/mcp-token-<port>`, and the path is printed. Port `0` picks a
free port, printed at start.

Claude Code:

```sh
claude mcp add --transport http kubernetes http://127.0.0.1:8080/mcp \
  --header "Authorization: Bearer $(cat ~/.config/k9rs-mcp.token)"
```

or in `.mcp.json` (with the token in an environment variable, not in the file):

```json
{
  "mcpServers": {
    "kubernetes": {
      "type": "http",
      "url": "http://127.0.0.1:8080/mcp",
      "headers": { "Authorization": "Bearer ${K9RS_MCP_TOKEN}" }
    }
  }
}
```

Security model. With stdio only the program that started the server can talk to
it; a port can be reached by others, so:

* **Loopback only.** Any other address is refused unless
  `--http-allow-remote` is given.
* **Bearer token** on every request, compared in constant time. Whoever has it
  has everything this server offers, with your RBAC rights. Other local users
  can reach a loopback port, so the token is what keeps them out: keep the file
  private, and mind that a printed token stays in terminal scrollback.
* **`Origin`** must be absent (non-browser clients) or a `localhost`,
  `127.0.0.1` or `[::1]` page, and on a loopback bind **`Host`** must be a
  loopback name too. Together they stop web pages and DNS rebinding from
  reaching the server through your browser. No CORS headers are sent.
* **No TLS.** With `--http-allow-remote` the token and everything read cross the
  network in clear text, and `Host` is no longer checked. Put a TLS-terminating
  proxy or an SSH tunnel in front; prefer a tunnel to a loopback bind.

## Options

| Flag | Default | Meaning |
|---|---|---|
| `--kubeconfig <path or glob>` | `$KUBECONFIG`, else `~/.kube/config` | Repeatable; files are merged. |
| `--context <name>` | current context | The one cluster this server talks to. |
| `--allow-write` | off | Offer the mutating tools, unless the k9rs config says [read-only](#safety-model). |
| `--require-elicitation` | off | Refuse writes unless the client can [ask you](#safety-model). |
| `--allow-secrets` | off | Let `get_resource` return Secret values. |
| `--list-all-contexts` | off | Let `list_contexts` show every kubeconfig context, not only the server's. |
| `--connect-timeout <s>` | 10 | Connecting and API discovery. |
| `--request-timeout <s>` | 30 | One tool call. |
| `--max-response-bytes <n>` | 100000 | Longer results are cut and marked. |
| `--http <addr>` | off (stdio) | Serve [Streamable HTTP](#http-transport) on this IP and port. |
| `--http-token-file <path>` | generated | Bearer token, at least 16 characters, in a file only you can read (`chmod 600`). |
| `--http-allow-remote` | off | Let `--http` use a non-loopback address. |
| `--allow-v1-client-cert` | off | Accept an X.509 v1 client certificate from the kubeconfig. |
| `--no-tls-resumption` | off | Never resume a TLS session (for servers that answer one with 401). |

These two, and `trust_exact_server_cert`, can also be set for the context in
k9rs's per-context `config.yaml` (`k9rs: tls:`); see
[TLS troubleshooting](../../README.md#tls-troubleshooting). Those that are on
are named on stderr at start.

## Tools

| Tool | Arguments (`?` = optional) |
|---|---|
| `list_contexts` | |
| `list_resources` | `kind`, `namespace?`, `label_selector?`, `field_selector?`, `limit?`, `format?` (table, json), `wide?` |
| `get_resource` | `kind`, `name`, `namespace?`, `format?` (yaml, json), `reveal_secrets?` |
| `describe` | `kind`, `name`, `namespace?` |
| `explain` | `kind`, `field?` (dot path) |
| `get_events` | `namespace?`, `involved_object?` (`name` or `Kind/name`), `limit?` |
| `get_logs` | `pod`, `container?`, `namespace?`, `tail_lines?`, `since_seconds?`, `previous?` |
| `top_pods` | `namespace?`, `sort_by?` (cpu, memory), `limit?` |
| `top_nodes` | `sort_by?`, `limit?` |
| `xray` | `kind`, `name`, `namespace?` |
| `diff_last_applied` | `kind`, `name`, `namespace?` |
| `can_i` | `verb`, `resource` (`pods`, `pods/exec`), `namespace?` |
| `scale` ✎ | `kind`, `name`, `namespace`, `replicas`, `confirm?` |
| `restart` ✎ | `kind`, `name`, `namespace`, `confirm?` |
| `delete` ✎ | `kind`, `name`, `namespace?` (required if namespaced), `confirm_name?`, `uid?`, `confirm?` |
| `cordon` ✎ | `node`, `uncordon?`, `confirm?` |

✎ only with `--allow-write`.

`kind` accepts anything k9rs does: `pods`, `po`, `Deployment`, `svc`,
`apps/v1/deployments`, CRD short names. In `list_resources`, `get_events` and
`top_pods` an omitted namespace means **all namespaces**; elsewhere it means the
context's namespace.

## Resources

Read-only, addressed by URI. `<context>` is the server's own context,
percent-encoded (`/` is `%2F`); any other context is refused.

| URI | Content |
|---|---|
| `k8s://<context>/api-resources` | The resource types the cluster serves (JSON). |
| `k8s://<context>/<namespace>/<resource>` | Objects of one type, as `list_resources` shows them (JSON, first 100). `_` = all namespaces. |
| `k8s://<context>/<namespace>/<resource>/<name>` | One object (YAML), as `get_resource` returns it. `_` for cluster-scoped types. |

`<resource>` is anything `kind` accepts; `api-resources` lists the canonical
names (`pods`, `deployments.apps`). `resources/list` returns only the two entry
points, `api-resources` and `k8s://<context>/_/namespaces`; the last two rows
are offered as resource templates. Secret values are **always** redacted here,
even with `--allow-secrets`, and `--max-response-bytes` applies.

## Safety model

* **RBAC is the boundary.** The server acts as your kubeconfig user. To give an
  assistant less than you have, point `--kubeconfig` at a restricted service
  account.
* **Read-only by default.** Without `--allow-write` the mutating tools are not
  listed and cannot be called.
* **k9rs's `readOnly` wins over `--allow-write`.** The server reads the same
  `config.yaml`, `K9RS_READ_ONLY` and per-context
  `clusters/<cluster>/<context>/config.yaml` as the TUI, with the same
  precedence (the context's `readOnly`, true or false, else the global one).
  When that says read-only, the write tools are not offered and a warning goes
  to stderr; it is checked again on every write, so locking a context also
  stops a running server. A config file that cannot be read counts as
  read-only. There is no override flag, and `allowReadOnlyOverride` does not
  apply: to allow writes, change the configuration.
* **A k9s configuration that was never imported counts too.** While k9rs has
  no `import.lock` (the k9s import was never run, or was declined), `readOnly`
  of the k9s `config.yaml` and per-context files, found as the first-run import
  finds them, is read as a layer below k9rs's own: it applies where k9rs's
  files and `K9RS_READ_ONLY` say nothing. Nothing is written.
* **You approve every write**, if your client supports MCP
  [elicitation](https://modelcontextprotocol.io/specification/2025-06-18/client/elicitation)
  (form mode, declared at `initialize` or, from protocol 2026-07-28, with each
  request). After its other checks the server has the client ask you, naming the
  action, context, kind, namespace and name (and the replicas for `scale`).
  Only an accept goes ahead: decline, cancel, an error or no answer within
  5 minutes refuses the write and nothing changes. The model's `confirm` is
  ignored. The wait does not count against `--request-timeout`. From protocol
  2026-07-28 the question is an `input_required` result that the client answers
  by repeating the call, so the 5 minutes do not apply. This is only as strong
  as the client: one that answers by itself approves by itself.
* **`confirm: true`** is the fallback for clients without elicitation. It is a
  guard against accidents, not against a determined model: the model supplies
  the argument. Keep your client's per-tool approval on for the ✎ tools, or
  start the server with **`--require-elicitation`** to refuse writes from such
  clients. Over [HTTP](#http-transport), which keeps no session, only clients
  on protocol 2026-07-28 or later can be asked.
* **`confirm_name`** must repeat the object's name to delete a namespace, node,
  CRD, persistent volume, cluster role or cluster role binding. It is the same
  list the TUI asks a typed name for.
* **`uid`** on `delete` (the object's `metadata.uid`, as `get_resource` shows
  it) deletes only that object, not one recreated under the same name since.
  Without it the delete goes by name.
* **Audit:** each mutating call is written to stderr when requested and again
  with its outcome, and when the user's approval was asked and not given.
* **Secrets:** values are shown as `<redacted>`. Seeing them takes both
  `--allow-secrets` and `reveal_secrets: true`. This covers Secret objects only:
  credentials written into ConfigMaps, environment variables, logs, events or
  custom resources are returned as they are, and anyone who may create pods or
  exec can obtain Secrets by other means.
* **Untrusted content:** logs, events and annotations can contain text written
  to influence a model. Treat that as a reason to stay read-only on clusters you
  do not fully control. In every result and error, control characters (other
  than newline and tab), bidi controls and zero-width characters are written as
  visible `<U+XXXX>` text, so they cannot hide anything from a person reading
  the transcript. This also means such a value is not returned byte for byte.
