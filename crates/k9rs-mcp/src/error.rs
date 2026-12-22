//! Failures of a tool call, reported to the client as `isError` results.

/// Why a tool call failed. `Display` is what the client reads.
#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    /// Bad or missing arguments.
    #[error("InvalidArgument: {0}")]
    Invalid(String),
    /// RBAC or a server flag refused the request.
    #[error("Forbidden: {0}")]
    Forbidden(String),
    /// The object or resource type does not exist.
    #[error("NotFound: {0}")]
    NotFound(String),
    /// The cluster (or an optional API such as metrics) cannot be reached.
    #[error("Unavailable: {0}")]
    Unavailable(String),
    /// Any other API failure.
    #[error("ApiError: {0}")]
    Api(String),
}

impl From<kube::Error> for ToolError {
    fn from(e: kube::Error) -> Self {
        match e {
            kube::Error::Api(s) => match s.code {
                401 | 403 => Self::Forbidden(s.message.clone()),
                404 => Self::NotFound(s.message.clone()),
                400 | 422 => Self::Invalid(s.message.clone()),
                _ => Self::Api(format!("{} (HTTP {})", s.message, s.code)),
            },
            kube::Error::SerdeError(e) => Self::Api(format!("bad response: {e}")),
            other => Self::Unavailable(other.to_string()),
        }
    }
}

impl From<k9rs_kube::Error> for ToolError {
    fn from(e: k9rs_kube::Error) -> Self {
        match e {
            k9rs_kube::Error::Connect(e) => e.into(),
            other => Self::Unavailable(other.to_string()),
        }
    }
}

impl From<k9rs_kube::OpError> for ToolError {
    fn from(e: k9rs_kube::OpError) -> Self {
        use k9rs_kube::OpError as O;
        match e {
            O::Forbidden(m) => Self::Forbidden(m),
            O::NotFound(m) => Self::NotFound(m),
            O::Invalid(m) | O::Unsupported(m) => Self::Invalid(m),
            other => Self::Api(other.to_string()),
        }
    }
}
