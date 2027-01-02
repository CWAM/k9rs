//! Opt-in TLS workarounds for API servers that the standard client cannot
//! reach (ADR-0016). Each one is off by default, and with all of them off a
//! client is built exactly as before: `Client::try_from(config)`.
//!
//! | Switch | For |
//! |---|---|
//! | [`TlsOptions::allow_v1_client_cert`] | kubeconfigs whose client certificate is X.509 v1 (`MicroK8s`, older installers) |
//! | [`TlsOptions::no_tls_resumption`] | API servers that answer a resumed TLS session with 401 (AKS with client certificates) |
//! | [`TlsOptions::trust_exact_server_cert`] | servers whose certificate is the kubeconfig's CA itself (`tsh proxy kube`) |
//!
//! With a switch on, the client is built here: kube's own rustls config
//! (`ConfigExt::rustls_client_config`), changed as the switches say, inside
//! a copy of kube's client stack ([`builder`]).
//!
//! Idea from sofka (<https://github.com/nklmilojevic/sofka>, `src/legacy_tls.rs`
//! @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević. The
//! code is k9rs's own.

mod builder;
mod verifier;

use std::sync::Arc;

use base64::Engine as _;
use kube::Client;
use kube::client::ConfigExt as _;
use kube::config::AuthInfo;
use rustls::ClientConfig;
use rustls::client::Resumption;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use secrecy::ExposeSecret;
use x509_cert::der::{Decode as _, Encode as _};
use x509_cert::{Certificate, Version};

use crate::error::{Error, Result};

/// The hint a `401 Unauthorized` gets while TLS session resumption is on.
pub const RESUMPTION_HINT: &str = "hint: if these credentials work elsewhere, the API server \
    may refuse resumed TLS sessions (AKS with client certificates does): try \
    --no-tls-resumption, or `k9rs: {tls: {no_tls_resumption: true}}` in the context's \
    config.yaml";

/// The error for an X.509 v1 client certificate while that switch is off.
const V1_REFUSED: &str = "the client certificate of this context is X.509 v1, which is \
    refused by default; --allow-v1-client-cert, or `k9rs: {tls: {allow_v1_client_cert: \
    true}}` in the context's config.yaml, accepts it";

/// The error for a certificate an exec credential plugin returned that rustls
/// refuses, whether or not the v1 switch is on.
const V1_FROM_EXEC: &str = "the exec credential plugin returned a client certificate that \
    rustls refuses (X.509 v1?); that is not supported: v1 certificates are accepted, with \
    --allow-v1-client-cert, only from client-certificate(-data) and client-key(-data) in \
    the kubeconfig";

/// The TLS workarounds of one connection. Every switch is off by default;
/// none is ever switched on automatically.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TlsOptions {
    /// Present an X.509 v1 client certificate from the kubeconfig
    /// (`client-certificate(-data)` and `client-key(-data)`), which rustls
    /// refuses to load. Only a v1 certificate without extensions or unique IDs
    /// whose public key is that of the private key is accepted; one from an
    /// exec credential plugin never is.
    pub allow_v1_client_cert: bool,
    /// Make every TLS handshake a full one: no session is resumed.
    pub no_tls_resumption: bool,
    /// When standard verification fails only because the server's
    /// certificate is its own issuer's business (`UnknownIssuer`) or a CA
    /// (`CaUsedAsEndEntity`), accept it if it is byte for byte a certificate
    /// of the kubeconfig's `certificate-authority(-data)` and passes the
    /// checks of [`verifier`]. No effect with `insecure-skip-tls-verify`.
    pub trust_exact_server_cert: bool,
}

impl TlsOptions {
    /// Is every switch off?
    pub fn is_default(self) -> bool {
        self == Self::default()
    }

