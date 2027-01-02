//! The TLS workarounds of ADR-0016 against a local TLS 1.3 server that counts
//! resumed handshakes and records the client certificate it was shown.
//!
//! Idea from sofka (<https://github.com/nklmilojevic/sofka>, `src/legacy_tls.rs`
//! and `src/server_tls.rs` @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026
//! Nikola Milojević. The tests are k9rs's own.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use k9rs_kube::{ClusterSession, ConnectOptions, Kubeconfigs, TlsOptions};
use rustls::client::danger::HandshakeSignatureValid;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, SubjectPublicKeyInfoDer, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use rustls::{
    DigitallySignedStruct, DistinguishedName, HandshakeKind, ServerConfig, SignatureScheme,
};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use x509_cert::der::{Decode as _, Encode as _};

const V1: TlsOptions = TlsOptions {
    allow_v1_client_cert: true,
    no_tls_resumption: false,
    trust_exact_server_cert: false,
};
const NO_RESUME: TlsOptions = TlsOptions {
    allow_v1_client_cert: false,
    no_tls_resumption: true,
    trust_exact_server_cert: false,
};
const EXACT: TlsOptions = TlsOptions {
    allow_v1_client_cert: false,
    no_tls_resumption: false,
    trust_exact_server_cert: true,
};
const ALL: TlsOptions = TlsOptions {
    allow_v1_client_cert: true,
    no_tls_resumption: true,
    trust_exact_server_cert: true,
};

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tls")
        .join(name)
}

fn fixture(name: &str) -> String {
    std::fs::read_to_string(fixture_path(name)).unwrap()
}

fn b64(data: impl AsRef<[u8]>) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

fn der(name: &str) -> Vec<u8> {
    CertificateDer::from_pem_file(fixture_path(name))
        .unwrap()
        .to_vec()
}

#[expect(
    deprecated,
    reason = "ring is the provider kube's configs get in this workspace"
)]
fn provider() -> CryptoProvider {
    rustls::crypto::ring::default_provider()
}

// ---------------------------------------------------------------------------
// The server
// ---------------------------------------------------------------------------

/// How the server answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    Ok,
    Unauthorized,
    /// 401 on a resumed TLS session, as AKS does with client certificates.
    UnauthorizedWhenResumed,
}

/// One request the server answered.
#[derive(Debug, Clone)]
struct Seen {
    resumed: bool,
    client_cert: Option<Vec<u8>>,
    authorization: Option<String>,
    path: String,
}

struct Server {
    addr: SocketAddr,
    seen: Arc<Mutex<Vec<Seen>>>,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    /// Whether each handshake that got as far as a request was resumed.
    fn resumed(&self) -> Vec<bool> {
        self.seen().iter().map(|s| s.resumed).collect()
    }
}

/// Accepts any client certificate, or none, but checks that the client
/// holds its key, reading the key straight from the certificate so that an
/// X.509 v1 one works too.
#[derive(Debug)]
struct AnyClientCert(Arc<CryptoProvider>);

