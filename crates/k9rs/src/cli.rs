//! Command-line interface.

// `--check`, `--snapshot` and `info`:
// Idea from sofka (https://github.com/nklmilojevic/sofka, src/main.rs @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

/// A Kubernetes terminal UI.
#[derive(Debug, Parser)]
#[command(version, about)]
pub struct Cli {
    /// Panic right after the terminal is set up, to test terminal restoration.
    #[arg(long, hide = true)]
    pub debug_panic: bool,
    /// Log file path (default: `k9rs.log` in the XDG state dir).
    #[arg(long, value_name = "FILE")]
    pub log_file: Option<PathBuf>,
    /// Kubeconfig context to use.
    #[arg(long)]
    pub context: Option<String>,
    /// Namespace to start in (`ns1,ns2` lists several).
    #[arg(short, long)]
    pub namespace: Option<String>,
    /// Start with all namespaces.
    #[arg(short = 'A', long)]
    pub all_namespaces: bool,
    /// Resource (or full `:command`) to open first.
    #[arg(short, long, value_name = "RESOURCE")]
    pub command: Option<String>,
    /// Refuse every mutating action.
    #[arg(long)]
    pub readonly: bool,
    /// Kubeconfig file or glob (repeatable; replaces the configured list).
    #[arg(long, value_name = "PATH")]
    pub kubeconfig: Vec<String>,
    /// Hide the header.
    #[arg(long)]
    pub headless: bool,
    /// Hide the logo.
    #[arg(long)]
    pub logoless: bool,
    /// Hide the breadcrumbs.
    #[arg(long)]
    pub crumbsless: bool,
    /// Skin to use (a file in `skins/`); beats the configured ones.
    #[arg(long, value_name = "NAME")]
    pub skin: Option<String>,
    /// Key bindings preset (`keymap.yaml` applies on top).
    #[arg(long, value_parser = ["k9s", "vim", "emacs"])]
    pub keymap: Option<String>,
    /// Most redraws per second.
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..=120))]
    pub fps: Option<u16>,
    /// Seconds between metrics-server polls (k9rs watches everything else).
    #[arg(short, long)]
    pub refresh: Option<f32>,
    /// Do not offer the first-run import of k9s configuration.
    #[arg(long)]
    pub no_import: bool,
    /// Shell and attach through `kubectl` instead of the built-in client.
    #[arg(long)]
    pub legacy_exec: bool,
    /// Test the connection, discovery and a pods watch, print the result and
    /// exit (0 good, 1 cannot connect, 2 usage, 3 degraded).
    #[arg(long, conflicts_with_all = ["snapshot", "command"])]
    pub check: bool,
    /// Print the table of `--command` and exit (1 cannot list it, 2 usage).
    #[arg(long, value_name = "FORMAT", requires = "command")]
    pub snapshot: Option<SnapshotFormat>,
    // The two TLS flags (ADR-0016): idea and flag names from sofka
    // (https://github.com/nklmilojevic/sofka, src/main.rs and
    // src/legacy_tls.rs @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026
    // Nikola Milojević.
    /// Accept an X.509 v1 client certificate from the kubeconfig (refused
    /// otherwise); see "TLS troubleshooting" in the README.
    #[arg(long)]
    pub allow_v1_client_cert: bool,
    /// Never resume a TLS session, for API servers that answer a resumed one
    /// with 401 Unauthorized; see "TLS troubleshooting" in the README.
    #[arg(long)]
    pub no_tls_resumption: bool,
    /// Subcommand.
    #[command(subcommand)]
    pub cmd: Option<Cmd>,
}

/// The clap command tree of `k9rs`, for generating shell completions and man pages
/// (see `cargo xtask completions` and `cargo xtask man`).
#[must_use]
pub fn command() -> clap::Command {
    <Cli as clap::CommandFactory>::command()
}

/// Subcommands.
#[derive(Debug, Subcommand)]
pub enum Cmd {
    /// Configuration management.
    Config {
        /// Config subcommand.
        #[command(subcommand)]
        cmd: ConfigCmd,
    },
    /// Version, build, paths and kubeconfigs, then the `--check` summary.
    Info {
        /// Do not contact the cluster.
        #[arg(long)]
        offline: bool,
    },
}

/// The output format of `--snapshot`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SnapshotFormat {
    /// Aligned columns.
    Text,
    /// One JSON object.
    Json,
    /// One YAML document.
    Yaml,
}

/// `k9rs config …`
#[derive(Debug, Subcommand)]
pub enum ConfigCmd {
    /// Discover k9s config and kubeconfigs and import them.
    Import(ImportArgs),
}

/// Flags of `k9rs config import`.
#[derive(Debug, Args)]
pub struct ImportArgs {
    /// Import everything importable without asking.
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Show what changed since the last import and apply it after a
    /// confirmation (`--yes` skips the question).
    #[arg(long)]
    pub update: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_k9s_style_flags() {
        let c = Cli::try_parse_from([
            "k9rs",
            "--context",
            "x",
            "-n",
            "kube-system",
            "-c",
            "deploy",
            "--readonly",
            "--kubeconfig",
            "/a",
            "--kubeconfig",
            "/b",
            "--no-import",
            "--no-tls-resumption",
        ])
        .unwrap();
        assert_eq!(c.context.as_deref(), Some("x"));
        assert_eq!(c.namespace.as_deref(), Some("kube-system"));
        assert_eq!(c.command.as_deref(), Some("deploy"));
        assert!(c.readonly && c.no_import);
        assert!(c.no_tls_resumption && !c.allow_v1_client_cert);
        assert_eq!(c.kubeconfig, ["/a", "/b"]);

        let c = Cli::try_parse_from(["k9rs", "config", "import", "--yes"]).unwrap();
        assert!(matches!(
            c.cmd,
            Some(Cmd::Config {
                cmd: ConfigCmd::Import(ImportArgs { yes: true, .. })
            })
        ));
    }

    #[test]
    fn headless_flags() {
        let c = Cli::try_parse_from(["k9rs", "--check", "--context", "x", "-A"]).unwrap();
        assert!(c.check && c.all_namespaces);
        let c = Cli::try_parse_from(["k9rs", "--snapshot", "json", "-c", "pods"]).unwrap();
        assert_eq!(c.snapshot, Some(SnapshotFormat::Json));
        let c = Cli::try_parse_from(["k9rs", "info", "--offline"]).unwrap();
        assert!(matches!(c.cmd, Some(Cmd::Info { offline: true })));
        for bad in [
            &["k9rs", "--snapshot", "text"][..],
            &["k9rs", "--snapshot", "csv", "-c", "pods"],
            &["k9rs", "--check", "--snapshot", "text", "-c", "pods"],
            &["k9rs", "--check", "-c", "pods"],
        ] {
            assert!(Cli::try_parse_from(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn display_flags() {
        let c = Cli::try_parse_from([
            "k9rs",
            "--crumbsless",
            "--skin",
            "nord",
            "--keymap",
            "emacs",
            "--fps",
            "60",
        ])
        .unwrap();
        assert!(c.crumbsless);
        assert_eq!(c.skin.as_deref(), Some("nord"));
        assert_eq!(c.keymap.as_deref(), Some("emacs"));
        assert_eq!(c.fps, Some(60));
        assert!(Cli::try_parse_from(["k9rs", "--keymap", "nano"]).is_err());
        assert!(Cli::try_parse_from(["k9rs", "--fps", "0"]).is_err());
    }
}