    /// The switches on in `self` or in `other`.
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        Self {
            allow_v1_client_cert: self.allow_v1_client_cert || other.allow_v1_client_cert,
            no_tls_resumption: self.no_tls_resumption || other.no_tls_resumption,
            trust_exact_server_cert: self.trust_exact_server_cert || other.trust_exact_server_cert,
        }
    }

    /// What the switches that are on do, in a few words each.
    pub fn active(self) -> Vec<&'static str> {
        [
            (
                self.allow_v1_client_cert,
                "X.509 v1 client certificate allowed",
            ),
            (self.no_tls_resumption, "no TLS session resumption"),
            (
                self.trust_exact_server_cert,
                "server certificate may be the exact CA",
            ),
        ]
        .into_iter()
        .filter_map(|(on, what)| on.then_some(what))
        .collect()
    }

    /// One line saying which switches are on; `None` when none is.
    pub fn summary(self) -> Option<String> {
        let active = self.active();
        (!active.is_empty()).then(|| format!("TLS workarounds: {}", active.join(", ")))
    }

    /// [`RESUMPTION_HINT`], when `error` is a `401 Unauthorized` and TLS
    /// sessions may be resumed.
    pub fn unauthorized_hint(self, error: &Error) -> Option<&'static str> {
        let unauthorized = matches!(
            error,
            Error::Connect(kube::Error::Api(status)) if status.code == 401
        );
        (unauthorized && !self.no_tls_resumption).then_some(RESUMPTION_HINT)
    }
}

/// The client of `config`. With every switch of `tls` off, this is
/// `Client::try_from(config)`, unchanged; only its error for a client
/// certificate rustls refuses is worded to say what to do.
pub(crate) fn client(config: kube::Config, tls: TlsOptions) -> Result<Client> {
    if tls.is_default() {
        let cert = StaticCert::of(&config.auth_info);
        let exec = exec_may_supply_identity(&config.auth_info);
        return Client::try_from(config).map_err(|e| match e {
            e if !is_refused_client_cert(&e) => Error::Connect(e),
            // kube prefers the plugin's certificate; without a static one,
            // the refused one is the plugin's.
            _ if cert.is_v1() => Error::Tls(V1_REFUSED.into()),
            _ if exec && !cert.is_present() => Error::Tls(V1_FROM_EXEC.into()),
            e => Error::Connect(e),
        });
    }
    tracing::info!(switches = %tls.active().join(", "), "TLS workarounds on");
    custom(&config, tls)
}

/// The client with the switches of `tls` applied.
fn custom(config: &kube::Config, tls: TlsOptions) -> Result<Client> {
    // kube's builder asks for this first too. With an exec plugin, it runs
    // the plugin, and whether it gave a token says where the identity is from.
    let auth = config.auth_layer()?;
    let from_exec = exec_may_supply_identity(&config.auth_info) && auth.is_none();
    let mut rustls_config = match config.rustls_client_config() {
        Ok(c) => c,
        Err(e) if !is_refused_client_cert(&e) => return Err(e.into()),
        Err(_) if from_exec => return Err(Error::Tls(V1_FROM_EXEC.into())),
        Err(e) => {
            let cert = StaticCert::of(&config.auth_info);
            if !cert.is_v1() {
                return Err(e.into());
            }
            if !tls.allow_v1_client_cert {
                return Err(Error::Tls(V1_REFUSED.into()));
            }
            v1_config(config, &cert)?
        }
    };
    if tls.trust_exact_server_cert {
        verifier::install(&mut rustls_config, config)?;
    }
    if tls.no_tls_resumption {
        rustls_config.resumption = Resumption::disabled();
    }
    // kube sets it from the plugin's `expirationTimestamp`, which it keeps to
    // itself (`Config::exec_identity_pem` is crate-private): the certificate's
    // own end is the nearest public stand-in.
    let valid_until = if from_exec {
        not_after(&rustls_config)
    } else {
        None
    };
    builder::client(config, rustls_config, auth, valid_until).map_err(Error::Connect)
}

/// Is `e` kube's builder failing to load the client certificate, as it does
/// for an X.509 v1 one (rustls refuses to parse it)?
fn is_refused_client_cert(e: &kube::Error) -> bool {
    matches!(
        e,
        kube::Error::RustlsTls(kube::client::RustlsTlsError::InvalidPrivateKey(
            rustls::Error::InvalidCertificate(_)
        ))
    )
}

