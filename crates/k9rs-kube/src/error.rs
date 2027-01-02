//! Error type of the data plane.

use std::path::PathBuf;
use std::time::Duration;

/// Errors from the data plane.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Could not build a client or talk to the API server.
    #[error("cannot connect to cluster: {0}")]
    Connect(#[from] kube::Error),
    /// An exec credential plugin that had the terminal failed (or was ended
    /// with ctrl-c).
    #[error("the credential plugin failed: {0}")]
    CredentialPlugin(#[source] kube::Error),
    /// The kubeconfig could not be parsed.
    #[error("cannot read kubeconfig: {0}")]
    Kubeconfig(#[from] kube::config::KubeconfigError),
    /// One kubeconfig file could not be read, parsed or merged.
    #[error("cannot read kubeconfig {}: {reason}", path.display())]
    KubeconfigFile {
        /// The offending file.
        path: PathBuf,
        /// What is wrong with it: one line. The parser's error quotes the
        /// lines around the mistake, which may hold credentials, so it is not
        /// kept as the source.
        reason: String,
    },
    /// A kubeconfig file exists but could not be read.
    #[error("cannot read {}: {source}", path.display())]
    Io {
        /// The offending file.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: std::io::Error,
    },
    /// A kubeconfig glob pattern was invalid.
    #[error("invalid kubeconfig pattern {0:?}")]
    Pattern(String),
    /// The requested context does not exist in the loaded kubeconfigs.
    #[error("context {0:?} not found in kubeconfig")]
    ContextNotFound(String),
    /// No context was requested and the kubeconfigs define no current context.
    #[error("no kubeconfig contexts available")]
    NoContext,
    /// An operation exceeded its deadline.
    #[error("{what} timed out after {after:?}")]
    Timeout {
        /// What was being done.
        what: &'static str,
        /// The deadline that elapsed.
        after: Duration,
    },
    /// API discovery failed or returned something unusable.
    #[error("discovery failed: {0}")]
    Discovery(String),
    /// The server's `OpenAPI` documents cannot describe what was asked for.
    #[error("{0}")]
    OpenApi(String),
    /// A client certificate or a TLS workaround ([`crate::TlsOptions`]) cannot
    /// be used as configured.
    #[error("TLS: {0}")]
    Tls(String),
}

/// Result alias for this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;
