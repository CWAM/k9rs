//! k9rs binary: CLI, logging, panic hook and wiring.
//!
//! This is the only crate allowed to depend on both the data plane
//! (`k9rs-kube`) and the UI (`k9rs-tui`); it joins kube events → resource
//! rendering → TUI deltas (wired up in Phase 1).

use std::path::PathBuf;

use clap::Parser;
use color_eyre::eyre::{Result, WrapErr};
use k9rs_tui::{App, Home, terminal};
use tracing_appender::non_blocking::WorkerGuard;

/// A Kubernetes terminal UI.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    /// Panic right after the terminal is set up, to test terminal restoration.
    #[arg(long, hide = true)]
    debug_panic: bool,

    /// Log file path (default: `k9rs.log` in the XDG state dir).
    #[arg(long, value_name = "FILE")]
    log_file: Option<PathBuf>,
}

fn init_logging(path: Option<PathBuf>) -> Option<WorkerGuard> {
    let path = path.or_else(|| k9rs_config::paths::state_dir().map(|d| d.join("k9rs.log")))?;
    let dir = path.parent()?;
    std::fs::create_dir_all(dir).ok()?;
    let file_name = path.file_name()?;
    let (writer, guard) =
        tracing_appender::non_blocking(tracing_appender::rolling::never(dir, file_name));
    tracing_subscriber::fmt()
        .with_writer(writer)
        .with_ansi(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("K9RS_LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    Some(guard)
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    // Order matters: color-eyre installs its panic hook first, then ours wraps it
    // so the terminal is restored *before* the report prints.
    color_eyre::install()?;
    terminal::install_panic_hook();
    let _log_guard = init_logging(cli.log_file);
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "starting k9rs");

    let mut tui = terminal::init().wrap_err("cannot initialise the terminal")?;
    assert!(!cli.debug_panic, "--debug-panic: simulated crash");
    let mut app = App::new(Box::new(Home::new()));
    let result = app.run(&mut tui).await;
    terminal::restore().wrap_err("cannot restore the terminal")?;
    result.wrap_err("event loop failed")
}
