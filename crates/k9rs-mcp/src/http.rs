//! The Streamable HTTP transport, as an alternative to stdio.
//!
//! A network port is reachable by more than the program that started the
//! server, so every request has to pass three checks:
//!
//! 1. a bearer [`Token`], compared in constant time;
//! 2. an `Origin` header that is absent or names localhost, so that a web page
//!    cannot drive the server through the user's browser;
//! 3. on a loopback bind, a loopback `Host` header, against DNS rebinding.
//!
//! [`bind`] refuses other than loopback addresses unless told otherwise. There
//! is no TLS and no CORS header is ever sent.
//!
//! The transport is stateless: no sessions, each `POST` is answered with JSON.

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;

use crate::server::McpServer;

/// Path of the MCP endpoint.
pub const PATH: &str = "/mcp";
/// Shortest token accepted from a file.
const MIN_TOKEN: usize = 16;
/// Largest request body; tool arguments are tiny.
const MAX_BODY: usize = 256 * 1024;
/// Browser origins allowed to call: pages served by this machine itself.
const ORIGINS: [&str; 6] = [
    "http://localhost:*",
    "http://127.0.0.1:*",
    "http://[::1]:*",
    "https://localhost:*",
    "https://127.0.0.1:*",
    "https://[::1]:*",
];

/// Why the HTTP server cannot start.
#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    /// A non-loopback address without the flag that permits it.
    #[error(
        "refusing to listen on {0}: it is not a loopback address. Anyone who can reach it and \
         learns the token can use your cluster credentials, and the traffic is not encrypted. \
         Pass --http-allow-remote if that is intended"
    )]
    RemoteNotAllowed(SocketAddr),
    /// The token file cannot be used.
    #[error("token file: {0}")]
    Token(String),
    /// The system gave no random bytes.
    #[error("cannot generate a token: {0}")]
    Random(String),
    /// The address cannot be listened on.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// The bearer token every HTTP request must carry.
#[derive(Clone)]
pub struct Token(String);

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(<redacted>)")
    }
}

impl Token {
    /// A new random 256-bit token, as hex.
    ///
    /// # Errors
    /// [`HttpError::Random`] if the system's random source fails.
    pub fn generate() -> Result<Self, HttpError> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|e| HttpError::Random(e.to_string()))?;
        // Writing to a String cannot fail.
        Ok(Self(bytes.iter().fold(String::new(), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        })))
    }

    /// The token in `path`, without surrounding white space.
    ///
    /// # Errors
    /// [`HttpError::Token`] if the file cannot be read, is readable or
    /// writable by group or others (unix), or holds fewer than 16 characters or
    /// anything but printable ASCII without spaces.
    pub fn from_file(path: &Path) -> Result<Self, HttpError> {
        let unreadable = |e| HttpError::Token(format!("cannot read {}: {e}", path.display()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(path)
                .map_err(unreadable)?
                .permissions()
                .mode();
            if mode & 0o077 != 0 {
                return Err(HttpError::Token(format!(
                    "{} is open to other users (mode {:03o}); run: chmod 600 {}",
                    path.display(),
                    mode & 0o777,
                    path.display()
                )));
            }
        }
        let text = std::fs::read_to_string(path).map_err(unreadable)?;
        let token = text.trim();
        if token.len() < MIN_TOKEN || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(HttpError::Token(format!(
                "{} must hold one token of at least {MIN_TOKEN} printable characters",
                path.display()
            )));
        }
        Ok(Self(token.to_owned()))
    }

    /// The secret itself, to hand to a client.
    #[must_use]
    pub fn reveal(&self) -> &str {
        &self.0
    }

    /// Whether `authorization` is `Bearer <this token>`.
    fn matches(&self, authorization: &str) -> bool {
        authorization
            .split_once(' ')
            .is_some_and(|(scheme, given)| {
                scheme.eq_ignore_ascii_case("bearer")
                    && bool::from(given.as_bytes().ct_eq(self.0.as_bytes()))
            })
    }
}

