//! k9rs binary: logging, panic hook and dispatch to [`k9rs::startup`].

use std::path::PathBuf;

use clap::Parser;
use color_eyre::eyre::Result;
use k9rs::cli::{Cli, Cmd, ConfigCmd};
use k9rs_tui::log_jaq::{self, WORKER_ARG};
use tracing_appender::non_blocking::WorkerGuard;

/// Rows are built on many threads and freed on another, for which glibc's
/// per-thread arenas keep memory that is never used again
/// (`docs/performance.md`, "Allocator").
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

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

fn main() -> Result<()> {
    // A child of ours that runs one `jaq` log filter, so that it can be killed.
    if std::env::args_os().nth(1).is_some_and(|a| a == WORKER_ARG) {
        return Ok(log_jaq::serve(
            std::io::stdin().lock(),
            std::io::stdout().lock(),
        )?);
    }
    // Linux keeps this path working when the binary is replaced by an upgrade.
    let this = PathBuf::from("/proc/self/exe");
    if this.exists() {
        log_jaq::set_worker_program(this);
    } else if let Ok(this) = std::env::current_exe() {
        log_jaq::set_worker_program(this);
    }
    run()
}

#[tokio::main]
async fn run() -> Result<()> {
    let mut cli = Cli::parse();
    // `--check`, `--snapshot`, `info`. Idea from sofka (https://github.com/nklmilojevic/sofka, src/main.rs @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević.
    let headless = cli.check || cli.snapshot.is_some() || matches!(cli.cmd, Some(Cmd::Info { .. }));
    // Order matters: color-eyre installs its panic hook first, then ours wraps it
    // so the terminal is restored *before* the report prints.
    color_eyre::install()?;
    if headless {
        // No terminal is set up, and nothing is written unless asked for.
        let log_guard = cli.log_file.take().and_then(|p| init_logging(Some(p)));
        let code = k9rs::headless::run(cli).await;
        drop(log_guard);
        std::process::exit(code);
    }
    k9rs_tui::terminal::install_panic_hook();
    let _log_guard = init_logging(cli.log_file.take());
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "starting k9rs");
    match cli.cmd.take() {
        Some(Cmd::Config {
            cmd: ConfigCmd::Import(args),
        }) => k9rs::startup::config_import(&args).await,
        // `info` is headless and has exited above.
        Some(Cmd::Info { .. }) | None => k9rs::startup::run(cli).await,
    }
}
