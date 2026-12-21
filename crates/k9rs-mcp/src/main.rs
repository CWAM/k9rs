//! `k9rs-mcp`: an MCP server for one Kubernetes cluster, over stdio.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use k9rs_kube::Kubeconfigs;
use k9rs_mcp::{McpServer, ServerOptions};
use rmcp::ServiceExt;

/// Model Context Protocol server for Kubernetes (stdio), read-only by default.
#[derive(Parser)]
#[command(name = "k9rs-mcp", version)]
struct Cli {
    /// Kubeconfig file or glob (repeatable). Default: $KUBECONFIG or ~/.kube/config.
    #[arg(long)]
    kubeconfig: Vec<PathBuf>,
    /// Kubeconfig context. Default: the current context.
    #[arg(long)]
    context: Option<String>,
    /// Offer the scale, restart, delete and cordon tools.
    #[arg(long)]
    allow_write: bool,
    /// Allow revealing Secret values on request.
    #[arg(long)]
    allow_secrets: bool,
    /// Seconds to wait when connecting.
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..))]
    connect_timeout: u64,
    /// Seconds one tool call may take.
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..))]
    request_timeout: u64,
    /// Largest response in bytes; more is truncated.
    #[arg(long, default_value_t = 100_000, value_parser = clap::value_parser!(u64).range(2048..))]
    max_response_bytes: u64,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    // stdout carries the protocol, so logs go to stderr.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_max_level(tracing_subscriber::filter::LevelFilter::WARN)
        .init();
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("k9rs-mcp: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let kubeconfigs = if cli.kubeconfig.is_empty() {
        Kubeconfigs::from_env()?
    } else {
        Kubeconfigs::load(&cli.kubeconfig)?
    };
    let opts = ServerOptions {
        context: cli.context,
        allow_write: cli.allow_write,
        allow_secrets: cli.allow_secrets,
        connect_timeout: Duration::from_secs(cli.connect_timeout),
        request_timeout: Duration::from_secs(cli.request_timeout),
        max_response_bytes: usize::try_from(cli.max_response_bytes)?,
        ..ServerOptions::default()
    };
    let server = McpServer::new(kubeconfigs, opts)?;
    server
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}