impl ClientCertVerifier for AnyClientCert {
    fn client_auth_mandatory(&self) -> bool {
        false
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.3 only".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let spki = x509_cert::Certificate::from_der(cert)
            .and_then(|c| c.tbs_certificate().subject_public_key_info().to_der())
            .map_err(|e| rustls::Error::General(e.to_string()))?;
        rustls::crypto::verify_tls13_signature_with_raw_key(
            message,
            &SubjectPublicKeyInfoDer::from(spki),
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// A TLS 1.3 server presenting the fixture `cert` with the key `key`. It
/// answers `/version`, `/api` and `/apis`, one request per connection, so
/// every request is a new handshake.
async fn serve(cert: &str, key: &str, answer: Answer) -> Server {
    let provider = Arc::new(provider());
    let chain = CertificateDer::pem_file_iter(fixture_path(cert))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let key = provider
        .key_provider
        .load_private_key(PrivateKeyDer::from_pem_file(fixture_path(key)).unwrap())
        .unwrap();
    // Not `with_single_cert`, which refuses certificates webpki cannot parse,
    // such as one with an unknown critical extension.
    let served = SingleCertAndKey::from(CertifiedKey::new(chain, key));
    let config = ServerConfig::builder_with_provider(Arc::clone(&provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_client_cert_verifier(Arc::new(AnyClientCert(provider)))
        .with_cert_resolver(Arc::new(served));
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let task = tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let (acceptor, log) = (acceptor.clone(), Arc::clone(&log));
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let conn = tls.get_ref().1;
                let resumed = conn.handshake_kind() == Some(HandshakeKind::Resumed);
                let client_cert = conn
                    .peer_certificates()
                    .and_then(<[_]>::first)
                    .map(|c| c.to_vec());
                let Some(head) = read_head(&mut tls).await else {
                    return;
                };
                let path = head.split(' ').nth(1).unwrap_or_default().to_owned();
                let authorization = header(&head, "authorization");
                log.lock().unwrap().push(Seen {
                    resumed,
                    client_cert,
                    authorization,
                    path: path.clone(),
                });
                let unauthorized = answer == Answer::Unauthorized
                    || (answer == Answer::UnauthorizedWhenResumed && resumed);
                let (status, body) = if unauthorized {
                    (
                        "401 Unauthorized",
                        r#"{"kind":"Status","apiVersion":"v1","metadata":{},"status":"Failure","message":"Unauthorized","reason":"Unauthorized","code":401}"#,
                    )
                } else {
                    ("200 OK", body_of(&path))
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = tls.write_all(response.as_bytes()).await;
                let _ = tls.shutdown().await;
            });
        }
    });
    Server { addr, seen, task }
}

fn body_of(path: &str) -> &'static str {
    match path {
        "/version" => {
            r#"{"major":"1","minor":"33","gitVersion":"v1.33.0","gitCommit":"x","gitTreeState":"clean","buildDate":"2026-01-01T00:00:00Z","goVersion":"go1.24","compiler":"gc","platform":"linux/amd64"}"#
        }
        "/api" => r#"{"kind":"APIVersions","versions":["v1"],"serverAddressByClientCIDRs":[]}"#,
        "/apis" => r#"{"kind":"APIGroupList","apiVersion":"v1","groups":[]}"#,
        _ => r#"{"kind":"Status","apiVersion":"v1","status":"Failure","code":404}"#,
    }
}

/// The request line and headers, up to the blank line.
async fn read_head(io: &mut (impl AsyncRead + Unpin)) -> Option<String> {
    let mut head = Vec::new();
    let mut buf = [0u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = io.read(&mut buf).await.ok().filter(|&n| n > 0)?;
        head.extend_from_slice(&buf[..n]);
        if head.len() > 64 * 1024 {
            return None;
        }
    }
    String::from_utf8(head).ok()
}

fn header(head: &str, name: &str) -> Option<String> {
    head.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name)
            .then(|| value.trim().to_owned())
    })
}

// ---------------------------------------------------------------------------
// The client
// ---------------------------------------------------------------------------

/// A kubeconfig in `dir` for `addr`, with the YAML lines `cluster` and
/// `user` (keys of the cluster and of the user).
fn kubeconfig(dir: &Path, addr: SocketAddr, cluster: &[String], user: &[String]) -> Kubeconfigs {
    use std::fmt::Write as _;
    let mut yaml = format!(
        "apiVersion: v1\nkind: Config\ncurrent-context: c\n\
         clusters:\n- name: c\n  cluster:\n    server: https://{addr}\n"
    );
    for line in cluster {
        writeln!(yaml, "    {line}").unwrap();
    }
    yaml.push_str("users:\n- name: u\n");
    if user.is_empty() {
        yaml.push_str("  user: {}\n");
    } else {
        yaml.push_str("  user:\n");
        for line in user {
            writeln!(yaml, "    {line}").unwrap();
        }
    }
    yaml.push_str("contexts:\n- name: c\n  context:\n    cluster: c\n    user: u\n");
    let path = dir.join("config");
    std::fs::write(&path, yaml).unwrap();
    Kubeconfigs::load(&[&path]).unwrap()
}