/// Would kube take the TLS identity from the exec plugin? It asks the plugin
/// only when nothing before it in `Auth::try_from` applies.
fn exec_may_supply_identity(auth: &AuthInfo) -> bool {
    auth.exec.is_some()
        && auth.auth_provider.is_none()
        && !(auth.username.is_some() && auth.password.is_some())
        && auth.token.is_none()
        && auth.token_file.is_none()
}

/// Where the kubeconfig's client certificate is: kube reads
/// `client-certificate-data` first, then the file `client-certificate`.
struct StaticCert {
    data: Option<String>,
    file: Option<String>,
}

impl StaticCert {
    fn of(auth: &AuthInfo) -> Self {
        Self {
            data: auth.client_certificate_data.clone(),
            file: auth.client_certificate.clone(),
        }
    }

    /// The certificates, leaf first; `None` when the kubeconfig has none.
    fn chain(&self) -> Result<Option<Vec<CertificateDer<'static>>>> {
        let Some(pem) = load(
            self.data.as_deref(),
            self.file.as_deref(),
            "client certificate",
        )?
        else {
            return Ok(None);
        };
        let chain = CertificateDer::pem_slice_iter(&pem)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| Error::Tls(format!("cannot read the client certificate: {e}")))?;
        if chain.is_empty() {
            return Err(Error::Tls(
                "the client certificate PEM holds no certificate".into(),
            ));
        }
        Ok(Some(chain))
    }

    /// Does the kubeconfig name a client certificate?
    fn is_present(&self) -> bool {
        self.data.is_some() || self.file.is_some()
    }

    /// Is the leaf an X.509 v1 certificate?
    fn is_v1(&self) -> bool {
        let Ok(Some(chain)) = self.chain() else {
            return false;
        };
        Certificate::from_der(&chain[0]).is_ok_and(|c| c.tbs_certificate().version() == Version::V1)
    }
}

/// `data` (base64) or else the file `file`, as kube reads kubeconfig data.
fn load(data: Option<&str>, file: Option<&str>, what: &str) -> Result<Option<Vec<u8>>> {
    match (data, file) {
        (Some(data), _) => base64::engine::general_purpose::STANDARD
            .decode(data)
            .map(Some)
            .map_err(|e| Error::Tls(format!("the {what} data is not base64: {e}"))),
        (None, Some(file)) => std::fs::read(file)
            .map(Some)
            .map_err(|e| Error::Tls(format!("cannot read the {what} {file}: {e}"))),
        (None, None) => Ok(None),
    }
}

/// kube's rustls config for `config` without a client identity, presenting
/// the X.509 v1 certificate `cert` instead. Accepted only when the leaf is v1
/// with no extensions and no unique IDs, every certificate of the chain
/// parses, and the private key's public key is the certificate's.
fn v1_config(config: &kube::Config, cert: &StaticCert) -> Result<ClientConfig> {
    let chain = cert
        .chain()?
        .ok_or_else(|| Error::Tls("the kubeconfig has no client certificate".into()))?;
    let leaf = Certificate::from_der(&chain[0])
        .map_err(|e| Error::Tls(format!("cannot parse the client certificate: {e}")))?;
    check_v1(&leaf)?;
    for other in &chain[1..] {
        Certificate::from_der(other)
            .map_err(|e| Error::Tls(format!("cannot parse the client certificate chain: {e}")))?;
    }
    let auth = &config.auth_info;
    let key_pem = load(
        auth.client_key_data
            .as_ref()
            .map(ExposeSecret::expose_secret),
        auth.client_key.as_deref(),
        "client key",
    )?
    .ok_or_else(|| Error::Tls("the client certificate has no client key".into()))?;
    let key = PrivateKeyDer::from_pem_slice(&key_pem)
        .map_err(|_| Error::Tls("the client key is not a PEM private key".into()))?;
    drop(key_pem);
    // kube's trust settings, without the identity it cannot load.
    let mut anonymous = config.clone();
    anonymous.auth_info = AuthInfo::default();
    let mut tls = anonymous.rustls_client_config()?;
    let key = tls
        .crypto_provider()
        .key_provider
        .load_private_key(key)
        .map_err(|e| Error::Tls(format!("cannot load the client key: {e}")))?;
    let spki = leaf
        .tbs_certificate()
        .subject_public_key_info()
        .to_der()
        .map_err(|e| Error::Tls(format!("cannot read the client certificate's key: {e}")))?;
    match key.public_key() {
        Some(public) if public.as_ref() == spki.as_slice() => {}
        Some(_) => {
            return Err(Error::Tls(
                "the X.509 v1 client certificate does not match its private key".into(),
            ));
        }
        None => {
            return Err(Error::Tls(
                "cannot tell whether the client key matches the X.509 v1 certificate".into(),
            ));
        }
    }
    tls.client_auth_cert_resolver = Arc::new(SingleCertAndKey::from(CertifiedKey::new(chain, key)));
    tracing::info!("presenting the X.509 v1 client certificate of the kubeconfig");
    Ok(tls)
}

