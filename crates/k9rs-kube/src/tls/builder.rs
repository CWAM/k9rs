//! kube's client stack around a rustls config that [`super`] has changed.
//!
//! Adapted from kube-client 5.3.0 (<https://github.com/kube-rs/kube>, tag
//! 5.3.0), Copyright the kube-rs contributors, Apache-2.0; see `NOTICE` in
//! this crate. From `kube-client/src/client/builder.rs`: the proxy branches
//! of `TryFrom<(Config, E)> for ClientBuilder<GenericService>`,
//! `make_generic_builder` and `with_proxy_basic_auth`; from
//! `kube-client/src/client/config_ext.rs`:
//! `ConfigExt::rustls_https_connector_with_connector`. Changed: the rustls
//! config, the auth layer and the expiry are arguments, there is no
//! executor parameter and no `gzip` branch (kube's `gzip` feature is off in
//! this workspace), and errors are kube's.
//!
//! Follows kube 5.3: after upgrading kube, compare this file with those
//! functions of the new version.
//!
//! Building the client here for the TLS workarounds is an idea from sofka
//! (<https://github.com/nklmilojevic/sofka>, `src/legacy_tls.rs` @ 91ad233),
//! MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević; no sofka code is
//! used.

use std::time::Duration;

use base64::Engine as _;
use http::{HeaderValue, Request, Response};
use hyper::body::Incoming;
use hyper::rt::{Read, Write};
use hyper_rustls::{FixedServerNameResolver, HttpsConnector, HttpsConnectorBuilder};
use hyper_timeout::TimeoutConnector;
use hyper_util::client::legacy::connect::proxy::{SocksV5, Tunnel};
use hyper_util::client::legacy::connect::{Connection, HttpConnector};
use hyper_util::rt::{TokioExecutor, TokioTimer};
use k8s_openapi::jiff::Timestamp;
use kube::client::middleware::AuthLayer;
use kube::client::retry::RetryPolicy;
use kube::client::{Body, ClientBuilder, ConfigExt as _, DynBody, RustlsTlsError};
use kube::{Client, Config};
use rustls::ClientConfig;
use tower::retry::RetryLayer;
use tower::{BoxError, Service, ServiceBuilder, ServiceExt as _};
use tower_http::ServiceExt as _;
use tower_http::classify::ServerErrorsFailureClass;
use tower_http::trace::TraceLayer;
use tracing::Span;

/// The client kube would build from `config`, speaking TLS with `tls`.
/// `auth` is `config.auth_layer()`; `valid_until` the expiry of an exec
/// plugin's certificate.
pub(super) fn client(
    config: &Config,
    tls: ClientConfig,
    auth: Option<AuthLayer>,
    valid_until: Option<Timestamp>,
) -> Result<Client, kube::Error> {
    let mut connector = HttpConnector::new();
    connector.enforce_http(false);
    match config.proxy_url.as_ref() {
        // SOCKS5 sends host names to the proxy, so socks5 resolves as socks5h.
        Some(proxy) if matches!(proxy.scheme_str(), Some("socks5" | "socks5h")) => {
            let connector = SocksV5::new(proxy.clone(), connector);
            finish(connector, config, tls, auth, valid_until)
        }
        Some(proxy) if proxy.scheme_str() == Some("http") => {
            let connector = with_basic_auth(proxy, Tunnel::new(proxy.clone(), connector));
            finish(connector, config, tls, auth, valid_until)
        }
        // kube makes the TLS connection to the proxy from the same config.
        Some(proxy) if proxy.scheme_str() == Some("https") => {
            let connector = https(connector, config, tls.clone())?;
            let connector = with_basic_auth(proxy, Tunnel::new(proxy.clone(), connector));
            finish(connector, config, tls, auth, valid_until)
        }
        Some(proxy) => Err(kube::Error::ProxyProtocolUnsupported {
            proxy_url: Box::new(proxy.clone()),
        }),
        None => finish(connector, config, tls, auth, valid_until),
    }
}

