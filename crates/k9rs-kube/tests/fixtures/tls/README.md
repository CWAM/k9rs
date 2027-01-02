# TLS test certificates

Test-only certificates and keys for the TLS workarounds of ADR-0016
(`src/tls.rs`, `src/tls/verifier.rs`, `tests/it/tls.rs`), whose ideas come
from sofka (<https://github.com/nklmilojevic/sofka> @ 91ad233, MIT OR
Apache-2.0, Copyright (c) 2026 Nikola Milojević). The certificates are k9rs's
own. The private keys are published on purpose and protect nothing.
Everything is ECDSA P-256 and valid until 2126, except `self-expired.pem`.

| File | What it is |
|---|---|
| `ca.pem`, `ca.key` | The test CA (v3, `CA:TRUE`) |
| `server.pem`, `server.key` | Server certificate for `localhost` and `127.0.0.1`, signed by the CA |
| `client-v3.pem`, `client-v3.key` | X.509 v3 client certificate, signed by the CA |
| `client-v1.pem`, `client-v1.key` | X.509 **v1** client certificate (no extensions), signed by the CA |
| `self.pem`, `self.key` | Self-signed CA for `localhost` that is also the server certificate, as `tsh proxy kube` serves |
| `self-twin.pem`, `self-twin.key` | Same subject as `self.pem`, another key |
| `self-expired.pem` | `self.pem` valid only in 2020 |
| `self-name-constraints.pem` | `self.pem` with critical name constraints |
| `self-client-auth.pem` | `self.pem` with extended key usage `clientAuth` only |
| `self-unknown-critical.pem` | `self.pem` with a critical private extension (`1.3.6.1.4.1.55555.1`) |
| `self-no-signature.pem` | `self.pem` whose key usage lacks `digitalSignature` |

The `self-*.pem` variants reuse `self.key`. The X.509 v1 certificate with
extensions that the tests also need cannot be made with `openssl`: the test
builds it from `client-v3.pem` (`tests/it/tls.rs`, `v1_with_extensions`).

## Regenerating

Needs OpenSSL 3.4 or newer (`-x509v1`, `-not_before`, `-not_after`); these
were made with OpenSSL 4.1.1 from Homebrew. macOS's `/usr/bin/openssl` is
LibreSSL and lacks those options. Run in this directory, which has the
extension sections in `openssl.cnf`:

```sh
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc -days 36500 \
  -config openssl.cnf -extensions ca -subj "/CN=k9rs test CA" -keyout ca.key -out ca.pem
openssl req -x509 -CA ca.pem -CAkey ca.key -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc -days 36500 \
  -config openssl.cnf -extensions server -subj "/CN=localhost" -keyout server.key -out server.pem
openssl req -x509 -CA ca.pem -CAkey ca.key -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc -days 36500 \
  -config openssl.cnf -extensions client -subj "/O=system:masters/CN=k9rs-v3-user" -keyout client-v3.key -out client-v3.pem
openssl req -x509 -x509v1 -CA ca.pem -CAkey ca.key -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc -days 36500 \
  -config openssl.cnf -subj "/O=system:masters/CN=k9rs-v1-user" -keyout client-v1.key -out client-v1.pem
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc -days 36500 \
  -config openssl.cnf -extensions self -subj "/CN=k9rs test proxy" -keyout self.key -out self.pem
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc -days 36500 \
  -config openssl.cnf -extensions self -subj "/CN=k9rs test proxy" -keyout self-twin.key -out self-twin.pem
openssl req -x509 -key self.key -not_before 20200101000000Z -not_after 20210101000000Z \
  -config openssl.cnf -extensions self -subj "/CN=k9rs test proxy" -out self-expired.pem
openssl req -x509 -key self.key -days 36500 \
  -config openssl.cnf -extensions self_name_constraints -subj "/CN=k9rs test proxy" -out self-name-constraints.pem
openssl req -x509 -key self.key -days 36500 \
  -config openssl.cnf -extensions self_client_auth -subj "/CN=k9rs test proxy" -out self-client-auth.pem
openssl req -x509 -key self.key -days 36500 \
  -config openssl.cnf -extensions self_unknown_critical -subj "/CN=k9rs test proxy" -out self-unknown-critical.pem
openssl req -x509 -key self.key -days 36500 \
  -config openssl.cnf -extensions self_no_signature -subj "/CN=k9rs test proxy" -out self-no-signature.pem
```

## Checking

`openssl x509 -in client-v1.pem -noout -text` must say `Version: 1 (0x0)` and
list no `X509v3 extensions`; every other certificate says `Version: 3 (0x2)`.
Some unit tests verify at 2028-01-01, so certificates made anew must be valid
then.
