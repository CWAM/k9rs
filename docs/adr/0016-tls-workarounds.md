# ADR-0016: Opt-in TLS workarounds for API servers the standard client cannot reach

- Status: Accepted
- Date: 2027-01-02

## Context

k9rs talks to the API server through kube-rs and rustls. Three kinds of
clusters that `kubectl` (Go's TLS stack) reaches, k9rs cannot:

1. **X.509 v1 client certificates.** Some installers (older MicroK8s, hand-made
   CAs) issue client certificates without a version field or extensions.
   rustls refuses to load them (`webpki` accepts only v3), so building the
   client fails before anything is sent.
2. **Servers that refuse resumed TLS sessions.** Some API servers with client
   certificate auth (AKS reported) answer a resumed session with
   `401 Unauthorized`: the first connection works and later ones fail. rustls
   resumes by default; Go's client does not, unless asked.
3. **A server certificate that is the CA itself.** `tsh proxy kube` and some
   local proxies serve a self-signed certificate and write that same
   certificate into the kubeconfig as `certificate-authority-data`. webpki
   refuses it (`CaUsedAsEndEntity`, or `UnknownIssuer` for a pinned leaf
   without its issuer); Go accepts a root presented as the leaf.

[sofka](https://github.com/nklmilojevic/sofka) (MIT OR Apache-2.0) handles all
three (`src/legacy_tls.rs` and `src/server_tls.rs` at commit 91ad233): the
first two behind `--allow-v1-client-cert` and `--no-tls-resumption`, the third
automatically whenever the kubeconfig's CA has a subject alternative name.
k9rs takes the ideas; the code is its own.

Each workaround relaxes a check of the standard client, so it must not apply
where it is not needed, and the standard path must not change.

## Decision

1. **Three switches, all off by default, none ever turned on automatically**
   (`k9rs_kube::TlsOptions`, in `ConnectOptions.tls`):

   | Switch | Command line | Per context (`k9rs.tls` in `clusters/<cluster>/<context>/config.yaml`) |
   |---|---|---|
   | Present an X.509 v1 client certificate | `--allow-v1-client-cert` | `allow_v1_client_cert: true` |
   | Never resume a TLS session | `--no-tls-resumption` | `no_tls_resumption: true` |
   | Accept a server certificate that is exactly a configured CA | none | `trust_exact_server_cert: true` |

   A switch is on when the flag or the context's file turns it on. The
   per-context keys follow ADR-0005 (k9rs-only keys under `k9rs:`, snake_case
   as in `config.yaml`) and ADR-0011 (the one per-context file;
   `load_context_file` reads it whole, `load_context_config` reads through
   it). `k9rs-mcp` has the same flags and reads the same file.
2. **With every switch off, nothing changes:** the client is
   `Client::try_from(config)`, as before. Only the wording of one error
   changes: a v1 client certificate fails with a message naming the switch,
   and one from an exec plugin with "not supported".
3. **With a switch on, k9rs builds the client**: kube's own rustls config
   (`ConfigExt::rustls_client_config`), changed as the switches say, inside a
   copy of kube-client 5.3's client stack (`crates/k9rs-kube/src/tls/builder.rs`:
   connector, timeouts, http/socks5/https proxies, `tls-server-name`, base URI,
   retries, auth, extra headers, tracing, `valid_until`). The copy is
   Apache-2.0 (NOTICE); it is kept minimal and names the kube version it
   follows, to be compared at each kube upgrade.
4. **v1 client certificates** are accepted only from the kubeconfig's
   `client-certificate(-data)` and `client-key(-data)`, only when the leaf is
   v1 with no extensions and no unique IDs, every certificate of the chain
   parses, and the private key's public key is the certificate's. A
   certificate from an exec plugin that rustls refuses gets "not supported",
   with or without the switch: kube keeps the plugin's output to itself, and
   k9rs would have to run the plugin again to inspect it.
5. **No resumption** sets `rustls::ClientConfig.resumption` to
   `Resumption::disabled()`. While resumption is on, the first
   `401 Unauthorized` of a session adds one line naming the switch: in the
   status line, in the connect error, in the log, and in the MCP tool error.
6. **Exact CA match** (`ExactCaVerifier`) runs standard WebPKI verification
   first. It falls back only when that failed with `UnknownIssuer` or
   `CaUsedAsEndEntity` **and** the server's certificate is byte for byte one
   of the kubeconfig's CA certificates. The fallback still requires X.509 v3,
   the validity period, no name constraints, no unknown critical extension,
   key usage with `digitalSignature` and extended key usage with `serverAuth`
   when present, and the host name (`verify_server_name`); handshake
   signatures are checked by the standard verifier. It has no effect with
   `insecure-skip-tls-verify`, without a configured CA (the system's roots
   are used then), or for an in-cluster CA file that kube re-reads. A CA
   given as a file path is read once when the kubeconfig is loaded, like
   `-data`.
7. **Visible when on:** the client logs the switches at `info`; the status
   line names them once after connecting (`TLS workarounds: …`); `k9rs-mcp`
   prints them on stderr at start.
8. **Certificates are parsed with `x509-cert`** (RustCrypto): it adds
   `der`, `spki` and `flagset` to the build, where `x509-parser` would add
   `nom`, `asn1-rs`, `der-parser`, `oid-registry` and more.

## Consequences

- Clusters of the three kinds become reachable, one explicit switch each, and
  everyone else keeps the exact code path of before.
- A copy of kube's client stack must follow kube: a kube upgrade that changes
  `make_generic_builder` needs the same change in `builder.rs`. Only
  connections with a switch on use it, and the TLS tests (`tests/it/tls.rs`)
  cover its proxy, token and certificate paths.
- `valid_until` of a client whose certificate comes from an exec plugin is the
  certificate's `notAfter`, not the plugin's `expirationTimestamp`, which kube
  does not expose (`Config::exec_identity_pem` is crate-private). k9rs does not
  read `valid_until` today (credential reloads are driven by failures).
- `k9rs-kube` is licensed `(Unlicense OR MIT) AND Apache-2.0` and ships
  `NOTICE` and `LICENSE-APACHE`, as `k9rs-core` and `k9rs-resources` do.
- The exact-CA switch has no command-line flag: it concerns one server's
  certificate and belongs with that context, and a global flag would apply it
  to every context of a session.
- A wrong per-context key leaves the switch off, which is the safe side.

## Alternatives considered

- **Automatic, like sofka** (exact-CA whenever the CA has a SAN; or retry
  with other TLS settings after a failure): no configuration, but a check
  would be relaxed for every such kubeconfig without the user knowing, and a
  retry could send credentials over a connection the user did not choose.
  k9rs asks for one explicit switch per workaround and says when one is on.
- **Always use the custom client**: one path instead of two, but every user
  would depend on the copied builder staying in step with kube, for the
  benefit of a few clusters. The default path stays kube's own.
- **A `--trust-exact-server-cert` flag**: rejected, see Consequences; it can
  be added if a one-off use needs it.
- **native-tls / OpenSSL for these clusters**: accepts v1 certificates and
  CA-as-leaf, but adds a second TLS stack and a C dependency; out of scope,
  as are PKCS#12 and the Windows certificate store.
- **`x509-parser`**: the parser sofka uses; more dependencies for the same
  checks.
- **Reading the exec plugin's `expirationTimestamp` by running the plugin
  again**: runs a credential plugin an extra time (it may prompt) for a value
  k9rs does not use.
