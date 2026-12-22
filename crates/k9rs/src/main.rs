//! k9rs binary: logging, panic hook and dispatch to [`k9rs::startup`].

use std::path::PathBuf;

use clap::Parser;
use color_eyre::eyre::Result;
use k9rs::cli::{Cli, Cmd, ConfigCmd};
use tracing_appender::non_blocking::WorkerGuard;

fn init_logging(path: Option<PathBuf>) -> Option<WorkerGuard> {
    let path = path.or_else(|| k9rs_config::paths::state_dir().map(|d| d.join("k9rs.log")))?;
    let dir = path.parent()?;
    std::fs::create_dir_all(dir).ok()?;
    let file_name = path.file_name()?;
    let (writer, guard) =
        tracing_appender::non_blocking(tracing_appender::rolling::never(dir, file_name));
    let mut filter = std::env::var("K9RS_LOG").unwrap_or_else(|_| "info".into());
    // `K9RS_PROFILE=1` logs timings of the data pipeline (docs/performance.md).
    if std::env::var_os("K9RS_PROFILE").is_some_and(|v| !v.is_empty()) {
        filter.push_str(",profile=debug");
    }
    tracing_subscriber::fmt()
        .with_writer(writer)
        .with_ansi(false)
        .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
        .init();
    Some(guard)
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut cli = Cli::parse();
    // Order matters: color-eyre installs its panic hook first, then ours wraps it
    // so the terminal is restored *before* the report prints.
    color_eyre::install()?;
    k9rs_tui::terminal::install_panic_hook();
    let _log_guard = init_logging(cli.log_file.take());
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "starting k9rs");
    match cli.cmd.take() {
        Some(Cmd::Config {
            cmd: ConfigCmd::Import(args),
        }) => k9rs::startup::config_import(&args).await,
        None => k9rs::startup::run(cli).await,
    }
}