fn ca(name: &str) -> Vec<String> {
    vec![format!(
        "certificate-authority-data: {}",
        b64(fixture(name))
    )]
}

fn identity(cert_pem: &str, key: &str) -> Vec<String> {
    vec![
        format!("client-certificate-data: {}", b64(cert_pem)),
        format!("client-key-data: {}", b64(fixture(key))),
    ]
}

fn options(tls: TlsOptions) -> ConnectOptions {
    ConnectOptions {
        timeout: Duration::from_secs(5),
        tls,
        ..ConnectOptions::default()
    }
}

async fn connect(kc: &Kubeconfigs, tls: TlsOptions) -> k9rs_kube::Result<ClusterSession> {
    ClusterSession::connect_with(kc, None, &options(tls)).await
}

/// Connect to `server` with the cluster lines `cluster`, the user lines
/// `user` and `tls`.
async fn connect_to(
    server: &Server,
    cluster: &[String],
    user: &[String],
    tls: TlsOptions,
) -> k9rs_kube::Result<ClusterSession> {
    let dir = tempfile::tempdir().unwrap();
    let kc = kubeconfig(dir.path(), server.addr, cluster, user);
    connect(&kc, tls).await
}

fn error(result: k9rs_kube::Result<ClusterSession>) -> String {
    match result {
        Ok(_) => panic!("connected"),
        Err(e) => format!("{e} / {e:?}"),
    }
}

/// `client-v3.pem` without its version field: an "X.509 v1" certificate
/// with extensions, which no tool makes. Its signature no longer matches,
/// but it must be refused before that could matter.
fn v1_with_extensions() -> String {
    let cert = der("client-v3.pem");
    let (body, _) = tlv(&cert);
    let (tbs, signature) = tlv(body);
    assert_eq!(
        tbs[..5],
        [0xa0, 0x03, 0x02, 0x01, 0x02],
        "v3's version field"
    );
    let tbs = encode(0x30, &tbs[5..]);
    let cert = encode(0x30, &[tbs.as_slice(), signature].concat());
    let text = b64(cert);
    let lines: Vec<&str> = text
        .as_bytes()
        .chunks(64)
        .map(|c| std::str::from_utf8(c).unwrap())
        .collect();
    format!(
        "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
        lines.join("\n")
    )
}

/// The content of the DER element at the start of `der`, and what follows it.
fn tlv(der: &[u8]) -> (&[u8], &[u8]) {
    let (len, start) = match der[1] {
        n if n < 0x80 => (usize::from(n), 2),
        0x81 => (usize::from(der[2]), 3),
        0x82 => (usize::from(u16::from_be_bytes([der[2], der[3]])), 4),
        n => panic!("unexpected DER length {n:#x}"),
    };
    (&der[start..start + len], &der[start + len..])
}

fn encode(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    match u8::try_from(content.len()) {
        Ok(n) if n < 0x80 => out.push(n),
        Ok(n) => out.extend([0x81, n]),
        Err(_) => {
            out.push(0x82);
            out.extend(u16::try_from(content.len()).unwrap().to_be_bytes());
        }
    }
    out.extend_from_slice(content);
    out
}

// ---------------------------------------------------------------------------
// Defaults
// ---------------------------------------------------------------------------

#[tokio::test]
async fn by_default_sessions_are_resumed_and_certificates_verified_as_always() {
    let server = serve("server.pem", "server.key", Answer::Ok).await;
    let session = connect_to(
        &server,
        &ca("ca.pem"),
        &identity(&fixture("client-v3.pem"), "client-v3.key"),
        TlsOptions::default(),
    )
    .await
    .unwrap();
    session.client().apiserver_version().await.unwrap();
    assert_eq!(
        server.resumed(),
        [false, true],
        "the second handshake resumes"
    );
    assert_eq!(server.seen()[0].path, "/version");
    assert_eq!(
        server.seen()[0].client_cert.as_deref(),
        Some(der("client-v3.pem").as_slice())
    );
    assert_eq!(session.tls(), TlsOptions::default());
}