/// `Basic` proxy credentials from the proxy URL's user info, percent-decoded.
fn with_basic_auth<C>(proxy: &http::Uri, mut connector: Tunnel<C>) -> Tunnel<C> {
    if let Some((userinfo, _)) = proxy.authority().and_then(|a| a.as_str().split_once('@')) {
        let plain: Vec<u8> = percent_encoding::percent_decode_str(userinfo).collect();
        let value = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(plain)
        );
        if let Ok(header) = HeaderValue::from_str(&value) {
            connector = connector.with_auth(header);
        }
    }
    connector
}

/// TLS over `connector`, verifying the name `tls-server-name` when it is set.
fn https<H>(
    connector: H,
    config: &Config,
    tls: ClientConfig,
) -> Result<HttpsConnector<H>, kube::Error> {
    let mut builder = HttpsConnectorBuilder::new()
        .with_tls_config(tls)
        .https_or_http();
    if let Some(name) = &config.tls_server_name {
        let name = name
            .clone()
            .try_into()
            .map_err(|e| kube::Error::RustlsTls(RustlsTlsError::InvalidServerName(e)))?;
        builder = builder.with_server_name_resolver(FixedServerNameResolver::new(name));
    }
    Ok(builder.enable_http1().wrap_connector(connector))
}

/// kube's `make_generic_builder`: timeouts, pool, base URI, retries, auth,
/// extra headers and tracing around `connector`.
fn finish<H>(
    connector: H,
    config: &Config,
    tls: ClientConfig,
    auth: Option<AuthLayer>,
    valid_until: Option<Timestamp>,
) -> Result<Client, kube::Error>
where
    H: 'static + Clone + Send + Sync + Service<http::Uri>,
    H::Response: 'static + Connection + Read + Write + Send + Unpin,
    H::Future: 'static + Send,
    H::Error: 'static + Send + Sync + std::error::Error,
{
    let mut connector = TimeoutConnector::new(https(connector, config, tls)?);
    connector.set_connect_timeout(config.connect_timeout);
    connector.set_read_timeout(config.read_timeout);
    connector.set_write_timeout(config.write_timeout);
    connector.set_reset_reader_on_write(config.reset_reader_on_write);
    let client: hyper_util::client::legacy::Client<_, Body> =
        hyper_util::client::legacy::Builder::new(TokioExecutor::new())
            .pool_timer(TokioTimer::new())
            .build(connector);
    let service = ServiceBuilder::new()
        .layer(config.base_uri_layer())
        .option_layer(
            config
                .default_retry
                .then(|| RetryLayer::new(RetryPolicy::server_retry())),
        )
        .option_layer(auth)
        .layer(config.extra_headers_layer()?)
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(|req: &Request<Body>| {
                    tracing::debug_span!(
                        "HTTP",
                        http.method = %req.method(),
                        http.url = %req.uri(),
                        http.status_code = tracing::field::Empty,
                        otel.name = req.extensions().get::<&'static str>().unwrap_or(&"HTTP"),
                        otel.kind = "client",
                        otel.status_code = tracing::field::Empty,
                    )
                })
                .on_request(|_: &Request<Body>, _: &Span| tracing::debug!("requesting"))
                .on_response(|res: &Response<Incoming>, _: Duration, span: &Span| {
                    let status = res.status();
                    span.record("http.status_code", status.as_u16());
                    if status.is_client_error() || status.is_server_error() {
                        span.record("otel.status_code", "ERROR");
                    }
                })
                .on_body_chunk(())
                .on_eos(|_: Option<&http::HeaderMap>, _: Duration, _: &Span| {
                    tracing::debug!("stream closed");
                })
                .on_failure(|ec: ServerErrorsFailureClass, _: Duration, span: &Span| {
                    span.record("otel.status_code", "ERROR");
                    match ec {
                        ServerErrorsFailureClass::StatusCode(status) => {
                            span.record("http.status_code", status.as_u16());
                            tracing::error!("failed with status {status}");
                        }
                        ServerErrorsFailureClass::Error(err) => {
                            tracing::error!("failed with error {err}");
                        }
                    }
                }),
        )
        .map_err(BoxError::from)
        .service(client);
    let service = service
        .map_response_body(|body| {
            Box::new(http_body_util::BodyExt::map_err(body, BoxError::from)) as Box<DynBody>
        })
        .boxed();
    Ok(
        ClientBuilder::new(service, config.default_namespace.clone())
            .with_valid_until(valid_until)
            .build(),
    )
}
