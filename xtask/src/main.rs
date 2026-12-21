//! Developer tasks: `cargo xtask <ci|e2e|bench|schema>`.

mod bench;
mod e2e;

use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("ci") => ci(),
        Some("e2e") => e2e::run(&std::env::args().skip(2).collect::<Vec<_>>()),
        Some("bench") => bench::run(&std::env::args().skip(2).collect::<Vec<_>>()),
        Some("schema") => {
            println!("TODO: schema generation arrives once config types stabilise (Phase 1)");
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!(
                "usage: cargo xtask <ci|e2e|bench|schema>\n\n  ci      fmt --check, clippy -D warnings, test\n  e2e     end-to-end tests on a throwaway kind cluster (see --help)\n  bench   scale benchmark on a KWOK cluster (see --help)\n  schema  write JSON schemas to schema/ (TODO)"
            );
            ExitCode::from(2)
        }
    }
}

/// Run the same checks CI runs, stopping at the first failure.
fn ci() -> ExitCode {
    let steps: [(&str, &[&str]); 3] = [
        ("fmt", &["fmt", "--all", "--check"]),
        (
            "clippy",
            &[
                "clippy",
                "--workspace",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ],
        ),
        ("test", &["test", "--workspace"]),
    ];
    for (name, args) in steps {
        eprintln!("==> cargo {}", args.join(" "));
        let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
            .args(args)
            .status();
        match status {
            Ok(s) if s.success() => {}
            Ok(_) => {
                eprintln!("xtask ci: step `{name}` failed");
                return ExitCode::FAILURE;
            }
            Err(e) => {
                eprintln!("xtask ci: cannot run cargo: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    eprintln!("xtask ci: all checks passed");
    ExitCode::SUCCESS
}
