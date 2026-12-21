//! Error type for `k9rs-core`.

use thiserror::Error;

/// Errors produced by core parsing and validation.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum Error {
    /// A string was not a valid `[group/]version/resource` triple.
    #[error("invalid GVR `{0}`: expected `version/resource` or `group/version/resource`")]
    InvalidGvr(String),
    /// A string was not a valid Kubernetes quantity.
    #[error("invalid quantity `{0}`")]
    InvalidQuantity(String),
}