#[tokio::test]
async fn by_default_a_v1_client_certificate_is_refused_naming_the_switch() {
    let server = serve("server.pem", "server.key", Answer::Ok).await;
    let err = error(
        connect_to(
            &server,
            &ca("ca.pem"),
            &identity(&fixture("client-v1.pem"), "client-v1.key"),
            TlsOptions::default(),
        )
        .await,
    );
    assert!(err.contains("X.509 v1"), "{err}");
    assert!(err.contains("--allow-v1-client-cert"), "{err}");
    assert!(server.seen().is_empty(), "nothing was sent");
}

#[tokio::test]
async fn by_default_a_server_certificate_that_is_the_ca_is_refused() {
    let server = serve("self.pem", "self.key", Answer::Ok).await;
    let err = error(connect_to(&server, &ca("self.pem"), &[], TlsOptions::default()).await);
    assert!(err.contains("CaUsedAsEndEntity"), "{err}");
    assert!(server.seen().is_empty());
}

#[tokio::test]
async fn a_401_with_resumption_on_carries_the_hint() {
    let server = serve("server.pem", "server.key", Answer::Unauthorized).await;
    let user = ["token: wrong".to_owned()];
    let Err(err) = connect_to(&server, &ca("ca.pem"), &user, TlsOptions::default()).await else {
        panic!("connected");
    };
    let hint = TlsOptions::default().unauthorized_hint(&err).unwrap();
    assert!(hint.contains("--no-tls-resumption"), "{hint}");
    let Err(err) = connect_to(&server, &ca("ca.pem"), &user, NO_RESUME).await else {
        panic!("connected");
    };
    assert_eq!(NO_RESUME.unauthorized_hint(&err), None, "already off");
}

// ---------------------------------------------------------------------------
// X.509 v1 client certificates
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_allowed_v1_client_certificate_is_presented_with_its_key() {
    let server = serve("server.pem", "server.key", Answer::Ok).await;
    let session = connect_to(
        &server,
        &ca("ca.pem"),
        &identity(&fixture("client-v1.pem"), "client-v1.key"),
        V1,
    )
    .await
    .unwrap();
    // The server checked the handshake signature against this certificate.
    assert_eq!(
        server.seen()[0].client_cert.as_deref(),
        Some(der("client-v1.pem").as_slice())
    );
    assert_eq!(session.tls(), V1);
}

#[tokio::test]
async fn an_allowed_v1_client_certificate_can_come_from_files() {
    let server = serve("server.pem", "server.key", Answer::Ok).await;
    let user = [
        format!(
            "client-certificate: {}",
            fixture_path("client-v1.pem").display()
        ),
        format!("client-key: {}", fixture_path("client-v1.key").display()),
    ];
    connect_to(&server, &ca("ca.pem"), &user, V1).await.unwrap();
    assert_eq!(
        server.seen()[0].client_cert.as_deref(),
        Some(der("client-v1.pem").as_slice())
    );
}

#[tokio::test]
async fn a_v1_client_certificate_with_another_key_is_refused() {
    let server = serve("server.pem", "server.key", Answer::Ok).await;
    let err = error(
        connect_to(
            &server,
            &ca("ca.pem"),
            &identity(&fixture("client-v1.pem"), "client-v3.key"),
            V1,
        )
        .await,
    );
    assert!(err.contains("does not match its private key"), "{err}");
    assert!(server.seen().is_empty());
}

#[tokio::test]
async fn a_v1_client_certificate_with_extensions_is_refused() {
    let server = serve("server.pem", "server.key", Answer::Ok).await;
    let user = identity(&v1_with_extensions(), "client-v3.key");
    for tls in [TlsOptions::default(), V1] {
        let err = error(connect_to(&server, &ca("ca.pem"), &user, tls).await);
        assert!(err.contains("X.509 v1"), "{err}");
    }
    let err = error(connect_to(&server, &ca("ca.pem"), &user, V1).await);
    assert!(err.contains("has extensions"), "{err}");
    assert!(server.seen().is_empty());
}