/// Accept only a plain X.509 v1 certificate: extensions and unique IDs need
/// a later version, so a v1 certificate that has them is malformed.
fn check_v1(cert: &Certificate) -> Result<()> {
    let tbs = cert.tbs_certificate();
    if tbs.version() != Version::V1 {
        return Err(Error::Tls("the client certificate is not X.509 v1".into()));
    }
    if tbs.extensions().is_some()
        || tbs.issuer_unique_id().is_some()
        || tbs.subject_unique_id().is_some()
    {
        return Err(Error::Tls(
            "the client certificate says X.509 v1 but has extensions or unique IDs: refused".into(),
        ));
    }
    Ok(())
}

/// When the client certificate of `tls` ends.
fn not_after(tls: &ClientConfig) -> Option<k8s_openapi::jiff::Timestamp> {
    let key = tls.client_auth_cert_resolver.resolve(&[], &[])?;
    let cert = Certificate::from_der(key.cert.first()?).ok()?;
    let secs = cert
        .tbs_certificate()
        .validity()
        .not_after
        .to_unix_duration()
        .as_secs();
    k8s_openapi::jiff::Timestamp::from_second(i64::try_from(secs).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const V1: &str = include_str!("../tests/fixtures/tls/client-v1.pem");
    const V3: &str = include_str!("../tests/fixtures/tls/client-v3.pem");

    fn cert(pem: &str) -> Certificate {
        Certificate::from_der(&CertificateDer::from_pem_slice(pem.as_bytes()).unwrap()).unwrap()
    }

    #[test]
    fn switches_combine_and_describe_themselves() {
        let off = TlsOptions::default();
        assert!(off.is_default());
        assert_eq!(off.summary(), None);
        let v1 = TlsOptions {
            allow_v1_client_cert: true,
            ..off
        };
        let resume = TlsOptions {
            no_tls_resumption: true,
            ..off
        };
        let both = v1.union(resume);
        assert!(both.allow_v1_client_cert && both.no_tls_resumption);
        assert!(!both.trust_exact_server_cert);
        let summary = both.summary().unwrap();
        assert!(
            summary.contains("v1") && summary.contains("resumption"),
            "{summary}"
        );
    }

    #[test]
    fn only_a_401_with_resumption_on_gets_the_hint() {
        let status = |code| {
            Error::Connect(kube::Error::Api(Box::new(
                kube::core::Status::failure("no", "Unauthorized").with_code(code),
            )))
        };
        let on = TlsOptions::default();
        assert_eq!(on.unauthorized_hint(&status(401)), Some(RESUMPTION_HINT));
        assert!(RESUMPTION_HINT.contains("--no-tls-resumption"));
        assert_eq!(on.unauthorized_hint(&status(403)), None);
        assert_eq!(on.unauthorized_hint(&Error::NoContext), None);
        let off = TlsOptions {
            no_tls_resumption: true,
            ..on
        };
        assert_eq!(off.unauthorized_hint(&status(401)), None);
    }

    #[test]
    fn only_a_plain_v1_certificate_passes() {
        assert!(check_v1(&cert(V1)).is_ok());
        let err = check_v1(&cert(V3)).unwrap_err().to_string();
        assert!(err.contains("not X.509 v1"), "{err}");
    }

    #[test]
    fn the_exec_plugin_supplies_the_identity_only_when_nothing_else_does() {
        let exec: kube::config::ExecConfig = serde_json::from_value(serde_json::json!({
            "apiVersion": "client.authentication.k8s.io/v1", "command": "true"
        }))
        .unwrap();
        let mut auth = AuthInfo {
            exec: Some(exec),
            ..AuthInfo::default()
        };
        assert!(exec_may_supply_identity(&auth));
        auth.token = Some("t".to_owned().into());
        assert!(!exec_may_supply_identity(&auth));
        auth.token = None;
        auth.token_file = Some("/t".into());
        assert!(!exec_may_supply_identity(&auth));
        auth.token_file = None;
        auth.exec = None;
        assert!(!exec_may_supply_identity(&auth));
    }

    /// The config of a kubeconfig whose exec plugin returns `cert` and `key`.
    #[cfg(unix)]
    async fn exec_config(dir: &std::path::Path, cert: &str, key: &str) -> kube::Config {
        use std::os::unix::fs::PermissionsExt as _;
        let credential = dir.join("credential.json");
        let status = serde_json::json!({"clientCertificateData": cert, "clientKeyData": key});
        let out = serde_json::json!({
            "apiVersion": "client.authentication.k8s.io/v1",
            "kind": "ExecCredential",
            "status": status,
        });
        std::fs::write(&credential, out.to_string()).unwrap();
        let plugin = dir.join("plugin.sh");
        std::fs::write(
            &plugin,
            format!("#!/bin/sh\ncat '{}'\n", credential.display()),
        )
        .unwrap();
        std::fs::set_permissions(&plugin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let ca = base64::engine::general_purpose::STANDARD
            .encode(include_str!("../tests/fixtures/tls/ca.pem"));
        let yaml = format!(
            "apiVersion: v1\nkind: Config\ncurrent-context: c\n\
             clusters:\n- name: c\n  cluster:\n    server: https://127.0.0.1:1\n    \
             certificate-authority-data: {ca}\n\
             users:\n- name: u\n  user:\n    exec:\n      apiVersion: \
             client.authentication.k8s.io/v1\n      command: {}\n      interactiveMode: Never\n\
             contexts:\n- name: c\n  context:\n    cluster: c\n    user: u\n",
            plugin.display()
        );
        let kubeconfig = kube::config::Kubeconfig::from_yaml(&yaml).unwrap();
        kube::Config::from_custom_kubeconfig(
            kubeconfig,
            &kube::config::KubeConfigOptions::default(),
        )
        .await
        .unwrap()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_exec_certificate_bounds_the_client_as_kube_does() {
        let dir = tempfile::tempdir().unwrap();
        let key = include_str!("../tests/fixtures/tls/client-v3.key");
        let config = exec_config(dir.path(), V3, key).await;
        let on = TlsOptions {
            no_tls_resumption: true,
            ..TlsOptions::default()
        };
        let built = client(config.clone(), on).unwrap();
        // The certificate's notAfter, 2126-12-09T06:30:02Z.
        let until = k8s_openapi::jiff::Timestamp::from_second(4_952_471_402).unwrap();
        assert_eq!(built.valid_until(), &Some(until));
        // A kubeconfig certificate does not bound the client.
        let mut fixed = config;
        fixed.auth_info = AuthInfo {
            client_certificate_data: Some(base64::engine::general_purpose::STANDARD.encode(V3)),
            client_key_data: Some(base64::engine::general_purpose::STANDARD.encode(key).into()),
            ..AuthInfo::default()
        };
        assert_eq!(client(fixed, on).unwrap().valid_until(), &None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_v1_certificate_from_an_exec_plugin_is_not_supported() {
        let dir = tempfile::tempdir().unwrap();
        let key = include_str!("../tests/fixtures/tls/client-v1.key");
        let config = exec_config(dir.path(), V1, key).await;
        let on = TlsOptions {
            allow_v1_client_cert: true,
            ..TlsOptions::default()
        };
        for tls in [TlsOptions::default(), on] {
            let err = client(config.clone(), tls).err().unwrap().to_string();
            assert!(err.contains("exec credential plugin"), "{err}");
            assert!(err.contains("not supported"), "{err}");
        }
    }
}