/// Listen on `addr`.
///
/// # Errors
/// [`HttpError::RemoteNotAllowed`] for a non-loopback address unless
/// `allow_remote`; [`HttpError::Io`] if the address cannot be bound.
pub async fn bind(addr: SocketAddr, allow_remote: bool) -> Result<TcpListener, HttpError> {
    if !allow_remote && !addr.ip().to_canonical().is_loopback() {
        return Err(HttpError::RemoteNotAllowed(addr));
    }
    Ok(TcpListener::bind(addr).await?)
}

async fn authorize(State(token): State<Token>, request: Request, next: Next) -> Response {
    let mut values = request.headers().get_all(header::AUTHORIZATION).iter();
    let authorized = match (values.next(), values.next()) {
        (Some(v), None) => v.to_str().is_ok_and(|v| token.matches(v)),
        _ => false,
    };
    if authorized {
        next.run(request).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            "Unauthorized",
        )
            .into_response()
    }
}

/// The routes, for a listener bound to `addr`.
fn router(server: Arc<McpServer>, token: Token, addr: SocketAddr) -> Router {
    let ip = addr.ip().to_canonical();
    let mut config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(MAX_BODY)
        .with_allowed_origins(ORIGINS)
        .enforce_origin_validation();
    config = if ip.is_loopback() {
        // The default list, plus e.g. 127.0.0.2 if that is what was bound.
        let mut hosts = config.allowed_hosts.clone();
        hosts.push(ip.to_string());
        config.with_allowed_hosts(hosts)
    } else {
        // Clients may reach a remote bind by any name; the token guards it.
        config.disable_allowed_hosts()
    };
    let service = StreamableHttpService::new(
        move || Ok(Arc::clone(&server)),
        Arc::new(NeverSessionManager::default()),
        config,
    );
    Router::new()
        .route_service(PATH, service)
        .layer(middleware::from_fn_with_state(token, authorize))
}

/// Serve MCP on `listener` (from [`bind`]) until it fails.
///
/// # Errors
/// [`HttpError::Io`].
pub async fn serve(
    server: McpServer,
    listener: TcpListener,
    token: Token,
) -> Result<(), HttpError> {
    let router = router(Arc::new(server), token, listener.local_addr()?);
    axum::serve(listener, router).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_bearer_token_matches() {
        let token = Token("0123456789abcdef".into());
        assert!(token.matches("Bearer 0123456789abcdef"));
        assert!(token.matches("bearer 0123456789abcdef"));
        for bad in [
            "Bearer 0123456789abcde",
            "Bearer 0123456789abcdef0",
            "Bearer  0123456789abcdef",
            "Basic 0123456789abcdef",
            "0123456789abcdef",
            "",
        ] {
            assert!(!token.matches(bad), "{bad}");
        }
        assert_eq!(format!("{token:?}"), "Token(<redacted>)");
    }

    #[test]
    fn generated_tokens_differ_and_files_are_checked() {
        let a = Token::generate().unwrap();
        assert_eq!(a.reveal().len(), 64);
        assert_ne!(a.reveal(), Token::generate().unwrap().reveal());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token");
        k9rs_core::fs::write_new_private(&path, format!("{}\n", a.reveal()).as_bytes()).unwrap();
        assert_eq!(Token::from_file(&path).unwrap().reveal(), a.reveal());
        for bad in ["", "short", "has a space inside it, long enough"] {
            std::fs::write(&path, bad).unwrap();
            assert!(Token::from_file(&path).is_err(), "{bad:?}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(&path, a.reveal()).unwrap();
            for mode in [0o640, 0o604, 0o620] {
                std::fs::set_permissions(&path, PermissionsExt::from_mode(mode)).unwrap();
                let err = Token::from_file(&path).unwrap_err().to_string();
                assert!(err.contains("chmod 600"), "{err}");
            }
        }
    }
}
