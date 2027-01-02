//! `k9rs-mcp`: an MCP server for one Kubernetes cluster, over stdio or HTTP.

use std::io::IsTerminal as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use k9rs_kube::Kubeconfigs;
use k9rs_mcp::{McpServer, ServerOptions, http};
use rmcp::ServiceExt;

/// Model Context Protocol server for Kubernetes (stdio or HTTP), read-only by default.
#[derive(Parser)]
#[command(name = "k9rs-mcp", version)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each bool is an independent command-line switch"
)]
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
    /// Refuse changes unless the client can ask you to approve each one (MCP
    /// elicitation). Without it such clients only send `confirm: true`.
    #[arg(long)]
    require_elicitation: bool,
    /// Allow revealing Secret values on request.
    #[arg(long)]
    allow_secrets: bool,
    /// Let `list_contexts` show every kubeconfig context, not only the one used.
    #[arg(long)]
    list_all_contexts: bool,
    /// Seconds to wait when connecting.
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..))]
    connect_timeout: u64,
    /// Seconds one tool call may take.
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..))]
    request_timeout: u64,
    /// Largest response in bytes; more is truncated.
    #[arg(long, default_value_t = 100_000, value_parser = clap::value_parser!(u64).range(2048..))]
    max_response_bytes: u64,
    /// Serve Streamable HTTP on this address (e.g. 127.0.0.1:8080) instead of stdio.
    #[arg(long, value_name = "ADDR")]
    http: Option<SocketAddr>,
    /// Let --http listen on a non-loopback address (no TLS).
    #[arg(long, requires = "http")]
    http_allow_remote: bool,
    /// File holding the HTTP bearer token, readable by you only. Default:
    /// generate one; print it on a terminal, else write it to a private file.
    #[arg(long, value_name = "PATH", requires = "http")]
    http_token_file: Option<PathBuf>,
    // The two TLS flags (ADR-0016): idea and flag names from sofka
    // (https://github.com/nklmilojevic/sofka, src/main.rs and
    // src/legacy_tls.rs @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026
    // Nikola Milojević.
    /// Accept an X.509 v1 client certificate from the kubeconfig (refused
    /// otherwise).
    #[arg(long)]
    allow_v1_client_cert: bool,
    /// Never resume a TLS session, for API servers that answer a resumed one
    /// with 401 Unauthorized.
    #[arg(long)]
    no_tls_resumption: bool,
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
        require_elicitation: cli.require_elicitation,
        allow_secrets: cli.allow_secrets,
        all_contexts: cli.list_all_contexts,
        connect_timeout: Duration::from_secs(cli.connect_timeout),
        request_timeout: Duration::from_secs(cli.request_timeout),
        max_response_bytes: usize::try_from(cli.max_response_bytes)?,
        tls: k9rs_kube::TlsOptions {
            allow_v1_client_cert: cli.allow_v1_client_cert,
            no_tls_resumption: cli.no_tls_resumption,
            trust_exact_server_cert: false,
        },
        ..ServerOptions::default()
    };
    let server = McpServer::new(kubeconfigs, opts)?;
    if let Some(why) = server.write_lock() {
        eprintln!("k9rs-mcp: warning: --allow-write ignored, read-only: {why}");
    }
    if let Some(summary) = server.tls().summary() {
        eprintln!("k9rs-mcp: {summary}");
    }
    match cli.http {
        Some(addr) => serve_http(server, addr, cli.http_allow_remote, cli.http_token_file).await?,
        None => {
            server
                .serve(rmcp::transport::stdio())
                .await?
                .waiting()
                .await?;
        }
    }
    Ok(())
}

/// Tell the user the generated token. A terminal shows it; anything else
/// (a supervisor or an IDE) tends to keep stderr in logs, so there it goes to
/// a private file instead.
fn show_token(token: &http::Token, port: u16, terminal: bool) -> std::io::Result<()> {
    if terminal {
        eprintln!("k9rs-mcp: bearer token: {}", token.reveal());
        return Ok(());
    }
    let dir = k9rs_config::paths::state_dir_in(&k9rs_config::Env::from_process())
        .ok_or_else(|| std::io::Error::other("no state directory; use --http-token-file"))?;
    let path = dir.join(format!("mcp-token-{port}"));
    k9rs_core::fs::write_atomic_private(&path, token.reveal().as_bytes())?;
    eprintln!("k9rs-mcp: bearer token written to {}", path.display());
    Ok(())
}

async fn serve_http(
    server: McpServer,
    addr: SocketAddr,
    allow_remote: bool,
    token_file: Option<PathBuf>,
) -> Result<(), Box<dyn std::error::Error>> {
    let generated = token_file.is_none();
    let token = match token_file {
        Some(path) => http::Token::from_file(&path)?,
        None => http::Token::generate()?,
    };
    let listener = http::bind(addr, allow_remote).await?;
    let addr = listener.local_addr()?;
    eprintln!("k9rs-mcp: listening on http://{addr}{}", http::PATH);
    if !addr.ip().to_canonical().is_loopback() {
        eprintln!("k9rs-mcp: warning: reachable from the network, without TLS");
    }
    if generated {
        show_token(&token, addr.port(), std::io::stderr().is_terminal())?;
    }
    Ok(http::serve(server, listener, token).await?)
}