#[tokio::test]
async fn the_v1_switch_changes_nothing_for_a_v3_certificate() {
    let server = serve("server.pem", "server.key", Answer::Ok).await;
    connect_to(
        &server,
        &ca("ca.pem"),
        &identity(&fixture("client-v3.pem"), "client-v3.key"),
        V1,
    )
    .await
    .unwrap();
    assert_eq!(
        server.seen()[0].client_cert.as_deref(),
        Some(der("client-v3.pem").as_slice())
    );
}

/// A kubeconfig user whose exec plugin returns the fixtures `cert` and `key`.
#[cfg(unix)]
fn exec_user(dir: &Path, cert: &str, key: &str) -> Vec<String> {
    use std::os::unix::fs::PermissionsExt as _;
    let credential = dir.join("credential.json");
    let out = serde_json::json!({
        "apiVersion": "client.authentication.k8s.io/v1",
        "kind": "ExecCredential",
        "status": {"clientCertificateData": fixture(cert), "clientKeyData": fixture(key)},
    });
    std::fs::write(&credential, out.to_string()).unwrap();
    let plugin = dir.join("plugin.sh");
    std::fs::write(
        &plugin,
        format!("#!/bin/sh\ncat '{}'\n", credential.display()),
    )
    .unwrap();
    std::fs::set_permissions(&plugin, std::fs::Permissions::from_mode(0o755)).unwrap();
    vec![
        "exec:".to_owned(),
        "  apiVersion: client.authentication.k8s.io/v1".to_owned(),
        format!("  command: {}", plugin.display()),
        "  interactiveMode: Never".to_owned(),
    ]
}

