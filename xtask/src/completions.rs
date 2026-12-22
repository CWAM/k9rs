//! `cargo xtask completions`: shell completion scripts for `k9rs`, written to
//! `target/dist-assets/completions/`.

use std::process::ExitCode;

use clap_complete::{Shell, generate_to};

const SHELLS: [Shell; 5] = [
    Shell::Bash,
    Shell::Zsh,
    Shell::Fish,
    Shell::PowerShell,
    Shell::Elvish,
];

/// Generate the completion scripts for every supported shell.
pub fn run() -> ExitCode {
    let dir = match crate::dist_assets::dir() {
        Ok(d) => d.join("completions"),
        Err(e) => {
            eprintln!("xtask completions: cannot create the output directory: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("xtask completions: cannot create {}: {e}", dir.display());
        return ExitCode::FAILURE;
    }
    let mut cmd = k9rs::cli::command();
    for shell in SHELLS {
        match generate_to(shell, &mut cmd, "k9rs", &dir) {
            Ok(path) => eprintln!("wrote {}", path.display()),
            Err(e) => {
                eprintln!("xtask completions: {shell:?}: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    ExitCode::SUCCESS
}
