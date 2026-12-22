//! `cargo xtask man`: man pages for `k9rs` and its subcommands, written to
//! `target/dist-assets/man/`.

use std::process::ExitCode;

/// Generate `k9rs.1` plus one page per subcommand.
pub fn run() -> ExitCode {
    let dir = match crate::dist_assets::dir() {
        Ok(d) => d.join("man"),
        Err(e) => {
            eprintln!("xtask man: cannot create the output directory: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("xtask man: cannot create {}: {e}", dir.display());
        return ExitCode::FAILURE;
    }
    match clap_mangen::generate_to(k9rs::cli::command(), &dir) {
        Ok(()) => {
            eprintln!("wrote man pages to {}", dir.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("xtask man: {e}");
            ExitCode::FAILURE
        }
    }
}