#[cfg(unix)]
#[tokio::test]
async fn a_v1_client_certificate_from_an_exec_plugin_is_not_supported() {
    let server = serve("server.pem", "server.key", Answer::Ok).await;
    let dir = tempfile::tempdir().unwrap();
    let user = exec_user(dir.path(), "client-v1.pem", "client-v1.key");
    for tls in [TlsOptions::default(), V1, ALL] {
        let err = error(connect_to(&server, &ca("ca.pem"), &user, tls).await);
        assert!(err.contains("exec credential plugin"), "{tls:?}: {err}");
        assert!(err.contains("not supported"), "{tls:?}: {err}");
    }
    assert!(server.seen().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn a_v3_client_certificate_from_an_exec_plugin_works_with_the_switches() {
    let server = serve("server.pem", "server.key", Answer::Ok).await;
    let dir = tempfile::tempdir().unwrap();
    let user = exec_user(dir.path(), "client-v3.pem", "client-v3.key");
    connect_to(&server, &ca("ca.pem"), &user, ALL)
        .await
        .unwrap();
    assert_eq!(
        server.seen()[0].client_cert.as_deref(),
        Some(der("client-v3.pem").as_slice())
    );
}

// ---------------------------------------------------------------------------
// TLS session resumption
// ---------------------------------------------------------------------------

#[tokio::test]
async fn without_resumption_every_handshake_is_full() {
    let server = serve("server.pem", "server.key", Answer::Ok).await;
    let session = connect_to(
        &server,
        &ca("ca.pem"),
        &identity(&fixture("client-v3.pem"), "client-v3.key"),
        NO_RESUME,
    )
    .await
    .unwrap();
    for _ in 0..3 {
        session.client().apiserver_version().await.unwrap();
    }
    assert_eq!(server.resumed(), [false; 4]);
    assert_eq!(session.tls(), NO_RESUME);
}

#[tokio::test]
async fn a_server_refusing_resumed_sessions_works_only_without_resumption() {
    let server = serve("server.pem", "server.key", Answer::UnauthorizedWhenResumed).await;
    let user = identity(&fixture("client-v3.pem"), "client-v3.key");
    let session = connect_to(&server, &ca("ca.pem"), &user, TlsOptions::default())
        .await
        .unwrap();
    let hint = session.unauthorized_hint().unwrap();
    assert_eq!(*hint.borrow(), None);
    let err = session.client().apiserver_version().await.unwrap_err();
    assert!(
        matches!(&err, kube::Error::Api(s) if s.code == 401),
        "{err}"
    );
    let said = (*hint.borrow()).unwrap();
    assert!(said.contains("--no-tls-resumption"), "{said}");
    let session = connect_to(&server, &ca("ca.pem"), &user, NO_RESUME)
        .await
        .unwrap();
    session.client().apiserver_version().await.unwrap();
    assert_eq!(*session.unauthorized_hint().unwrap().borrow(), None);
}

// ---------------------------------------------------------------------------
// A server certificate that is exactly the CA
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_server_certificate_that_is_exactly_the_ca_is_accepted_when_allowed() {
    let server = serve("self.pem", "self.key", Answer::Ok).await;
    let session = connect_to(&server, &ca("self.pem"), &[], EXACT)
        .await
        .unwrap();
    assert_eq!(session.server_version().unwrap().git_version, "v1.33.0");
    assert_eq!(session.tls(), EXACT);
    // With every switch on, the others still apply.
    let session = connect_to(
        &server,
        &ca("self.pem"),
        &identity(&fixture("client-v1.pem"), "client-v1.key"),
        ALL,
    )
    .await
    .unwrap();
    session.client().apiserver_version().await.unwrap();
    assert_eq!(server.resumed(), [false, false, false]);
}

#[tokio::test]
async fn the_ca_may_come_from_a_file() {
    // kube reads it once, when the kubeconfig is loaded.
    let server = serve("self.pem", "self.key", Answer::Ok).await;
    let cluster = [format!(
        "certificate-authority: {}",
        fixture_path("self.pem").display()
    )];
    connect_to(&server, &cluster, &[], EXACT).await.unwrap();
    let err = error(connect_to(&server, &cluster, &[], TlsOptions::default()).await);
    assert!(err.contains("CaUsedAsEndEntity"), "{err}");
}

#[tokio::test]
async fn another_certificate_with_the_same_subject_is_refused() {
    let server = serve("self-twin.pem", "self-twin.key", Answer::Ok).await;
    let err = error(connect_to(&server, &ca("self.pem"), &[], EXACT).await);
    // Standard verification's own error stands.
    assert!(err.contains("CaUsedAsEndEntity"), "{err}");
    assert!(server.seen().is_empty());
}

#[tokio::test]
async fn an_expired_exact_ca_is_refused() {
    let server = serve("self-expired.pem", "self.key", Answer::Ok).await;
    let err = error(connect_to(&server, &ca("self-expired.pem"), &[], EXACT).await);
    assert!(err.contains("Expired"), "{err}");
    assert!(server.seen().is_empty());
}

#[tokio::test]
async fn an_exact_ca_for_another_name_is_refused() {
    let server = serve("self.pem", "self.key", Answer::Ok).await;
    let mut cluster = ca("self.pem");
    cluster.push("tls-server-name: wrong.example".to_owned());
    let err = error(connect_to(&server, &cluster, &[], EXACT).await);
    assert!(err.contains("NotValidForName"), "{err}");
    // The name it is for is used as kube uses it.
    let mut cluster = ca("self.pem");
    cluster.push("tls-server-name: localhost".to_owned());
    connect_to(&server, &cluster, &[], EXACT).await.unwrap();
    assert_eq!(server.seen().len(), 1);
}

#[tokio::test]
async fn an_exact_ca_the_fallback_cannot_check_fully_is_refused() {
    for (cert, why) in [
        ("self-name-constraints.pem", "CriticalExtension"),
        ("self-unknown-critical.pem", "CriticalExtension"),
        ("self-client-auth.pem", "InvalidPurpose"),
        ("self-no-signature.pem", "InvalidPurpose"),
    ] {
        let server = serve(cert, "self.key", Answer::Ok).await;
        let err = error(connect_to(&server, &ca(cert), &[], EXACT).await);
        assert!(err.contains(why), "{cert}: {err}");
        assert!(server.seen().is_empty(), "{cert}");
    }
}

#[tokio::test]
async fn the_exact_ca_switch_changes_nothing_with_insecure_skip_tls_verify() {
    // Verification is off either way: the switch neither adds nor removes any.
    let server = serve("self-twin.pem", "self-twin.key", Answer::Ok).await;
    let mut cluster = ca("self.pem");
    cluster.push("insecure-skip-tls-verify: true".to_owned());
    connect_to(&server, &cluster, &[], TlsOptions::default())
        .await
        .unwrap();
    connect_to(&server, &cluster, &[], EXACT).await.unwrap();
    assert_eq!(server.seen().len(), 2);
}

#[tokio::test]
async fn the_exact_ca_switch_changes_nothing_for_a_ca_signed_server() {
    let server = serve("server.pem", "server.key", Answer::Ok).await;
    connect_to(&server, &ca("ca.pem"), &[], EXACT)
        .await
        .unwrap();
    // A CA that did not sign it is still refused.
    let err = error(connect_to(&server, &ca("self.pem"), &[], EXACT).await);
    assert!(err.contains("UnknownIssuer"), "{err}");
}

// ---------------------------------------------------------------------------
// What the client built here keeps of kube's
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_bearer_token_is_sent() {
    let server = serve("server.pem", "server.key", Answer::Ok).await;
    let user = ["token: secret-token".to_owned()];
    connect_to(&server, &ca("ca.pem"), &user, NO_RESUME)
        .await
        .unwrap();
    assert_eq!(
        server.seen()[0].authorization.as_deref(),
        Some("Bearer secret-token")
    );
    assert_eq!(server.seen()[0].client_cert, None);
}

/// An HTTP CONNECT proxy that records the request heads it gets.
async fn connect_proxy() -> (SocketAddr, Arc<Mutex<Vec<String>>>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let heads = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&heads);
    let task = tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let log = Arc::clone(&log);
            tokio::spawn(async move {
                let Some(head) = read_head(&mut client).await else {
                    return;
                };
                log.lock().unwrap().push(head.clone());
                let target = head.split(' ').nth(1).unwrap_or_default().to_owned();
                let Ok(mut upstream) = TcpStream::connect(target).await else {
                    return;
                };
                let ok = b"HTTP/1.1 200 Connection established\r\n\r\n";
                if client.write_all(ok).await.is_ok() {
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
                }
            });
        }
    });
    (addr, heads, task)
}

