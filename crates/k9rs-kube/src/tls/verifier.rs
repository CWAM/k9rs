//! [`ExactCaVerifier`]: standard verification first; when that fails only
//! because the server's certificate has no known issuer or is a CA, accept it
//! if it is byte for byte one of the kubeconfig's CA certificates and passes
//! the checks a certificate must pass anyway. `tsh proxy kube` presents such
//! a certificate: a self-signed CA that the kubeconfig names as its CA.
//!
//! Idea from sofka (<https://github.com/nklmilojevic/sofka>, `src/server_tls.rs`
//! @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević. The
//! code is k9rs's own; unlike sofka, k9rs does this only when asked
//! (ADR-0016).

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{WebPkiServerVerifier, verify_server_name};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::ParsedCertificate;
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};
use x509_cert::der::Decode as _;
use x509_cert::der::oid::AssociatedOid as _;
use x509_cert::der::oid::db::rfc5280::ID_KP_SERVER_AUTH;
use x509_cert::ext::pkix::{
    BasicConstraints, ExtendedKeyUsage, KeyUsage, NameConstraints, SubjectAltName,
};
use x509_cert::{Certificate, Version};

use crate::error::{Error, Result};

/// Put an [`ExactCaVerifier`] for the CA certificates of `config` into `tls`.
/// It is left out, and kube's verifier stays, where it could change nothing
/// or would replace something else: `insecure-skip-tls-verify`, a CA file
/// that kube re-reads (in-cluster only), or no CA in the kubeconfig (the
/// system's roots are used then).
pub(super) fn install(tls: &mut ClientConfig, config: &kube::Config) -> Result<()> {
    let why_not = if config.accept_invalid_certs {
        Some("insecure-skip-tls-verify is set")
    } else if config.root_cert_file.is_some() {
        Some("the CA file is re-read by kube")
    } else if config.root_cert.as_ref().is_none_or(Vec::is_empty) {
        Some("the kubeconfig names no certificate-authority")
    } else {
        None
    };
    if let Some(why) = why_not {
        tracing::info!("exact-CA server certificate match has no effect: {why}");
        return Ok(());
    }
    let roots = config.root_cert.as_deref().unwrap_or_default();
    let verifier = ExactCaVerifier::new(roots, Arc::clone(tls.crypto_provider()))
        .map_err(|e| Error::Tls(format!("cannot use the certificate-authority: {e}")))?;
    tls.dangerous().set_certificate_verifier(Arc::new(verifier));
    Ok(())
}

/// Verifies as kube does (`WebPKI` against the configured CAs), with the
/// fallback of the module documentation.
#[derive(Debug)]
pub(crate) struct ExactCaVerifier {
    roots: Vec<CertificateDer<'static>>,
    standard: Arc<WebPkiServerVerifier>,
}

impl ExactCaVerifier {
    /// A verifier trusting the DER certificates `roots`.
    pub(crate) fn new(
        roots: &[Vec<u8>],
        provider: Arc<CryptoProvider>,
    ) -> std::result::Result<Self, String> {
        let roots: Vec<CertificateDer<'static>> =
            roots.iter().cloned().map(CertificateDer::from).collect();
        let mut store = RootCertStore::empty();
        for root in &roots {
            store.add(root.clone()).map_err(|e| e.to_string())?;
        }
        let standard = WebPkiServerVerifier::builder_with_provider(Arc::new(store), provider)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { roots, standard })
    }
}

impl ServerCertVerifier for ExactCaVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let error = match self.standard.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        ) {
            Ok(verified) => return Ok(verified),
            Err(error) => error,
        };
        if !may_fall_back(&error) || !self.roots.iter().any(|r| r.as_ref() == end_entity.as_ref()) {
            return Err(error);
        }
        check_end_entity(end_entity, now)?;
        verify_server_name(&ParsedCertificate::try_from(end_entity)?, server_name)?;
        tracing::debug!(
            standard = %error,
            "server certificate accepted: it is exactly a configured CA certificate"
        );
        Ok(ServerCertVerified::assertion())
    }

    // The handshake signatures prove the server holds the certificate's key;
    // they are checked as always.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.standard.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.standard.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.standard.supported_verify_schemes()
    }
}

/// Did standard verification fail for one of the two reasons an exact CA
/// match may answer: no known issuer, or a CA certificate used as the
/// server's own?
fn may_fall_back(error: &rustls::Error) -> bool {
    match error {
        rustls::Error::InvalidCertificate(CertificateError::UnknownIssuer) => true,
        rustls::Error::InvalidCertificate(CertificateError::Other(other)) => matches!(
            other.0.downcast_ref::<webpki::Error>(),
            Some(webpki::Error::CaUsedAsEndEntity)
        ),
        _ => false,
    }
}

