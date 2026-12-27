//! A [Model Context Protocol](https://modelcontextprotocol.io) server over the
//! k9rs data plane (`k9rs-kube`) and resource engine (`k9rs-resources`).
//!
//! The server is **read-only by default**. Mutating tools exist only when
//! [`ServerOptions::allow_write`] is set. The user then approves each call
//! through MCP elicitation; a client that cannot ask needs `confirm: true`
//! instead, unless [`ServerOptions::require_elicitation`] is set. Secret values are redacted unless
//! [`ServerOptions::allow_secrets`] is set *and* the call asks for them. One
//! server talks to exactly one kubeconfig context, chosen at start-up: a
//! client cannot switch clusters.
//!
//! Besides tools it offers read-only resources (`k8s://…` URIs). It speaks
//! stdio, or Streamable HTTP through [`http`].
//!
//! ```no_run
//! # async fn demo() -> Result<(), Box<dyn std::error::Error>> {
//! use k9rs_kube::Kubeconfigs;
//! use k9rs_mcp::{McpServer, ServerOptions};
//! use rmcp::ServiceExt;
//!
//! let server = McpServer::new(Kubeconfigs::from_env()?, ServerOptions::default())?;
//! server.serve(rmcp::transport::stdio()).await?.waiting().await?;
//! # Ok(()) }
//! ```

mod approve;
mod cluster;
mod error;
pub mod http;
mod read;
mod resources;
mod server;
mod tools;
mod write;

pub use error::ToolError;
pub use server::{AuditSink, McpServer, ServerOptions};