#[tokio::test]
async fn an_http_proxy_is_used_with_its_credentials() {
    let server = serve("server.pem", "server.key", Answer::Ok).await;
    let (proxy, heads, task) = connect_proxy().await;
    let dir = tempfile::tempdir().unwrap();
    let kc = kubeconfig(dir.path(), server.addr, &ca("ca.pem"), &[]);
    let opts = ConnectOptions {
        proxy_url: Some(format!("http://user:p%40ss@{proxy}").parse().unwrap()),
        ..options(NO_RESUME)
    };
    ClusterSession::connect_with(&kc, None, &opts)
        .await
        .unwrap();
    let heads = heads.lock().unwrap().clone();
    task.abort();
    assert_eq!(heads.len(), 1, "{heads:?}");
    assert!(
        heads[0].starts_with(&format!("CONNECT {} ", server.addr)),
        "{}",
        heads[0]
    );
    assert_eq!(
        header(&heads[0], "proxy-authorization").as_deref(),
        Some(format!("Basic {}", b64("user:p@ss")).as_str())
    );
    assert_eq!(server.seen().len(), 1);
}

#[tokio::test]
async fn an_unsupported_proxy_is_an_error_as_in_kube() {
    let server = serve("server.pem", "server.key", Answer::Ok).await;
    let dir = tempfile::tempdir().unwrap();
    let kc = kubeconfig(dir.path(), server.addr, &ca("ca.pem"), &[]);
    let opts = ConnectOptions {
        proxy_url: Some("ftp://127.0.0.1:1".parse().unwrap()),
        ..options(NO_RESUME)
    };
    let err = error(ClusterSession::connect_with(&kc, None, &opts).await);
    assert!(err.contains("ProxyProtocolUnsupported"), "{err}");
}