/// Critical extensions this module understands: anything else critical
/// refuses the fallback.
fn understood(oid: &x509_cert::der::oid::ObjectIdentifier) -> bool {
    [
        BasicConstraints::OID,
        KeyUsage::OID,
        ExtendedKeyUsage::OID,
        SubjectAltName::OID,
    ]
    .contains(oid)
}

/// What a certificate trusted by an exact match must still be: X.509 v3,
/// valid at `now`, without name constraints (they constrain a path this match
/// does not build) or critical extensions not understood here, with every
/// extension once and decodable, and with key usages that allow a TLS server:
/// `digitalSignature` if key usage is given, `serverAuth` if extended key
/// usage is.
fn check_end_entity(der: &[u8], now: UnixTime) -> std::result::Result<(), rustls::Error> {
    let bad = || rustls::Error::InvalidCertificate(CertificateError::BadEncoding);
    let cert = Certificate::from_der(der).map_err(|_| bad())?;
    let tbs = cert.tbs_certificate();
    if tbs.version() != Version::V3 {
        return Err(CertificateError::ApplicationVerificationFailure.into());
    }
    let validity = tbs.validity();
    let (from, until) = (
        validity.not_before.to_unix_duration(),
        validity.not_after.to_unix_duration(),
    );
    let at = Duration::from_secs(now.as_secs());
    if at < from {
        return Err(CertificateError::NotValidYetContext {
            time: now,
            not_before: UnixTime::since_unix_epoch(from),
        }
        .into());
    }
    if at > until {
        return Err(CertificateError::ExpiredContext {
            time: now,
            not_after: UnixTime::since_unix_epoch(until),
        }
        .into());
    }
    let extensions = tbs.extensions().map_or(&[][..], Vec::as_slice);
    let mut seen = HashSet::new();
    for ext in extensions {
        if !seen.insert(ext.extn_id) {
            return Err(bad());
        }
        if ext.extn_id == NameConstraints::OID || (ext.critical && !understood(&ext.extn_id)) {
            return Err(CertificateError::UnhandledCriticalExtension.into());
        }
    }
    tbs.get_extension::<BasicConstraints>().map_err(|_| bad())?;
    tbs.get_extension::<SubjectAltName>().map_err(|_| bad())?;
    if let Some((_, usage)) = tbs.get_extension::<KeyUsage>().map_err(|_| bad())?
        && !usage.digital_signature()
    {
        return Err(CertificateError::InvalidPurpose.into());
    }
    if let Some((_, usage)) = tbs.get_extension::<ExtendedKeyUsage>().map_err(|_| bad())?
        && !usage.0.contains(&ID_KP_SERVER_AUTH)
    {
        return Err(CertificateError::InvalidPurpose.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use rustls::pki_types::pem::PemObject as _;

    use super::*;

    fn der(name: &str) -> CertificateDer<'static> {
        let path = format!("{}/tests/fixtures/tls/{name}", env!("CARGO_MANIFEST_DIR"));
        CertificateDer::from_pem_file(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    /// 2028-01-01, inside the validity of every fixture but the expired one.
    fn now() -> UnixTime {
        UnixTime::since_unix_epoch(Duration::from_hours(508_416))
    }

    #[expect(
        deprecated,
        reason = "ring is the provider kube's configs get in this workspace"
    )]
    fn verifier(roots: &[&str]) -> ExactCaVerifier {
        let roots: Vec<Vec<u8>> = roots.iter().map(|r| der(r).to_vec()).collect();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        ExactCaVerifier::new(&roots, provider).unwrap()
    }

    fn verify(v: &ExactCaVerifier, leaf: &str, name: &str, at: UnixTime) -> Result<(), String> {
        let name = ServerName::try_from(name.to_owned()).unwrap();
        v.verify_server_cert(&der(leaf), &[], &name, &[], at)
            .map(|_| ())
            .map_err(|e| format!("{e:?}"))
    }

    #[test]
    fn a_ca_presented_as_itself_is_accepted_only_by_exact_match() {
        let v = verifier(&["self.pem"]);
        assert_eq!(verify(&v, "self.pem", "localhost", now()), Ok(()));
        assert_eq!(verify(&v, "self.pem", "127.0.0.1", now()), Ok(()));
        // Same subject, another key: not the configured certificate, so the
        // standard error stands.
        let twin = verify(&v, "self-twin.pem", "localhost", now()).unwrap_err();
        assert!(
            twin.contains("UnknownIssuer") || twin.contains("CaUsedAsEndEntity"),
            "{twin}"
        );
        // The name still counts.
        let wrong = verify(&v, "self.pem", "wrong.example", now()).unwrap_err();
        assert!(wrong.contains("NotValidForName"), "{wrong}");
    }

    #[test]
    fn a_pinned_leaf_without_its_issuer_is_accepted_by_exact_match() {
        // `server.pem` is signed by `ca.pem`, which is not configured.
        let v = verifier(&["server.pem"]);
        assert_eq!(verify(&v, "server.pem", "localhost", now()), Ok(()));
        let wrong = verify(&v, "server.pem", "other.example", now()).unwrap_err();
        assert!(wrong.contains("NotValidForName"), "{wrong}");
    }

    #[test]
    fn ordinary_certificates_are_verified_as_always() {
        let v = verifier(&["ca.pem"]);
        assert_eq!(verify(&v, "server.pem", "localhost", now()), Ok(()));
        assert!(verify(&v, "server.pem", "wrong.example", now()).is_err());
        // A CA presented as the server's certificate but not configured.
        let other = verify(&v, "self.pem", "localhost", now()).unwrap_err();
        assert!(other.contains("CaUsedAsEndEntity"), "{other}");
    }

    #[test]
    fn the_fallback_keeps_every_other_check() {
        // Refused by standard verification for another reason, or by the
        // fallback's own checks.
        for (fixture, expect) in [
            ("self-name-constraints.pem", "CriticalExtension"),
            ("self-unknown-critical.pem", "CriticalExtension"),
            ("self-client-auth.pem", "InvalidPurpose"),
            ("self-no-signature.pem", "InvalidPurpose"),
        ] {
            let err = verify(&verifier(&[fixture]), fixture, "localhost", now()).unwrap_err();
            assert!(err.contains(expect), "{fixture}: {err}");
        }
        let expired = verify(
            &verifier(&["self-expired.pem"]),
            "self-expired.pem",
            "localhost",
            now(),
        )
        .unwrap_err();
        assert!(expired.contains("Expired"), "{expired}");
        // Valid for a long time yet, but not forever.
        let later = UnixTime::since_unix_epoch(Duration::from_secs(5_000_000_000));
        assert!(verify(&verifier(&["self.pem"]), "self.pem", "localhost", later).is_err());
    }

    #[test]
    fn each_check_refuses_on_its_own() {
        // Reached only after standard verification failed for an eligible
        // reason, so each is tested directly as well.
        assert!(check_end_entity(&der("self.pem"), now()).is_ok());
        let err = |name: &str, at| format!("{:?}", check_end_entity(&der(name), at).unwrap_err());
        assert!(err("self-expired.pem", now()).contains("Expired"));
        let before = UnixTime::since_unix_epoch(Duration::from_secs(1_000_000_000));
        assert!(err("self.pem", before).contains("NotValidYet"));
        assert!(err("self-name-constraints.pem", now()).contains("UnhandledCriticalExtension"));
        assert!(err("self-unknown-critical.pem", now()).contains("UnhandledCriticalExtension"));
        assert!(err("self-client-auth.pem", now()).contains("InvalidPurpose"));
        assert!(err("self-no-signature.pem", now()).contains("InvalidPurpose"));
        // Not X.509 v3.
        assert!(err("client-v1.pem", now()).contains("ApplicationVerificationFailure"));
        assert!(check_end_entity(b"not a certificate", now()).is_err());
    }

    #[test]
    fn only_unknown_issuer_and_ca_as_leaf_may_fall_back() {
        assert!(may_fall_back(&CertificateError::UnknownIssuer.into()));
        let ca_as_leaf = CertificateError::Other(rustls::OtherError(Arc::new(
            webpki::Error::CaUsedAsEndEntity,
        )));
        assert!(may_fall_back(&ca_as_leaf.into()));
        for other in [
            CertificateError::Expired,
            CertificateError::BadSignature,
            CertificateError::NotValidForName,
            CertificateError::InvalidPurpose,
            CertificateError::Other(rustls::OtherError(Arc::new(
                webpki::Error::EndEntityUsedAsCa,
            ))),
        ] {
            assert!(!may_fall_back(&other.clone().into()), "{other:?}");
        }
        assert!(!may_fall_back(&rustls::Error::General("x".into())));
    }
}
