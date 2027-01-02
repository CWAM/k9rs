//! Developer tasks: `cargo xtask <ci|e2e|bench|demo|schema|completions|man|licenses|changelog|pkgrepo>`.

mod bench;
mod changelog;
mod completions;
mod demo;
mod dist_assets;
mod e2e;
mod licenses;
mod man;
mod pkgrepo;

use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("ci") => ci(),
        Some("e2e") => e2e::run(&std::env::args().skip(2).collect::<Vec<_>>()),
        Some("bench") => bench::run(&std::env::args().skip(2).collect::<Vec<_>>()),
        Some("demo") => demo::run(&std::env::args().skip(2).collect::<Vec<_>>()),
        Some("schema") => schema(),
        Some("completions") => completions::run(),
        Some("man") => man::run(),
        Some("licenses") => licenses::run(&std::env::args().skip(2).collect::<Vec<_>>()),
        Some("changelog") => changelog::run(&std::env::args().skip(2).collect::<Vec<_>>()),
        Some("pkgrepo") => pkgrepo::run(&std::env::args().skip(2).collect::<Vec<_>>()),
        _ => {
            eprintln!(
                "usage: cargo xtask <ci|e2e|bench|demo|schema|completions|man|licenses|changelog|pkgrepo>

  ci      fmt --check, clippy -D warnings, test
  e2e     end-to-end tests on a throwaway kind cluster (see --help)
  bench   scale benchmark on a KWOK cluster (see --help)
  demo    try the UI against an in-memory fake API (no cluster needed)
  schema  write JSON schemas to schema/
  completions  shell completion scripts into target/dist-assets/completions/
  man     man pages into target/dist-assets/man/
  licenses [--check]  write THIRD-PARTY-LICENSES.md
  changelog --tag vX.Y.Z [--prepend CHANGELOG.md]  release notes from the commits
  pkgrepo <build|verify>  signed apt, rpm, pacman and apk repositories (see --help)"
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

/// Write the JSON Schemas of the config formats to `schema/` at the workspace root.
fn schema() -> ExitCode {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../schema");
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("xtask schema: cannot create {}: {e}", dir.display());
        return ExitCode::FAILURE;
    }
    for (name, schema) in k9rs_config::all_schemas() {
        let path = dir.join(name);
        let text = match serde_json::to_string_pretty(schema.as_value()) {
            Ok(t) => t + "\n",
            Err(e) => {
                eprintln!("xtask schema: {name}: {e}");
                return ExitCode::FAILURE;
            }
        };
        if let Err(e) = std::fs::write(&path, text) {
            eprintln!("xtask schema: cannot write {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
        eprintln!("wrote schema/{name}");
    }
    ExitCode::SUCCESS
}
